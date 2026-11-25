//! The application: owns all state and wires the UI pieces together.

use std::collections::{HashMap, VecDeque};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use egui::{Event, Key, Ui};
use rayon::iter::{IntoParallelRefIterator, ParallelIterator};

use crate::archive::{self, ExtractedFiles};
use crate::clipboard::FileClipboard;
use crate::command::{Command, Keymap};
use crate::dialog::{BatchRename, Dialog, DialogOutcome, ShortcutEditor};
use crate::dnd::{self, DropRequest, TabMove};
use crate::error::FsError;
use crate::lister::{ListerOutput, ListerStyle, show_lister};
use crate::ops::{self, OpHandle, OpReport, Operation, TransferKind, UndoEntry};
use crate::pane::{Pane, SelectMode, Tab};
use crate::preview::Preview;
use crate::search_panel::SearchPanel;
use crate::settings::{
    MAX_ZOOM, MIN_ZOOM, PreviewPlace, Settings, SidebarSide, Split, apply_text_scale,
};
use crate::sidebar::{Sidebar, SidebarAction};
use crate::sort::SortColumn;
use crate::theme::Theme;
use crate::thumbnails::Thumbnails;
use crate::watch::{self, FolderWatcher};

/// Rows moved by Page Up / Page Down.
const PAGE_ROWS: isize = 20;
/// Pause after which find-as-you-type starts a new search.
const TYPE_AHEAD_RESET_SECS: f64 = 1.0;
/// Narrowest a lister may be made by dragging the splitter, in points.
const MIN_LISTER_WIDTH: f32 = 260.0;
/// Shortest a stacked lister may be made, in points.
const MIN_LISTER_HEIGHT: f32 = 160.0;
/// Moves and renames remembered for undo; the oldest are dropped beyond this.
const MAX_UNDO: usize = 50;
/// Repaint interval while background operations report progress.
const PROGRESS_REPAINT: Duration = Duration::from_millis(100);

/// What the folder-size worker reports (see [`verify_folder_sizes`]).
#[derive(Debug, Clone, PartialEq, Eq)]
enum SizeUpdate {
    /// A folder's size: first from the index, then as measured.
    Size(PathBuf, u64),
    /// Every folder has been measured.
    Finished(SizeSummary),
}

/// How a "Get sizes" run went.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct SizeSummary {
    /// Folders sized.
    folders: usize,
    /// Of those, shown at once from Everything's index.
    from_index: usize,
    /// Of those, the index was noticeably wrong and the size was corrected.
    corrected: usize,
}

impl SizeSummary {
    /// The status-bar message, and whether it is a warning.
    fn message(self) -> (String, bool) {
        let Self {
            folders,
            from_index,
            corrected,
        } = self;
        match (from_index, corrected) {
            (0, _) => (format!("Measured {folders} folder size(s)"), false),
            (_, 0) => (
                format!("{folders} folder size(s) from Everything, verified"),
                false,
            ),
            (_, _) => (
                // Say what was seen, not why: a stale index and a folder the disk APIs
                // cannot read (e.g. a signed-out OneDrive) look the same from here.
                format!(
                    "{folders} folder size(s): {corrected} differed from Everything's index \
                     and were corrected by measuring"
                ),
                true,
            ),
        }
    }
}

/// Quick, then checked: send the indexed sizes at once, then measure every folder in
/// parallel and send the exact sizes, counting where the index was noticeably wrong.
///
/// # Arguments
///
/// * `paths` - The folders to size.
/// * `indexed` - Sizes from Everything's index (may be empty, or stale).
/// * `send` - Receives each update; called from several threads.
fn verify_folder_sizes(
    paths: &[PathBuf],
    indexed: &HashMap<PathBuf, u64>,
    send: &(impl Fn(SizeUpdate) + Sync),
) {
    let mut from_index = 0;
    for path in paths {
        if let Some(&bytes) = indexed.get(path) {
            from_index += 1;
            send(SizeUpdate::Size(path.clone(), bytes));
        }
    }
    let corrected = std::sync::atomic::AtomicUsize::new(0);
    paths.par_iter().for_each(|path| {
        let measured = ops::tree_totals(path).bytes;
        if indexed
            .get(path)
            .is_some_and(|&bytes| crate::search::index_size_is_off(bytes, measured))
        {
            corrected.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        // The measured size is exact, so it always replaces the indexed one.
        send(SizeUpdate::Size(path.clone(), measured));
    });
    send(SizeUpdate::Finished(SizeSummary {
        folders: paths.len(),
        from_index,
        corrected: corrected.into_inner(),
    }));
}

/// A message shown in the function bar.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Status {
    text: String,
    is_error: bool,
}

/// Find-as-you-type buffer.
#[derive(Debug, Default)]
struct TypeAhead {
    buffer: String,
    last_input: f64,
}

/// The whole file explorer.
pub struct ExplorerApp {
    settings: Settings,
    /// Which keys run which commands (defaults plus `settings.key_overrides`).
    keymap: Keymap,
    panes: [Pane; 2],
    sidebar: Sidebar,
    /// Refreshes listers when their folders change outside the app.
    watcher: FolderWatcher,
    preview: Preview,
    thumbnails: Thumbnails,
    /// Tiles per row in each lister's thumbnail grid (last frame), for Up/Down.
    grid_columns: [Option<usize>; 2],
    search_panel: SearchPanel,
    clipboard: FileClipboard,
    /// The folder last shown in the window title.
    title_path: Option<PathBuf>,
    /// Whether a text box had keyboard focus at the end of the last frame.
    text_was_focused: bool,
    dialog: Option<Dialog>,
    operations: Vec<OpHandle>,
    /// Completed moves and renames, newest last.
    undo: VecDeque<UndoEntry>,
    size_sender: Sender<SizeUpdate>,
    size_receiver: Receiver<SizeUpdate>,
    /// Files opened from archives are extracted here; shared with the threads
    /// that extract them, and removed when the last of those finishes.
    extracted: Arc<ExtractedFiles>,
    /// Errors from background work that only needs reporting (opening from archives).
    failure_sender: Sender<String>,
    failures: Receiver<String>,
    status: Option<Status>,
    type_ahead: TypeAhead,
}

