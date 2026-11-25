//! User commands and their keyboard shortcuts.
//!
//! Every action (keyboard, function bar, context menu) is expressed as a [`Command`]
//! so there is exactly one code path per action.

use egui::{Key, KeyboardShortcut, Modifiers};

/// An action the user can trigger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Command {
    /// Open the cursor item: enter a folder or launch a file with its default app.
    Open,
    /// Show the cursor folder in the other lister.
    OpenInOtherPane,
    /// Go to the parent folder.
    GoUp,
    /// Go back in history.
    Back,
    /// Go forward in history.
    Forward,
    /// Reload listings and the folder tree.
    Refresh,
    /// Copy the selection to the other lister's folder.
    Copy,
    /// Move the selection to the other lister's folder.
    Move,
    /// Rename the cursor item.
    Rename,
    /// Create a folder in the current folder.
    NewFolder,
    /// Move the selection to the recycle bin / trash.
    Trash,
    /// Permanently delete the selection.
    Delete,
    /// Calculate the size of selected (or all) folders.
    CalcSizes,
    /// Select every visible item.
    SelectAll,
    /// Clear the selection.
    DeselectAll,
    /// Toggle selection of the cursor item.
    ToggleSelection,
    /// Swap the left and right listers.
    SwapPanes,
    /// Make the other lister show the current folder.
    MirrorPane,
    /// Open a new tab on the current folder.
    NewTab,
    /// Close the current tab.
    CloseTab,
    /// Switch to the next tab.
    NextTab,
    /// Move focus to the other lister.
    SwitchPane,
    /// Show or hide hidden files.
    ToggleHidden,
    /// Toggle between one and two listers.
    ToggleDualPane,
    /// Show or hide the sidebar.
    ToggleSidebar,
    /// Show or hide the preview pane.
    TogglePreview,
    /// Edit the path bar.
    FocusPath,
    /// Focus the quick filter.
    FocusFilter,
    /// Add the current folder to favorites.
    AddFavorite,
    /// Copy the selected paths to the clipboard.
    CopyPath,
    /// Reverse the last move or rename.
    Undo,
    /// Put the selection on the system clipboard.
    ClipboardCopy,
    /// Put the selection on the clipboard, to be moved when pasted.
    ClipboardCut,
    /// Copy or move the clipboard's files into the current folder.
    ClipboardPaste,
    /// Clear the quick filter.
    ClearFilter,
    /// Open the settings window.
    OpenSettings,
    /// Show or hide the search panel.
    Search,
    /// Rename the selection with find/replace or a template.
    BatchRename,
}

impl Command {
    /// Short label for buttons and menus.
    pub fn label(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::OpenInOtherPane => "Open in other lister",
            Self::GoUp => "Parent folder",
            Self::Back => "Back",
            Self::Forward => "Forward",
            Self::Refresh => "Refresh",
            Self::Copy => "Copy",
            Self::Move => "Move",
            Self::Rename => "Rename",
            Self::NewFolder => "New folder",
            Self::Trash => "Delete",
            Self::Delete => "Delete permanently",
            Self::CalcSizes => "Get sizes",
            Self::SelectAll => "Select all",
            Self::DeselectAll => "Select none",
            Self::ToggleSelection => "Toggle selection",
            Self::SwapPanes => "Swap listers",
            Self::MirrorPane => "Same folder in other lister",
            Self::NewTab => "New tab",
            Self::CloseTab => "Close tab",
            Self::NextTab => "Next tab",
            Self::SwitchPane => "Switch lister",
            Self::ToggleHidden => "Show hidden files",
            Self::ToggleDualPane => "Dual listers",
            Self::ToggleSidebar => "Sidebar",
            Self::TogglePreview => "Preview",
            Self::FocusPath => "Edit path",
            Self::FocusFilter => "Quick filter",
            Self::AddFavorite => "Add to favorites",
            Self::CopyPath => "Copy path",
            Self::Undo => "Undo",
            Self::ClipboardCopy => "Copy to clipboard",
            Self::ClipboardCut => "Cut to clipboard",
            Self::ClipboardPaste => "Paste",
            Self::ClearFilter => "Clear filter",
            Self::OpenSettings => "Settings",
            Self::Search => "Search",
            Self::BatchRename => "Batch rename",
        }
    }

    /// The primary shortcut for this command, if it has one.
    pub fn shortcut(self) -> Option<KeyboardShortcut> {
        SHORTCUTS
            .iter()
            .find(|(_, command)| *command == self)
            .map(|(shortcut, _)| *shortcut)
    }
}

/// Shorthand to keep the table below readable.
const fn key(modifiers: Modifiers, key: Key) -> KeyboardShortcut {
    KeyboardShortcut::new(modifiers, key)
}

/// `COMMAND` is Ctrl on Windows/Linux (and Cmd on macOS).
const CTRL: Modifiers = Modifiers::COMMAND;
const CTRL_SHIFT: Modifiers = Modifiers::COMMAND.plus(Modifiers::SHIFT);
const NONE: Modifiers = Modifiers::NONE;

