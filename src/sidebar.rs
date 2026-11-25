//! The left sidebar: favorites and a lazily-loaded folder tree.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use egui::collapsing_header::CollapsingState;

use crate::dnd::{self, DropRequest, DropState};
use crate::entry::list_subfolders;
use crate::format::path_label;
use crate::sort::natural_cmp;

/// Something the user did in the sidebar that the app must act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SidebarAction {
    /// Show this folder in the active lister.
    Navigate(PathBuf),
    /// Remove the favorite at this index.
    RemoveFavorite(usize),
    /// Items were dragged onto a favorite or tree folder.
    Drop(DropRequest),
}

/// Sidebar state: drive roots and a cache of each expanded folder's sub-folders.
#[derive(Debug)]
pub struct Sidebar {
    roots: Vec<PathBuf>,
    roots_pending: Option<Receiver<Vec<PathBuf>>>,
    /// `Arc<[PathBuf]>` lets a frame hold a cheap reference-counted copy of a
    /// child list while recursing, without cloning every path. `None` while the
    /// folder is still being read in the background.
    children: HashMap<PathBuf, Option<Arc<[PathBuf]>>>,
    /// Background reads of expanded folders report here: (folder, its sub-folders).
    loaded_sender: Sender<(PathBuf, Arc<[PathBuf]>)>,
    loaded: Receiver<(PathBuf, Arc<[PathBuf]>)>,
    /// The folder the tree was last expanded to.
    synced_to: PathBuf,
}

impl Sidebar {
    /// Create the sidebar and discover drive roots in the background
    /// (probing disconnected network drives on Windows can take seconds).
    ///
    /// # Arguments
    ///
    /// * `ctx` - egui context to wake when discovery finishes.
    pub fn new(ctx: &egui::Context) -> Self {
        let (sender, receiver) = mpsc::channel();
        let ctx = ctx.clone();
        thread::spawn(move || {
            if sender.send(discover_roots()).is_ok() {
                ctx.request_repaint();
            }
        });
        let (loaded_sender, loaded) = mpsc::channel();
        Self {
            roots: Vec::new(),
            roots_pending: Some(receiver),
            children: HashMap::new(),
            loaded_sender,
            loaded,
            synced_to: PathBuf::new(),
        }
    }

    /// Forget cached sub-folder lists so the tree re-reads them (after F5 / file ops).
    pub fn invalidate(&mut self) {
        self.children.clear();
    }

    /// Forget the cached sub-folders of one folder, e.g. after it changed on disk.
    ///
    /// # Arguments
    ///
    /// * `folder` - The folder whose children changed.
    pub fn invalidate_folder(&mut self, folder: &Path) {
        self.children.remove(folder);
    }

    /// Draw the sidebar.
    ///
    /// # Arguments
    ///
    /// * `ui` - Where to draw.
    /// * `favorites` - Favorite folders.
    /// * `current` - Folder of the active lister (highlighted and auto-expanded).
    ///
    /// # Returns
    ///
    /// The action the user triggered this frame, if any.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        favorites: &[PathBuf],
        current: &Path,
    ) -> Option<SidebarAction> {
        if let Some(roots) = self
            .roots_pending
            .as_ref()
            .and_then(|rx| rx.try_recv().ok())
        {
            self.roots = roots;
            self.roots_pending = None;
        }
        self.receive_loaded();
        if self.synced_to != current {
            expand_to(ui.ctx(), current);
            self.synced_to = current.to_path_buf();
        }

        let mut action = None;
        egui::ScrollArea::both().auto_shrink(false).show(ui, |ui| {
            ui.strong("Favorites");
            for (index, path) in favorites.iter().enumerate() {
                let response = ui
                    .selectable_label(path == current, path_label(path))
                    .on_hover_text(path.display().to_string());
                if response.clicked() {
                    action = Some(SidebarAction::Navigate(path.clone()));
                }
                if let DropState::Dropped(request) = dnd::drop_target(&response, path, true) {
                    action = Some(SidebarAction::Drop(request));
                }
                response.context_menu(|ui| {
                    if ui.button("Remove from favorites").clicked() {
                        action = Some(SidebarAction::RemoveFavorite(index));
                        ui.close();
                    }
                });
            }
            ui.separator();
            ui.strong("Folders");
            if self.roots_pending.is_some() {
                ui.spinner();
            }
            // Move the roots out temporarily so `self` can be borrowed mutably while
            // drawing; `mem::take` swaps in an empty Vec without allocating.
            let roots = std::mem::take(&mut self.roots);
            for root in &roots {
                self.tree_node(ui, root, current, &mut action);
            }
            self.roots = roots;
        });
        action
    }

    /// Draw one folder node and, if expanded, its children (loaded on first expand).
    fn tree_node(
        &mut self,
        ui: &mut egui::Ui,
        path: &Path,
        current: &Path,
        action: &mut Option<SidebarAction>,
    ) {
        let state = CollapsingState::load_with_default_open(ui.ctx(), tree_id(path), false);
        state
            .show_header(ui, |ui| {
                let response = ui.selectable_label(path == current, path_label(path));
                if response.clicked() {
                    *action = Some(SidebarAction::Navigate(path.to_path_buf()));
                }
                if let DropState::Dropped(request) = dnd::drop_target(&response, path, true) {
                    *action = Some(SidebarAction::Drop(request));
                }
            })
            .body(|ui| {
                // A slow folder (a network share, a sleeping disk) is read in the
                // background, so expanding it never freezes the window.
                let children = match self.children.get(path) {
                    Some(Some(children)) => Arc::clone(children),
                    Some(None) => return ui.spinner(),
                    None => {
                        self.load_children(path, ui.ctx());
                        return ui.spinner();
                    }
                };
                for child in children.iter() {
                    self.tree_node(ui, child, current, action);
                }
                ui.response()
            });
    }

    /// Start reading `folder`'s sub-folders in the background.
    fn load_children(&mut self, folder: &Path, ctx: &egui::Context) {
        self.children.insert(folder.to_path_buf(), None);
        let folder = folder.to_path_buf();
        let sender = self.loaded_sender.clone();
        let ctx = ctx.clone();
        thread::spawn(move || {
            let children = read_subfolders(&folder);
            // The receiver lives as long as the sidebar; a failed send means shutdown.
            if sender.send((folder, children)).is_ok() {
                ctx.request_repaint();
            }
        });
    }

    /// Store finished background reads, unless the folder was invalidated since
    /// (it is then read again the next time it is shown).
    fn receive_loaded(&mut self) {
        for (folder, children) in self.loaded.try_iter() {
            if let Some(slot) = self.children.get_mut(&folder) {
                *slot = Some(children);
            }
        }
    }
}