impl ExplorerApp {
    /// Build the app, restoring the previous session if one was saved.
    ///
    /// # Arguments
    ///
    /// * `creation` - eframe's start-up context (egui context + persistent storage).
    pub fn new(creation: &eframe::CreationContext<'_>) -> Self {
        let settings: Settings = creation
            .storage
            .and_then(|storage| eframe::get_value(storage, eframe::APP_KEY))
            .unwrap_or_default();
        Self::with_settings(creation, settings)
    }

    /// Build the app from explicit settings (used by [`Self::new`] and by GUI tests,
    /// which start the app in a temporary folder).
    ///
    /// # Arguments
    ///
    /// * `creation` - eframe's start-up context.
    /// * `settings` - The settings to start with.
    pub fn with_settings(creation: &eframe::CreationContext<'_>, mut settings: Settings) -> Self {
        let ctx = &creation.egui_ctx;
        if !settings.columns.contains(&SortColumn::Name) {
            settings.columns.insert(0, SortColumn::Name);
        }
        settings.theme.apply(ctx);
        apply_text_scale(ctx, settings.text_scale);
        ctx.set_zoom_factor(settings.zoom.clamp(MIN_ZOOM, MAX_ZOOM));
        // `[0, 1].map(..)` builds a fixed-size array `[Pane; 2]` without a Vec.
        // A configured start folder replaces the last session's tabs.
        let start = settings
            .start_folder
            .clone()
            .filter(|folder| archive::is_browsable(folder))
            .map(|folder| [vec![folder.clone()], vec![folder]]);
        let panes = [0, 1].map(|index| {
            let (tabs, active) = match &start {
                Some(start) => (&start[index], 0),
                None => (&settings.tabs[index], settings.active_tabs[index]),
            };
            Pane::new(tabs, active, settings.show_hidden, ctx)
        });
        let (size_sender, size_receiver) = mpsc::channel();
        let (failure_sender, failures) = mpsc::channel();
        Self {
            sidebar: Sidebar::new(ctx),
            preview: Preview::new(ctx),
            thumbnails: Thumbnails::new(ctx),
            grid_columns: [None; 2],
            search_panel: SearchPanel::default(),
            clipboard: FileClipboard::new(),
            title_path: None,
            text_was_focused: false,
            watcher: {
                let ctx = ctx.clone();
                FolderWatcher::new(move || ctx.request_repaint())
            },
            panes,
            keymap: Keymap::new(&settings.key_overrides),
            settings,
            dialog: None,
            operations: Vec::new(),
            undo: VecDeque::new(),
            size_sender,
            size_receiver,
            extracted: Arc::new(ExtractedFiles::new()),
            failure_sender,
            failures,
            status: None,
            type_ahead: TypeAhead::default(),
        }
    }

    /// Every tab in both listers.
    fn all_tabs_mut(&mut self) -> impl Iterator<Item = &mut Tab> {
        self.panes.iter_mut().flat_map(Pane::tabs_mut)
    }

    /// The current settings (read-only; for tests and diagnostics).
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// The folder shown by the active lister's current tab.
    pub fn active_folder(&self) -> &Path {
        self.active_tab().path()
    }

    fn active_index(&self) -> usize {
        self.settings.active_pane.min(1)
    }

    fn active_pane(&mut self) -> &mut Pane {
        &mut self.panes[self.active_index()]
    }

    fn active_tab(&self) -> &Tab {
        self.panes[self.active_index()].tab()
    }

    fn active_tab_mut(&mut self) -> &mut Tab {
        self.active_pane().tab_mut()
    }

    fn other_tab_mut(&mut self) -> &mut Tab {
        self.panes[1 - self.active_index()].tab_mut()
    }

    fn set_status(&mut self, text: impl Into<String>, is_error: bool) {
        self.status = Some(Status {
            text: text.into(),
            is_error,
        });
    }

    /// Items an operation should act on: the selection, or else the cursor item.
    fn targets(&self) -> Vec<PathBuf> {
        let tab = self.active_tab();
        let selected = tab.selected_paths();
        if !selected.is_empty() {
            return selected;
        }
        tab.cursor_entry()
            .map(|entry| tab.path().join(entry.os_name()))
            .into_iter()
            .collect()
    }

