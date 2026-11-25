//! Drag and drop of files between listers, folder rows and the sidebar.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::{Context, DragAndDrop, Modifiers, Response, Stroke, StrokeKind, vec2};

use crate::archive;
use crate::ops::TransferKind;

/// The files being dragged inside the app (the drag-and-drop payload).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraggedItems {
    paths: Vec<PathBuf>,
}

impl DraggedItems {
    /// Wrap the paths of the items being dragged.
    ///
    /// # Arguments
    ///
    /// * `paths` - Full paths of the dragged files and folders.
    pub fn new(paths: Vec<PathBuf>) -> Self {
        Self { paths }
    }

    /// Whether items are being dragged inside the app right now.
    ///
    /// # Arguments
    ///
    /// * `ctx` - egui context.
    pub fn is_being_dragged(ctx: &Context) -> bool {
        DragAndDrop::has_payload_of_type::<Self>(ctx)
    }

    /// Full paths of the dragged items.
    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    /// Whether dropping into `destination` would do anything: never into a dragged
    /// folder or below it, and not back into the folder the items came from.
    ///
    /// # Arguments
    ///
    /// * `destination` - The folder under the pointer.
    pub fn can_drop_into(&self, destination: &Path) -> bool {
        !self.paths.is_empty()
            && !self.paths.iter().any(|path| destination.starts_with(path))
            && !self
                .paths
                .iter()
                .all(|path| path.parent() == Some(destination))
    }
}

/// A lister tab being dragged (the drag-and-drop payload for tabs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DraggedTab {
    /// The lister the tab belongs to.
    pub pane: usize,
    /// Its position in that lister's tab strip.
    pub index: usize,
}

/// A tab dropped onto a tab strip: move it there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TabMove {
    /// Where the tab came from.
    pub from: DraggedTab,
    /// The lister it was dropped on.
    pub to_pane: usize,
    /// The position it should take there (it is inserted before this tab).
    pub to_index: usize,
}

/// A completed drop for the app to carry out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DropRequest {
    /// What was dropped.
    pub items: Arc<DraggedItems>,
    /// The folder it was dropped into.
    pub destination: PathBuf,
}

/// The state of one drop target this frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DropState {
    /// Nothing droppable is over the target.
    Idle,
    /// Items are hovering over the target (it is highlighted).
    Hovered,
    /// Items were released onto the target.
    Dropped(DropRequest),
}

/// Treat `response`'s area as a drop target for the folder `destination`: highlight
/// it while acceptable items hover over it, and return the drop on release.
///
/// # Arguments
///
/// * `response` - The widget acting as the target.
/// * `destination` - The folder that receives dropped items.
/// * `highlight` - Whether to outline the target while items hover over it.
///
/// # Returns
///
/// Whether items are hovering, were dropped, or neither.
pub fn drop_target(response: &Response, destination: &Path, highlight: bool) -> DropState {
    let acceptable = response
        .dnd_hover_payload::<DraggedItems>()
        .is_some_and(|items| items.can_drop_into(destination));
    if !acceptable {
        return DropState::Idle;
    }
    if highlight {
        let color = response.ctx.global_style().visuals.selection.bg_fill;
        response.ctx.layer_painter(response.layer_id).rect_stroke(
            response.rect,
            2.0,
            Stroke::new(2.0, color),
            StrokeKind::Inside,
        );
    }
    match response.dnd_release_payload::<DraggedItems>() {
        Some(items) => DropState::Dropped(DropRequest {
            items,
            destination: destination.to_path_buf(),
        }),
        None => DropState::Hovered,
    }
}

/// Copy or move? Ctrl copies and Shift moves; otherwise, like Windows Explorer,
/// items move within a drive and are copied to a different drive.
///
/// # Arguments
///
/// * `modifiers` - Keys held when the items were dropped.
/// * `source` - One of the dropped items.
/// * `destination` - The folder they were dropped into.
pub fn drop_kind(modifiers: Modifiers, source: &Path, destination: &Path) -> TransferKind {
    // Items in an archive can only be copied out of it (archives are read-only).
    if modifiers.command || archive::locate(source).is_some() {
        TransferKind::Copy
    } else if modifiers.shift || same_volume(source, destination) {
        TransferKind::Move
    } else {
        TransferKind::Copy
    }
}

/// Whether two paths are on the same drive (Windows: the same drive or share prefix).
#[cfg(windows)]
fn same_volume(left: &Path, right: &Path) -> bool {
    use std::path::Component;
    let prefix = |path: &Path| match path.components().next() {
        Some(Component::Prefix(prefix)) => Some(prefix.as_os_str().to_ascii_uppercase()),
        _ => None,
    };
    prefix(left) == prefix(right)
}

/// Whether two paths are on the same file system (Unix: the same device id).
#[cfg(unix)]
fn same_volume(left: &Path, right: &Path) -> bool {
    // Trait import: adds `dev()` (the device id) to `Metadata` on Unix.
    use std::os::unix::fs::MetadataExt;
    matches!(
        (std::fs::symlink_metadata(left), std::fs::metadata(right)),
        (Ok(left), Ok(right)) if left.dev() == right.dev()
    )
}

/// While items are dragged, show how many beside the pointer, with the key hints.
///
/// # Arguments
///
/// * `ctx` - egui context.
pub fn show_drag_label(ctx: &Context) {
    let (Some(items), Some(pointer)) = (
        DragAndDrop::payload::<DraggedItems>(ctx),
        ctx.pointer_latest_pos(),
    ) else {
        return;
    };
    egui::Area::new(egui::Id::unique("drag_label"))
        .order(egui::Order::Tooltip)
        .interactable(false)
        .fixed_pos(pointer + vec2(16.0, 12.0))
        .show(ctx, |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.label(format!(
                    "{} item(s)   Ctrl: copy   Shift: move",
                    items.paths().len()
                ));
            });
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(paths: &[&str]) -> DraggedItems {
        DraggedItems::new(paths.iter().map(PathBuf::from).collect())
    }

    #[test]
    fn cannot_drop_into_itself_or_its_own_folder() {
        let dragged = items(&["/data/photos", "/data/notes.txt"]);
        assert!(!dragged.can_drop_into(Path::new("/data/photos")));
        assert!(!dragged.can_drop_into(Path::new("/data/photos/2026")));
        assert!(
            !dragged.can_drop_into(Path::new("/data")),
            "own folder is a no-op"
        );
        assert!(dragged.can_drop_into(Path::new("/backup")));
        assert!(!items(&[]).can_drop_into(Path::new("/backup")));
    }

    #[test]
    fn modifiers_override_the_default_kind() {
        let here = std::env::temp_dir();
        let ctrl = Modifiers::COMMAND;
        assert_eq!(drop_kind(ctrl, &here, &here), TransferKind::Copy);
        assert_eq!(
            drop_kind(Modifiers::SHIFT, &here, &here),
            TransferKind::Move
        );
        // Same drive / file system, no keys held: move.
        assert_eq!(drop_kind(Modifiers::NONE, &here, &here), TransferKind::Move);
    }

    #[cfg(windows)]
    #[test]
    fn different_windows_drives_copy() {
        assert!(same_volume(Path::new(r"C:\a"), Path::new(r"c:\b")));
        assert!(!same_volume(Path::new(r"C:\a"), Path::new(r"D:\b")));
        assert_eq!(
            drop_kind(Modifiers::NONE, Path::new(r"C:\a"), Path::new(r"D:\b")),
            TransferKind::Copy
        );
    }
}