/// All shortcuts, checked in order. egui ignores *extra* Shift when matching, so
/// every Shift variant must come before the same key without Shift.
pub const SHORTCUTS: &[(KeyboardShortcut, Command)] = &[
    (key(NONE, Key::Enter), Command::Open),
    (key(CTRL, Key::Enter), Command::OpenInOtherPane),
    (key(NONE, Key::Backspace), Command::GoUp),
    (key(Modifiers::ALT, Key::ArrowUp), Command::GoUp),
    (key(Modifiers::ALT, Key::ArrowLeft), Command::Back),
    (key(Modifiers::ALT, Key::ArrowRight), Command::Forward),
    (key(CTRL_SHIFT, Key::R), Command::BatchRename),
    (key(CTRL, Key::R), Command::Refresh),
    (key(NONE, Key::F2), Command::Rename),
    (key(NONE, Key::F5), Command::Copy),
    (key(NONE, Key::F6), Command::Move),
    (key(NONE, Key::F7), Command::NewFolder),
    (key(Modifiers::SHIFT, Key::F8), Command::Delete),
    (key(Modifiers::SHIFT, Key::Delete), Command::Delete),
    (key(NONE, Key::F8), Command::Trash),
    (key(NONE, Key::Delete), Command::Trash),
    (key(CTRL, Key::G), Command::CalcSizes),
    (key(CTRL_SHIFT, Key::A), Command::DeselectAll),
    (key(CTRL, Key::A), Command::SelectAll),
    (key(NONE, Key::Space), Command::ToggleSelection),
    (key(NONE, Key::Insert), Command::ToggleSelection),
    (key(CTRL, Key::U), Command::SwapPanes),
    (key(CTRL, Key::M), Command::MirrorPane),
    (key(CTRL, Key::T), Command::NewTab),
    (key(CTRL, Key::W), Command::CloseTab),
    (key(CTRL, Key::Tab), Command::NextTab),
    (key(NONE, Key::Tab), Command::SwitchPane),
    (key(CTRL, Key::H), Command::ToggleHidden),
    (key(CTRL_SHIFT, Key::D), Command::ToggleDualPane),
    (key(CTRL_SHIFT, Key::B), Command::ToggleSidebar),
    (key(Modifiers::ALT, Key::P), Command::TogglePreview),
    (key(CTRL, Key::L), Command::FocusPath),
    (key(CTRL_SHIFT, Key::F), Command::Search),
    (key(CTRL, Key::F), Command::FocusFilter),
    (key(CTRL, Key::D), Command::AddFavorite),
    (key(CTRL_SHIFT, Key::C), Command::CopyPath),
    (key(CTRL, Key::Z), Command::Undo),
    (key(CTRL, Key::C), Command::ClipboardCopy),
    (key(CTRL, Key::X), Command::ClipboardCut),
    (key(CTRL, Key::V), Command::ClipboardPaste),
    (key(NONE, Key::Escape), Command::ClearFilter),
    (key(CTRL, Key::Comma), Command::OpenSettings),
];

/// Consume the first shortcut pressed this frame and return its command.
///
/// # Arguments
///
/// * `ctx` - egui context whose input is inspected (matched keys are consumed).
///
/// # Returns
///
/// The triggered command, if any.
pub fn consume_shortcut(ctx: &egui::Context) -> Option<Command> {
    ctx.input_mut(|input| {
        SHORTCUTS
            .iter()
            .find(|(shortcut, _)| input.consume_shortcut(shortcut))
            .map(|&(_, command)| command)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shift_variants_precede_plain_keys() {
        for (index, (shortcut, _)) in SHORTCUTS.iter().enumerate() {
            if shortcut.modifiers.shift {
                continue;
            }
            let shadowed = SHORTCUTS[index + 1..].iter().any(|(later, _)| {
                later.logical_key == shortcut.logical_key
                    && later.modifiers.shift
                    // Struct-update syntax: copy `later.modifiers` but with `shift` cleared.
                    && Modifiers {
                        shift: false,
                        ..later.modifiers
                    } == shortcut.modifiers
            });
            assert!(!shadowed, "{shortcut:?} shadows a later Shift variant");
        }
    }

    #[test]
    fn no_duplicate_shortcuts() {
        for (index, (shortcut, _)) in SHORTCUTS.iter().enumerate() {
            assert!(
                !SHORTCUTS[index + 1..]
                    .iter()
                    .any(|(later, _)| later == shortcut),
                "duplicate {shortcut:?}"
            );
        }
    }

    #[test]
    fn primary_shortcut_lookup() {
        assert_eq!(Command::Copy.shortcut(), Some(key(NONE, Key::F5)));
        assert_eq!(
            Command::Delete.shortcut(),
            Some(key(Modifiers::SHIFT, Key::F8))
        );
    }
}