    /// Run one command.
    fn execute(&mut self, command: Command, ctx: &egui::Context) {
        let active = self.active_index();
        let show_hidden = self.settings.show_hidden;
        if command.changes_folder() && archive::locate(self.active_tab().path()).is_some() {
            return self.set_status(
                "Archives are read-only: copy items out to change them",
                true,
            );
        }
        match command {
            Command::Open => self.open_cursor(ctx),
            Command::OpenInOtherPane => {
                let tab = self.active_tab();
                if let Some(entry) = tab.cursor_entry().filter(|entry| entry.is_dir()) {
                    let path = tab.path().join(entry.os_name());
                    self.other_tab_mut().navigate(path, ctx);
                }
            }
            Command::GoUp => self.active_tab_mut().go_up(ctx),
            Command::Back => self.active_tab_mut().go_back(ctx),
            Command::Forward => self.active_tab_mut().go_forward(ctx),
            Command::Refresh => self.refresh_all(ctx),
            Command::Copy => self.begin_transfer(TransferKind::Copy),
            Command::Move => self.begin_transfer(TransferKind::Move),
            Command::Rename => self.active_tab_mut().start_rename(),
            Command::ClearFilter => {
                self.active_tab_mut().clear_filter();
            }
            Command::NewFolder => {
                self.dialog = Some(Dialog::NewFolder {
                    dir: self.active_tab().path().to_path_buf(),
                    name: "New folder".to_owned(),
                });
            }
            Command::Trash | Command::Delete => {
                let sources = self.targets();
                let permanent = command == Command::Delete;
                if sources.is_empty() {
                    return;
                }
                // Permanent deletes always ask; trashing asks unless turned off.
                if permanent || self.settings.confirm_trash {
                    self.dialog = Some(Dialog::Delete { sources, permanent });
                } else {
                    self.spawn_operation(Operation::Delete { sources, permanent }, ctx);
                }
            }
            Command::Search => self.search_panel.toggle(),
            Command::BatchRename => {
                let tab = self.active_tab();
                let originals: Vec<std::ffi::OsString> = self
                    .targets()
                    .iter()
                    .filter_map(|path| path.file_name().map(std::ffi::OsStr::to_os_string))
                    .collect();
                if !originals.is_empty() {
                    let rename = BatchRename::new(tab.path().to_path_buf(), originals);
                    self.dialog = Some(Dialog::BatchRename(Box::new(rename)));
                }
            }
            Command::OpenSettings => {
                self.dialog = Some(Dialog::Settings(self.settings.preferences()));
            }
            Command::Shortcuts => {
                let editor = ShortcutEditor::new(self.settings.key_overrides.clone());
                self.dialog = Some(Dialog::Shortcuts(Box::new(editor)));
            }
            Command::CustomizeToolbar => {
                self.dialog = Some(Dialog::Toolbar(self.settings.toolbar.clone()));
            }
            Command::CalcSizes => self.calc_sizes(ctx),
            Command::SelectAll => self.active_tab_mut().select_all(true),
            Command::DeselectAll => self.active_tab_mut().select_all(false),
            Command::ToggleSelection => {
                let tab = self.active_tab_mut();
                if let Some(cursor) = tab.cursor() {
                    tab.select(cursor, SelectMode::Toggle);
                    tab.move_cursor(1, SelectMode::CursorOnly);
                }
            }
            Command::SwapPanes => self.panes.swap(0, 1),
            Command::MirrorPane => {
                let path = self.active_tab().path().to_path_buf();
                self.other_tab_mut().navigate(path, ctx);
            }
            Command::NewTab => {
                let path = self.active_tab().path().to_path_buf();
                self.active_pane().open_tab(path, show_hidden, ctx);
            }
            Command::CloseTab => {
                let pane = self.active_pane();
                pane.close_tab(pane.active_index());
            }
            Command::NextTab => self.active_pane().next_tab(),
            Command::SwitchPane => {
                if self.settings.dual_pane {
                    self.settings.active_pane = 1 - active;
                }
            }
            Command::ToggleHidden => {
                self.settings.show_hidden = !show_hidden;
                for tab in self.all_tabs_mut() {
                    tab.set_show_hidden(!show_hidden);
                }
            }
            Command::ToggleDualPane => self.settings.dual_pane = !self.settings.dual_pane,
            Command::ToggleSidebar => self.settings.show_sidebar = !self.settings.show_sidebar,
            Command::TogglePreview => self.settings.show_preview = !self.settings.show_preview,
            Command::ToggleThumbnails => {
                // Borrowing two different fields of `self` at once is allowed.
                let folder = self.panes[active].tab().path();
                self.settings.toggle_thumbnails(folder);
            }
            Command::FocusPath => {
                let text = self.active_tab().path().display().to_string();
                self.active_pane().path_edit = Some(text);
            }
            Command::FocusFilter => self.active_pane().focus_filter = true,
            Command::AddFavorite => {
                let path = self.active_tab().path().to_path_buf();
                if !self.settings.favorites.contains(&path) {
                    self.settings.favorites.push(path);
                }
            }
            Command::ClipboardCopy | Command::ClipboardCut => {
                let paths = self.targets();
                if paths.is_empty() {
                    return;
                }
                let cut = command == Command::ClipboardCut;
                let verb = if cut { "Cut" } else { "Copied" };
                match self.clipboard.set_files(&paths, cut) {
                    Ok(()) => self.set_status(
                        format!("{verb} {} item(s) to the clipboard", paths.len()),
                        false,
                    ),
                    Err(error) => self.set_status(format!("Clipboard: {error}"), true),
                }
            }
            Command::ClipboardPaste => match self.clipboard.take_files() {
                Some((sources, kind)) => {
                    let operation = Operation::Transfer {
                        kind,
                        sources,
                        destination: self.active_tab().path().to_path_buf(),
                        policy: self.settings.conflict_policy,
                    };
                    self.spawn_operation(operation, ctx);
                }
                None => self.set_status("The clipboard holds no files", false),
            },
            Command::Undo => match self.undo.pop_back() {
                Some(entry) => {
                    self.set_status(format!("Undoing {}", entry.label()), false);
                    self.spawn_operation(entry.into_operation(), ctx);
                }
                None => self.set_status("Nothing to undo", false),
            },
            Command::CopyPath => {
                let paths: Vec<String> = self
                    .targets()
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect();
                ctx.copy_text(paths.join("\n"));
            }
        }
    }

    /// Enter the cursor folder or archive, or open the cursor file with its default
    /// application (extracting it first when it is inside an archive).
    fn open_cursor(&mut self, ctx: &egui::Context) {
        let tab = self.active_tab();
        let Some(entry) = tab.cursor_entry() else {
            return;
        };
        let path = tab.path().join(entry.os_name());
        // `is_file` keeps an archive inside an archive opening with its own program.
        if entry.is_dir() || (archive::is_archive(&path) && path.is_file()) {
            self.active_tab_mut().navigate(path, ctx);
        } else if let Some(place) = archive::locate(&path) {
            self.set_status(format!("Extracting {} to open it", entry.name()), false);
            let extracted = Arc::clone(&self.extracted);
            let failures = self.failure_sender.clone();
            let ctx = ctx.clone();
            thread::spawn(move || {
                let opened = extracted.extract(&place).and_then(|file| {
                    open::that_detached(&file).map_err(FsError::io("open", &file))
                });
                if let Err(error) = opened {
                    // The receiver lives as long as the app, so a failed send means shutdown.
                    let _ = failures.send(format!("Cannot open {}: {error}", path.display()));
                    ctx.request_repaint();
                }
            });
        } else if let Err(error) = open::that_detached(&path) {
            self.set_status(format!("Cannot open {}: {error}", path.display()), true);
        }
    }

    fn begin_transfer(&mut self, kind: TransferKind) {
        let sources = self.targets();
        if sources.is_empty() {
            return;
        }
        let destination = self.panes[1 - self.active_index()].tab().path();
        self.dialog = Some(Dialog::Transfer {
            kind,
            sources,
            destination: destination.display().to_string(),
            policy: self.settings.conflict_policy,
        });
    }