/// Stable egui id for a tree node, independent of where in the UI it is drawn.
fn tree_id(path: &Path) -> egui::Id {
    egui::Id::unique(("folder_tree", path))
}

/// Open every ancestor of `path` in the tree so the current folder is visible.
fn expand_to(ctx: &egui::Context, path: &Path) {
    // `skip(1)`: open the parents, leave the current folder itself collapsed.
    for ancestor in path.ancestors().skip(1) {
        let mut state = CollapsingState::load_with_default_open(ctx, tree_id(ancestor), false);
        state.set_open(true);
        state.store(ctx);
    }
}

/// Non-hidden sub-folders of `path`, naturally sorted (an unreadable folder has none).
fn read_subfolders(path: &Path) -> Arc<[PathBuf]> {
    // Sort on lower-cased names computed once each, not once per comparison.
    let mut folders: Vec<(String, std::ffi::OsString)> = list_subfolders(path)
        .unwrap_or_default()
        .into_iter()
        .map(|name| (name.to_string_lossy().to_lowercase(), name))
        .collect();
    folders.sort_unstable_by(|a, b| natural_cmp(&a.0, &b.0));
    folders
        .into_iter()
        .map(|(_, name)| path.join(name))
        .collect()
}

/// Drive letters that exist on Windows.
#[cfg(windows)]
pub fn discover_roots() -> Vec<PathBuf> {
    (b'A'..=b'Z')
        .map(|letter| PathBuf::from(format!("{}:\\", char::from(letter))))
        .filter(|root| root.exists())
        .collect()
}

/// The file-system root and the home folder on Unix-like systems.
#[cfg(not(windows))]
pub fn discover_roots() -> Vec<PathBuf> {
    vec![PathBuf::from("/"), crate::pane::home_dir()]
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::pane::home_dir;

    #[test]
    fn subfolders_are_filtered_and_sorted() {
        let temp = tempfile::tempdir().expect("create temp dir");
        for name in ["dir10", "dir2", "Dir1"] {
            fs::create_dir(temp.path().join(name)).expect("create dir");
        }
        fs::write(temp.path().join("file.txt"), b"").expect("write file");

        let folders = read_subfolders(temp.path());
        let names: Vec<String> = folders.iter().map(|p| path_label(p)).collect();
        assert_eq!(names, ["Dir1", "dir2", "dir10"]);
    }

    #[test]
    fn expanded_folders_load_in_the_background() {
        let temp = tempfile::tempdir().expect("create temp dir");
        fs::create_dir(temp.path().join("child")).expect("create dir");
        let ctx = egui::Context::default();
        let mut sidebar = Sidebar::new(&ctx);
        sidebar.load_children(temp.path(), &ctx);
        assert_eq!(sidebar.children.get(temp.path()), Some(&None));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while sidebar.children.get(temp.path()) == Some(&None) {
            assert!(
                std::time::Instant::now() < deadline,
                "sub-folders never loaded"
            );
            thread::yield_now();
            sidebar.receive_loaded();
        }
        let loaded = sidebar.children[temp.path()].clone().expect("loaded");
        assert_eq!(&*loaded, [temp.path().join("child")]);
    }

    #[test]
    fn results_for_invalidated_folders_are_dropped() {
        let temp = tempfile::tempdir().expect("create temp dir");
        let ctx = egui::Context::default();
        let mut sidebar = Sidebar::new(&ctx);
        sidebar
            .loaded_sender
            .send((temp.path().to_path_buf(), Arc::from([])))
            .expect("send");
        sidebar.receive_loaded();
        assert!(sidebar.children.is_empty());
    }

    #[test]
    fn roots_are_not_empty() {
        assert!(!discover_roots().is_empty());
    }

    #[test]
    fn expand_to_opens_ancestors_only() {
        let ctx = egui::Context::default();
        let path = home_dir().join("child");
        expand_to(&ctx, &path);
        let parent_open = CollapsingState::load(&ctx, tree_id(&home_dir())).map(|s| s.is_open());
        assert_eq!(parent_open, Some(true));
        assert!(CollapsingState::load(&ctx, tree_id(&path)).is_none());
    }
}