    /// Measure the selected folders (or every visible folder) in the background.
    fn calc_sizes(&mut self, ctx: &egui::Context) {
        if archive::locate(self.active_tab().path()).is_some() {
            return self.set_status("Folder sizes inside archives are already shown", false);
        }
        let tab = self.active_tab();
        let folders = |only_selected: bool| -> Vec<PathBuf> {
            tab.visible()
                .iter()
                .map(|&index| &tab.entries()[index])
                .filter(|entry| entry.is_dir() && (!only_selected || entry.is_selected()))
                .map(|entry| tab.path().join(entry.os_name()))
                .collect()
        };
        let mut paths = folders(true);
        if paths.is_empty() {
            paths = folders(false);
        }
        let folder = tab.path().to_path_buf();
        let sender = self.size_sender.clone();
        let ctx = ctx.clone();
        thread::spawn(move || {
            // Everything's index (when it tracks folder sizes) answers every sub-folder
            // in one query, shown at once; measuring then confirms or corrects it.
            let indexed: HashMap<PathBuf, u64> = crate::search::indexed_folder_sizes(&folder)
                .unwrap_or_default()
                .into_iter()
                .collect();
            verify_folder_sizes(&paths, &indexed, &|update| {
                // The receiver lives as long as the app, so a failed send means shutdown.
                let _ = sender.send(update);
                ctx.request_repaint();
            });
        });
    }

    fn refresh_all(&mut self, ctx: &egui::Context) {
        for tab in self.all_tabs_mut() {
            tab.refresh(ctx);
        }
        self.sidebar.invalidate();
    }

    /// Collect finished loads, operations and size calculations.
    fn poll_background(&mut self, ctx: &egui::Context) {
        for tab in self.all_tabs_mut() {
            tab.poll();
        }
        self.thumbnails.poll(ctx);
        if let Some(failure) = self.failures.try_iter().last() {
            self.set_status(failure, true);
        }
        self.refresh_changed_folders(ctx);
        // Drain every size result that arrived since the last frame, then apply them
        // to each tab in a single pass (instead of one listing scan per result).
        let mut sizes: Vec<(PathBuf, u64)> = Vec::new();
        for update in self.size_receiver.try_iter() {
            match update {
                SizeUpdate::Size(path, bytes) => sizes.push((path, bytes)),
                SizeUpdate::Finished(summary) => {
                    let (message, is_warning) = summary.message();
                    self.status = Some(Status {
                        text: message,
                        is_error: is_warning,
                    });
                }
            }
        }
        if !sizes.is_empty() {
            for tab in self.all_tabs_mut() {
                let for_tab: HashMap<&OsStr, u64> = sizes
                    .iter()
                    .filter(|(path, _)| path.parent() == Some(tab.path()))
                    .filter_map(|(path, bytes)| Some((path.file_name()?, *bytes)))
                    .collect();
                if !for_tab.is_empty() {
                    tab.apply_sizes(&for_tab);
                }
            }
        }
        let mut finished: Vec<OpReport> = Vec::new();
        self.operations.retain(|handle| match handle.try_finish() {
            Some(report) => {
                finished.push(report);
                false
            }
            None => true,
        });
        if finished.is_empty() {
            return;
        }
        for report in finished {
            self.report_operation(report);
        }
        self.refresh_all(ctx);
    }

    /// Apply an in-place rename in lister `pane`, remembering it for undo.
    fn finish_rename(
        &mut self,
        pane: usize,
        original: &std::ffi::OsStr,
        name: &str,
        ctx: &egui::Context,
    ) {
        if original == name.trim() {
            return;
        }
        let dir = self.panes[pane].tab().path().to_path_buf();
        match ops::rename_item(&dir, original, name) {
            Ok(renamed) => {
                self.remember_undo(UndoEntry::rename(dir.join(original), renamed));
                self.panes[pane]
                    .tab_mut()
                    .refresh_and_focus(name.trim(), ctx);
            }
            Err(error) => self.set_status(error.to_string(), true),
        }
    }

    /// Rename many items at once; reopen the dialog if any name has a problem.
    fn apply_batch_rename(&mut self, rename: BatchRename, ctx: &egui::Context) {
        let proposed = rename.proposed();
        let problems = crate::batch_rename::check(&rename.dir, &rename.originals, &proposed);
        if problems.iter().any(Option::is_some) {
            self.set_status("Some new names need fixing first", true);
            self.dialog = Some(Dialog::BatchRename(Box::new(rename)));
            return;
        }
        match crate::batch_rename::apply(&rename.dir, &rename.originals, &proposed) {
            Ok(renamed) if renamed.is_empty() => self.set_status("No names changed", false),
            Ok(renamed) => {
                self.set_status(format!("Renamed {} item(s)", renamed.len()), false);
                self.remember_undo(UndoEntry::renames(renamed));
                self.active_tab_mut().refresh(ctx);
            }
            Err(error) => self.set_status(error.to_string(), true),
        }
    }

    /// Show the active folder in the window title (only when it changes).
    fn update_title(&mut self, ctx: &egui::Context) {
        let path = self.active_tab().path();
        if self.title_path.as_deref() != Some(path) {
            let title = format!("{} - Fast Explorer", path.display());
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
            self.title_path = Some(path.to_path_buf());
        }
    }

    /// Reorder a tab, or move it to the other lister (which then becomes active).
    fn move_tab(&mut self, tab_move: TabMove) {
        let TabMove {
            from,
            to_pane,
            to_index,
        } = tab_move;
        if from.pane == to_pane {
            return self.panes[to_pane].move_tab(from.index, to_index);
        }
        if let Some(tab) = self.panes[from.pane].take_tab(from.index) {
            self.panes[to_pane].insert_tab(to_index, tab);
            self.settings.active_pane = to_pane;
        }
    }

    /// Copy or move items dragged within the app (see [`dnd::drop_kind`]).
    fn drop_items(&mut self, request: &DropRequest, ctx: &egui::Context) {
        let sources = request.items.paths().to_vec();
        let Some(first) = sources.first() else {
            return;
        };
        let modifiers = ctx.input(|input| input.modifiers);
        let kind = dnd::drop_kind(modifiers, first, &request.destination);
        let operation = Operation::Transfer {
            kind,
            sources,
            destination: request.destination.clone(),
            policy: self.settings.conflict_policy,
        };
        self.spawn_operation(operation, ctx);
    }

    /// Copy files dropped from other programs into the lister under the pointer
    /// (or the active one). They are always copied, never moved, so another
    /// program's files are not taken away unexpectedly.
    fn drop_external_files(&mut self, listers: &[(usize, ListerOutput)], ctx: &egui::Context) {
        let (sources, pointer) = ctx.input(|input| {
            let sources: Vec<PathBuf> = input
                .raw
                .dropped_files
                .iter()
                .map(|file| file.path().to_path_buf())
                .collect();
            (sources, input.pointer.latest_pos())
        });
        if sources.is_empty() {
            return;
        }
        let pane = listers
            .iter()
            .find(|(_, output)| pointer.is_some_and(|pos| output.rect.contains(pos)))
            .map_or(self.active_index(), |&(index, _)| index);
        let operation = Operation::Transfer {
            kind: TransferKind::Copy,
            sources,
            destination: self.panes[pane].tab().path().to_path_buf(),
            policy: self.settings.conflict_policy,
        };
        self.spawn_operation(operation, ctx);
    }

    /// Reload listers whose folders changed on disk (live refresh).
    fn refresh_changed_folders(&mut self, ctx: &egui::Context) {
        self.watcher
            .sync(self.panes.iter().flat_map(Pane::tabs).map(Tab::path));
        for folder in self.watcher.poll(Instant::now()) {
            for tab in self.all_tabs_mut().filter(|tab| tab.path() == folder) {
                tab.refresh(ctx);
            }
            self.sidebar.invalidate_folder(&folder);
        }
        if self.watcher.has_pending() {
            // Come back once the debounce delay has passed, even without input.
            ctx.request_repaint_after(watch::QUIET);
        }
    }

    fn report_operation(&mut self, report: OpReport) {
        let OpReport {
            label,
            errors,
            cancelled,
            skipped,
            undo,
        } = report;
        if let Some(entry) = undo {
            self.remember_undo(entry);
        }
        let skipped = if skipped > 0 {
            format!(", {skipped} skipped")
        } else {
            String::new()
        };
        match (errors.first(), cancelled) {
            (_, true) => self.set_status(format!("{label}: cancelled{skipped}"), true),
            (Some(first), false) => self.set_status(
                format!(
                    "{label}: {} error(s){skipped}, first: {first}",
                    errors.len()
                ),
                true,
            ),
            (None, false) => self.set_status(format!("{label}: done{skipped}"), false),
        }
    }

    /// Remember a completed move or rename, dropping the oldest beyond [`MAX_UNDO`].
    fn remember_undo(&mut self, entry: UndoEntry) {
        if self.undo.len() == MAX_UNDO {
            self.undo.pop_front();
        }
        self.undo.push_back(entry);
    }

    /// Start a background operation that repaints the UI when it needs attention.
    fn spawn_operation(&mut self, operation: Operation, ctx: &egui::Context) {
        let ctx = ctx.clone();
        self.operations
            .push(OpHandle::spawn(operation, move || ctx.request_repaint()));
    }

    /// Open a conflict dialog for the first operation waiting on one, unless another
    /// dialog is already showing (the worker simply waits).
    fn open_pending_conflict(&mut self) {
        if self.dialog.is_some() {
            return;
        }
        self.dialog = self.operations.iter().find_map(|handle| {
            handle
                .pending_conflict()
                .map(|question| Dialog::conflict(handle.id(), question))
        });
    }

    /// The running operation with id `op_id`, if it is still running.
    fn operation(&self, op_id: u64) -> Option<&OpHandle> {
        self.operations.iter().find(|handle| handle.id() == op_id)
    }

    /// Apply Ctrl+scroll (and pinch) zoom, and remember the zoom level.
    fn handle_zoom(&mut self, ctx: &egui::Context) {
        let delta = ctx.input(|input| input.zoom_delta());
        if delta != 1.0 {
            let zoom = (ctx.zoom_factor() * delta).clamp(MIN_ZOOM, MAX_ZOOM);
            ctx.set_zoom_factor(zoom);
        }
        self.settings.zoom = ctx.zoom_factor();
    }

    /// Shortcuts, cursor movement and find-as-you-type for the active lister.
    fn handle_keyboard(&mut self, ctx: &egui::Context) {
        if let Some(command) = self.keymap.consume(ctx) {
            return self.execute(command, ctx);
        }
        // In the thumbnail grid Up/Down move a whole row and Left/Right one tile; in
        // the table a "row" is one entry and Left/Right do nothing.
        let (row, sideways) = match self.grid_columns[self.active_index()] {
            Some(columns) => (isize::try_from(columns).unwrap_or(isize::MAX), 1),
            None => (1, 0),
        };
        let (movement, modifiers, typed, time) = ctx.input(|input| {
            let movement = [
                (Key::ArrowUp, -row),
                (Key::ArrowDown, row),
                (Key::ArrowLeft, -sideways),
                (Key::ArrowRight, sideways),
                (Key::PageUp, -PAGE_ROWS.saturating_mul(row)),
                (Key::PageDown, PAGE_ROWS.saturating_mul(row)),
                (Key::Home, isize::MIN),
                (Key::End, isize::MAX),
            ]
            .into_iter()
            .filter(|&(_, delta)| delta != 0)
            .find(|&(key, _)| input.key_pressed(key))
            .map(|(_, delta)| delta);
            let typed: String = input
                .events
                .iter()
                .filter_map(|event| match event {
                    Event::Text(text) => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            (movement, input.modifiers, typed, input.time)
        });
        if let Some(delta) = movement {
            let mode = if modifiers.shift {
                SelectMode::Range
            } else if modifiers.command {
                SelectMode::CursorOnly
            } else {
                SelectMode::Replace
            };
            self.active_tab_mut().move_cursor(delta, mode);
        }
        self.type_ahead(&typed, time);
    }

    /// Jump to the first entry starting with what the user has been typing.
    fn type_ahead(&mut self, typed: &str, time: f64) {
        if typed.is_empty() {
            return;
        }
        if time - self.type_ahead.last_input > TYPE_AHEAD_RESET_SECS {
            self.type_ahead.buffer.clear();
        }
        self.type_ahead.last_input = time;
        // A leading space is the selection-toggle key, not part of a name.
        if self.type_ahead.buffer.is_empty() && typed.trim().is_empty() {
            return;
        }
        self.type_ahead.buffer.push_str(&typed.to_lowercase());
        let prefix = self.type_ahead.buffer.clone();
        self.active_tab_mut().jump_to_prefix(&prefix);
    }

    /// Top toolbar: view toggles, theme, zoom and help.
    fn toolbar(&mut self, ui: &mut Ui) -> Option<Command> {
        let mut command = None;
        egui::Panel::top("toolbar").show(ui, |ui| {
            ui.horizontal(|ui| {
                let toggles = [
                    (Command::ToggleDualPane, self.settings.dual_pane),
                    (Command::ToggleSidebar, self.settings.show_sidebar),
                    (Command::TogglePreview, self.settings.show_preview),
                    (Command::ToggleHidden, self.settings.show_hidden),
                    (
                        Command::ToggleThumbnails,
                        self.settings.shows_thumbnails(self.active_tab().path()),
                    ),
                ];
                for (toggle, on) in toggles {
                    if command_button(ui, &self.keymap, toggle, Some(on)) {
                        command = Some(toggle);
                    }
                }
                if self.layout_menu(ui) {
                    command = Some(Command::CustomizeToolbar);
                }
                ui.separator();
                for &action in &self.settings.toolbar {
                    if command_button(ui, &self.keymap, action, None) {
                        command = Some(action);
                    }
                }
                ui.separator();
                let mut theme = self.settings.theme;
                egui::ComboBox::from_label("Theme")
                    .selected_text(theme.label())
                    .show_ui(ui, |ui| {
                        for option in Theme::ALL {
                            ui.selectable_value(&mut theme, option, option.label());
                        }
                    });
                if theme != self.settings.theme {
                    self.settings.theme = theme;
                    theme.apply(ui.ctx());
                }
                let zoom_text = format!("Zoom {:.0}%", self.settings.zoom * 100.0);
                if ui
                    .button(zoom_text)
                    .on_hover_text("Ctrl+scroll to zoom; click to reset")
                    .clicked()
                {
                    ui.ctx().set_zoom_factor(1.0);
                }
                for action in [Command::OpenSettings, Command::Shortcuts] {
                    if command_button(ui, &self.keymap, action, None) {
                        command = Some(action);
                    }
                }
            });
        });
        command
    }

    /// The Layout menu: lister split, panel placement, and saved layouts.
    ///
    /// # Returns
    ///
    /// `true` when "Customize toolbar" was chosen.
    fn layout_menu(&mut self, ui: &mut Ui) -> bool {
        let mut customize = false;
        ui.menu_button("Layout", |ui| {
            let settings = &mut self.settings;
            let mut stacked = settings.split == Split::Stacked;
            if ui.checkbox(&mut stacked, "Stack listers").changed() {
                settings.split = if stacked {
                    Split::Stacked
                } else {
                    Split::SideBySide
                };
            }
            let mut sidebar_right = settings.sidebar_side == SidebarSide::Right;
            if ui
                .checkbox(&mut sidebar_right, "Sidebar on the right")
                .changed()
            {
                settings.sidebar_side = if sidebar_right {
                    SidebarSide::Right
                } else {
                    SidebarSide::Left
                };
            }
            let mut preview_bottom = settings.preview_place == PreviewPlace::Bottom;
            if ui
                .checkbox(&mut preview_bottom, "Preview at the bottom")
                .changed()
            {
                settings.preview_place = if preview_bottom {
                    PreviewPlace::Bottom
                } else {
                    PreviewPlace::Right
                };
            }
            ui.separator();
            let mut load = None;
            let mut delete = None;
            for (index, layout) in settings.layouts.iter().enumerate() {
                let response = ui.button(layout.name.as_str());
                if response.clicked() {
                    load = Some(index);
                }
                response.context_menu(|ui| {
                    if ui.button("Delete layout").clicked() {
                        delete = Some(index);
                        ui.close();
                    }
                });
            }
            if ui.button("Save current layout...").clicked() {
                self.dialog = Some(Dialog::SaveLayout(String::new()));
                ui.close();
            }
            if let Some(index) = delete {
                self.settings.layouts.remove(index);
            }
            if let Some(index) = load {
                self.load_layout(index, ui.ctx());
                ui.close();
            }
            ui.separator();
            customize = ui.button("Customize toolbar...").clicked();
            if customize {
                ui.close();
            }
        });
        customize
    }

    /// Switch to saved layout `index`, reopening the listers on its tabs.
    fn load_layout(&mut self, index: usize, ctx: &egui::Context) {
        let Some(layout) = self.settings.layouts.get(index).cloned() else {
            return;
        };
        self.settings.apply_layout(&layout);
        let settings = &self.settings;
        self.panes = [0, 1].map(|pane| {
            Pane::new(
                &settings.tabs[pane],
                settings.active_tabs[pane],
                settings.show_hidden,
                ctx,
            )
        });
        self.set_status(format!("Layout \"{}\" loaded", layout.name), false);
    }

    /// Bottom function bar (Opus / commander style), progress and status.
    fn function_bar(&mut self, ui: &mut Ui) -> Option<Command> {
        let mut command = None;
        egui::Panel::bottom("function_bar").show(ui, |ui| {
            for handle in &self.operations {
                ui.horizontal(|ui| {
                    if ui.small_button("Cancel").clicked() {
                        handle.cancel();
                    }
                    let (done, total) = handle.files();
                    ui.add(
                        egui::ProgressBar::new(handle.fraction())
                            .text(format!("{}: {done} of {total}", handle.label())),
                    );
                });
            }
            ui.horizontal(|ui| {
                for action in [
                    Command::Rename,
                    Command::Copy,
                    Command::Move,
                    Command::NewFolder,
                    Command::Trash,
                    Command::CalcSizes,
                ] {
                    if command_button(ui, &self.keymap, action, None) {
                        command = Some(action);
                    }
                }
                if let Some(status) = &self.status {
                    ui.separator();
                    if status.is_error {
                        ui.colored_label(ui.visuals().error_fg_color, &status.text);
                    } else {
                        ui.label(&status.text);
                    }
                }
            });
        });
        command
    }

    /// Draw one or two listers and return their outputs (index, output).
    fn listers(&mut self, ui: &mut Ui) -> Vec<(usize, ListerOutput)> {
        let active = self.active_index();
        let folder_color = self.settings.theme.folder_color();
        let columns = &self.settings.columns;
        let keymap = &self.keymap;
        let shows_thumbnails = [0, 1].map(|index| {
            self.settings
                .shows_thumbnails(self.panes[index].tab().path())
        });
        let thumbnails = &mut self.thumbnails;
        let style = |index: usize| ListerStyle {
            is_active: index == active,
            folder_color,
            columns,
            keymap,
        };
        if !self.settings.dual_pane {
            let grid = shows_thumbnails[active].then_some(thumbnails);
            let output = show_lister(ui, &mut self.panes[active], active, style(active), grid);
            return vec![(active, output)];
        }
        let [left, right] = &mut self.panes;
        let mut outputs = Vec::with_capacity(2);
        // The first lister is a resizable panel (left, or top when stacked); the
        // second fills the rest. The splitter is clamped so neither is squeezed away.
        let (first, extent, minimum) = match self.settings.split {
            Split::SideBySide => (
                egui::Panel::left("left_lister"),
                ui.available_width(),
                MIN_LISTER_WIDTH,
            ),
            Split::Stacked => (
                egui::Panel::top("top_lister"),
                ui.available_height(),
                MIN_LISTER_HEIGHT,
            ),
        };
        let maximum = (extent - minimum).max(minimum);
        first
            .resizable(true)
            .default_size(extent / 2.0)
            .size_range(minimum..=maximum)
            .frame(egui::Frame::NONE)
            .show(ui, |ui| {
                let grid = shows_thumbnails[0].then_some(&mut *thumbnails);
                outputs.push((0, show_lister(ui, left, 0, style(0), grid)));
            });
        egui::CentralPanel::no_frame().show(ui, |ui| {
            let grid = shows_thumbnails[1].then_some(thumbnails);
            outputs.push((1, show_lister(ui, right, 1, style(1), grid)));
        });
        outputs
    }

    /// Show the open dialog, and act on it when confirmed.
    fn show_dialog(&mut self, ctx: &egui::Context) {
        let Some(dialog) = self.dialog.as_mut() else {
            return;
        };
        match dialog.show(ctx) {
            DialogOutcome::Pending => {}
            DialogOutcome::Cancelled => {
                if let Some(Dialog::Conflict { op_id, .. }) = self.dialog.take()
                    && let Some(handle) = self.operation(op_id)
                {
                    handle.cancel();
                }
            }
            DialogOutcome::Confirmed => {
                if let Some(dialog) = self.dialog.take() {
                    self.apply_dialog(dialog, ctx);
                }
            }
        }
    }

    fn apply_dialog(&mut self, dialog: Dialog, ctx: &egui::Context) {
        match dialog {
            Dialog::Transfer {
                kind,
                sources,
                destination,
                policy,
            } => {
                let destination = PathBuf::from(destination.trim());
                if !destination.is_dir() {
                    return self
                        .set_status(format!("Not a folder: {}", destination.display()), true);
                }
                self.settings.conflict_policy = policy;
                let operation = Operation::Transfer {
                    kind,
                    sources,
                    destination,
                    policy,
                };
                self.spawn_operation(operation, ctx);
            }
            Dialog::Delete { sources, permanent } => {
                self.spawn_operation(Operation::Delete { sources, permanent }, ctx);
            }
            Dialog::Conflict {
                op_id,
                apply_to_all,
                choice,
                ..
            } => {
                if let (Some(handle), Some(choice)) = (self.operation(op_id), choice) {
                    handle.answer(choice, apply_to_all);
                }
            }
            Dialog::NewFolder { dir, name } => match ops::create_folder(&dir, &name) {
                Ok(_) => self.active_tab_mut().refresh_and_focus(name.trim(), ctx),
                Err(error) => self.set_status(error.to_string(), true),
            },
            Dialog::Settings(preferences) => {
                let theme = preferences.theme;
                if let Err(message) = self.settings.apply_preferences(preferences) {
                    self.set_status(message, true);
                }
                theme.apply(ctx);
                apply_text_scale(ctx, self.settings.text_scale);
            }
            Dialog::BatchRename(rename) => self.apply_batch_rename(*rename, ctx),
            Dialog::SaveLayout(name) => {
                let name = name.trim();
                if name.is_empty() {
                    return self.set_status("A layout needs a name", true);
                }
                let tabs = self.panes.each_ref().map(Pane::tab_paths);
                let active = self.panes.each_ref().map(Pane::active_index);
                let layout = self.settings.capture_layout(name.to_owned(), tabs, active);
                self.settings.save_layout(layout);
                self.set_status(format!("Layout \"{name}\" saved"), false);
            }
            Dialog::Shortcuts(editor) => {
                self.settings.key_overrides = editor.into_overrides();
                self.keymap = Keymap::new(&self.settings.key_overrides);
            }
            Dialog::Toolbar(commands) => self.settings.toolbar = commands,
        }
    }
}

/// A button labelled with a command and its shortcut; `Some(on)` draws a toggle.
///
/// # Returns
///
/// `true` if clicked.
fn command_button(ui: &mut Ui, keymap: &Keymap, command: Command, toggled: Option<bool>) -> bool {
    let shortcut = keymap
        .shortcut(command)
        .map(|s| ui.ctx().format_shortcut(&s));
    let text = match &shortcut {
        Some(keys) if toggled.is_none() => format!("{keys} {}", command.label()),
        _ => command.label().to_owned(),
    };
    let button = match toggled {
        Some(on) => egui::Button::selectable(on, text),
        None => egui::Button::new(text),
    };
    let response = ui.add(button);
    let response = match shortcut {
        Some(keys) => response.on_hover_text(keys),
        None => response,
    };
    response.clicked()
}

impl eframe::App for ExplorerApp {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_background(&ctx);
        self.update_title(&ctx);
        self.open_pending_conflict();
        self.handle_zoom(&ctx);
        // Text boxes still get Ctrl+X/C/V for text (the app receives those keys itself).
        if ctx.text_edit_focused() {
            self.clipboard.forward_text_shortcuts(&ctx);
        }
        // Listers own the keyboard unless a text box (filter, path, rename, dialog) is
        // being edited. egui drops a text box's focus at the start of the frame in which
        // Escape or Enter ends the edit, so also skip that frame: the key belongs to the
        // text box (e.g. Escape cancels a rename) and must not trigger a shortcut too.
        let text_editing = ctx.text_edit_focused() || self.text_was_focused;
        if self.dialog.is_none() && !text_editing {
            // egui moves focus between buttons on Tab/arrows before this code runs;
            // drop that focus so those keys drive the listers instead.
            ctx.memory_mut(|memory| {
                if let Some(id) = memory.focused() {
                    memory.surrender_focus(id);
                }
            });
            self.handle_keyboard(&ctx);
        }

        let mut commands: Vec<Command> = Vec::new();
        commands.extend(self.toolbar(ui));
        commands.extend(self.function_bar(ui));
        if self.settings.show_sidebar {
            let current = self.active_tab().path().to_path_buf();
            let panel = match self.settings.sidebar_side {
                // A separate id per side, so each placement remembers its own size.
                SidebarSide::Left => egui::Panel::left("sidebar_left"),
                SidebarSide::Right => egui::Panel::right("sidebar_right"),
            };
            let action = panel
                .resizable(true)
                .default_size(220.0)
                .show(ui, |ui| {
                    self.sidebar.show(ui, &self.settings.favorites, &current)
                })
                .inner;
            match action {
                Some(SidebarAction::Navigate(path)) => self.active_tab_mut().navigate(path, &ctx),
                Some(SidebarAction::RemoveFavorite(index)) => {
                    self.settings.favorites.remove(index);
                }
                Some(SidebarAction::Drop(request)) => self.drop_items(&request, &ctx),
                None => {}
            }
        }
        if self.search_panel.is_open() {
            let folder = self.active_tab().path().to_path_buf();
            let reveal = egui::Panel::bottom("search_panel")
                .resizable(true)
                .default_size(240.0)
                .show(ui, |ui| self.search_panel.show(ui, &folder))
                .inner;
            if let Some(item) = reveal {
                self.active_tab_mut().reveal(&item, &ctx);
            }
        }
        if self.settings.show_preview {
            let tab = self.active_tab();
            let cursor = tab
                .cursor_entry()
                .map(|entry| tab.path().join(entry.os_name()));
            // A separate id per placement: a width remembered on the right must not
            // become the height at the bottom.
            let (panel, default_size) = match self.settings.preview_place {
                PreviewPlace::Right => (egui::Panel::right("preview_right"), 320.0),
                PreviewPlace::Bottom => (egui::Panel::bottom("preview_bottom"), 240.0),
            };
            panel
                .resizable(true)
                .default_size(default_size)
                .show(ui, |ui| {
                    // Keep the panel's size even when the preview is a single line
                    // ("Nothing selected"), instead of shrinking to fit it. This must be
                    // a minimum set before the content: allocating the leftover space
                    // after it adds an item-spacing gap whenever the content already
                    // fills the panel, and the panel then grows by that gap every frame.
                    ui.set_min_size(ui.available_size());
                    self.preview.show(ui, cursor);
                });
        }
        let outputs = egui::CentralPanel::default()
            .show(ui, |ui| self.listers(ui))
            .inner;
        self.thumbnails.publish();
        self.grid_columns = [None; 2];
        for (index, output) in &outputs {
            self.grid_columns[*index] = output.grid_columns;
        }
        self.drop_external_files(&outputs, &ctx);
        for (index, output) in outputs {
            if output.activated {
                self.settings.active_pane = index;
            }
            if let Some(request) = output.drop {
                self.drop_items(&request, &ctx);
            }
            if let Some(tab_move) = output.tab_move {
                self.move_tab(tab_move);
            }
            if let Some(columns) = output.columns {
                self.settings.columns = columns;
            }
            if let Some((original, name)) = output.rename {
                self.finish_rename(index, &original, &name, &ctx);
            }
            if let Some(error) = output.error {
                self.set_status(error, true);
            }
            commands.extend(output.command);
        }
        for command in commands {
            self.execute(command, &ctx);
        }

        self.text_was_focused = ctx.text_edit_focused();
        dnd::show_drag_label(&ctx);
        self.show_dialog(&ctx);
        if !self.operations.is_empty() {
            ctx.request_repaint_after(PROGRESS_REPAINT);
        }
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        // `each_ref` turns `&[Pane; 2]` into `[&Pane; 2]` so `map` can borrow each pane.
        self.settings.tabs = self.panes.each_ref().map(Pane::tab_paths);
        self.settings.active_tabs = self.panes.each_ref().map(Pane::active_index);
        eframe::set_value(storage, eframe::APP_KEY, &self.settings);
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::Mutex;

    use super::*;

    /// Two folders holding 3 and 5 bytes.
    fn folders() -> (tempfile::TempDir, Vec<PathBuf>) {
        let temp = tempfile::tempdir().expect("create temp dir");
        let paths = vec![temp.path().join("small"), temp.path().join("large")];
        for (path, bytes) in paths.iter().zip([3_usize, 5]) {
            fs::create_dir(path).expect("create folder");
            fs::write(path.join("file"), vec![0_u8; bytes]).expect("write file");
        }
        (temp, paths)
    }

    fn run(paths: &[PathBuf], indexed: &HashMap<PathBuf, u64>) -> Vec<SizeUpdate> {
        let updates = Mutex::new(Vec::new());
        verify_folder_sizes(paths, indexed, &|update| {
            updates.lock().expect("lock updates").push(update);
        });
        updates.into_inner().expect("updates")
    }

    #[test]
    fn indexed_sizes_come_first_then_are_verified() {
        let (_temp, paths) = folders();
        let indexed = HashMap::from([(paths[0].clone(), 3), (paths[1].clone(), 5)]);
        let updates = run(&paths, &indexed);
        assert_eq!(
            updates[0],
            SizeUpdate::Size(paths[0].clone(), 3),
            "index first"
        );
        let summary = SizeSummary {
            folders: 2,
            from_index: 2,
            corrected: 0,
        };
        assert_eq!(updates.last(), Some(&SizeUpdate::Finished(summary)));
        assert!(!summary.message().1, "a verified index is not a warning");
    }

    #[test]
    fn a_stale_index_is_corrected_and_reported() {
        let (_temp, paths) = folders();
        // The index claims "large" holds 9,999 bytes; it really holds 5.
        let indexed = HashMap::from([(paths[0].clone(), 3), (paths[1].clone(), 9_999)]);
        let updates = run(&paths, &indexed);
        assert!(
            updates.contains(&SizeUpdate::Size(paths[1].clone(), 5)),
            "exact size sent"
        );
        let Some(SizeUpdate::Finished(summary)) = updates.last() else {
            panic!("missing summary");
        };
        assert_eq!(summary.corrected, 1);
        let (message, is_warning) = summary.message();
        assert!(is_warning && message.contains("1 differed"), "{message}");
    }

    #[test]
    fn without_an_index_everything_is_measured() {
        let (_temp, paths) = folders();
        let updates = run(&paths, &HashMap::new());
        assert_eq!(updates.len(), 3, "two sizes and a summary");
        let Some(SizeUpdate::Finished(summary)) = updates.last() else {
            panic!("missing summary");
        };
        assert_eq!(summary.message().0, "Measured 2 folder size(s)");
    }
}
