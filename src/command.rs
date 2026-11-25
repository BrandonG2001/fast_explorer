//! User commands and their keyboard shortcuts.
//!
//! Every action (keyboard, function bar, context menu) is expressed as a [`Command`]
//! so there is exactly one code path per action.

use std::cmp::Reverse;
use std::collections::HashSet;

use egui::{Key, KeyboardShortcut, Modifiers};
use serde::{Deserialize, Serialize};

/// An action the user can trigger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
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
    /// Show the active lister as thumbnails instead of a detail table.
    ToggleThumbnails,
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
    /// Show and edit the keyboard shortcuts.
    Shortcuts,
    /// Choose the toolbar's command buttons.
    CustomizeToolbar,
}

impl Command {
    /// Every command, in the order the shortcut editor lists them.
    pub const ALL: [Self; 41] = [
        Self::Open,
        Self::OpenInOtherPane,
        Self::GoUp,
        Self::Back,
        Self::Forward,
        Self::Refresh,
        Self::Copy,
        Self::Move,
        Self::Rename,
        Self::BatchRename,
        Self::NewFolder,
        Self::Trash,
        Self::Delete,
        Self::Undo,
        Self::CalcSizes,
        Self::Search,
        Self::SelectAll,
        Self::DeselectAll,
        Self::ToggleSelection,
        Self::ClipboardCopy,
        Self::ClipboardCut,
        Self::ClipboardPaste,
        Self::CopyPath,
        Self::SwapPanes,
        Self::MirrorPane,
        Self::NewTab,
        Self::CloseTab,
        Self::NextTab,
        Self::SwitchPane,
        Self::FocusPath,
        Self::FocusFilter,
        Self::ClearFilter,
        Self::AddFavorite,
        Self::ToggleHidden,
        Self::ToggleDualPane,
        Self::ToggleSidebar,
        Self::TogglePreview,
        Self::ToggleThumbnails,
        Self::OpenSettings,
        Self::Shortcuts,
        Self::CustomizeToolbar,
    ];

    /// Whether the command changes the active folder's contents, which is refused
    /// inside an archive (browsed read-only).
    pub fn changes_folder(self) -> bool {
        matches!(
            self,
            Self::Move
                | Self::Rename
                | Self::NewFolder
                | Self::Trash
                | Self::Delete
                | Self::BatchRename
                | Self::ClipboardCut
                | Self::ClipboardPaste
        )
    }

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
            Self::ToggleThumbnails => "Thumbnails",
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
            Self::Shortcuts => "Shortcuts",
            Self::CustomizeToolbar => "Customize toolbar",
        }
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

/// The default shortcuts. A command may have several (e.g. Delete and F8); the first
/// listed is the one shown on buttons and in menus.
const DEFAULT_SHORTCUTS: &[(KeyboardShortcut, Command)] = &[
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
    (key(Modifiers::ALT, Key::T), Command::ToggleThumbnails),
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
    (key(NONE, Key::F1), Command::Shortcuts),
];

/// A user change to one command's keys, saved in the settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyOverride {
    /// The command whose keys changed.
    pub command: Command,
    /// Its one shortcut now, or `None` for no shortcut.
    pub shortcut: Option<KeyboardShortcut>,
}

/// Give `command` the shortcut `shortcut` (or none), taking it from any other command
/// the user had bound it to.
///
/// # Arguments
///
/// * `overrides` - The saved overrides, updated in place.
/// * `command` - The command to rebind.
/// * `shortcut` - Its new shortcut, or `None` to remove its keys.
pub fn set_shortcut(
    overrides: &mut Vec<KeyOverride>,
    command: Command,
    shortcut: Option<KeyboardShortcut>,
) {
    overrides.retain(|existing| existing.command != command);
    for existing in overrides.iter_mut() {
        if shortcut.is_some() && existing.shortcut == shortcut {
            existing.shortcut = None;
        }
    }
    overrides.push(KeyOverride { command, shortcut });
}

/// Go back to `command`'s default keys.
///
/// # Arguments
///
/// * `overrides` - The saved overrides, updated in place.
/// * `command` - The command to reset.
pub fn reset_shortcut(overrides: &mut Vec<KeyOverride>, command: Command) {
    overrides.retain(|existing| existing.command != command);
}

/// Which keys run which commands: the defaults with the user's overrides applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keymap {
    /// Bindings in definition order (defaults first, then overrides).
    bindings: Vec<(KeyboardShortcut, Command)>,
    /// Indices into `bindings`, most modifiers first, which is the order they are
    /// tried in: egui ignores *extra* Shift when matching, so Ctrl+Shift+R must be
    /// checked before Ctrl+R or it could never fire.
    match_order: Vec<usize>,
}

impl Keymap {
    /// Build the keymap from the user's overrides.
    ///
    /// # Arguments
    ///
    /// * `overrides` - Saved changes; an overridden command loses all its default
    ///   keys, and a default key the user gave to another command is dropped.
    pub fn new(overrides: &[KeyOverride]) -> Self {
        let overridden: HashSet<Command> = overrides.iter().map(|o| o.command).collect();
        let taken: HashSet<KeyboardShortcut> =
            overrides.iter().filter_map(|o| o.shortcut).collect();
        let bindings: Vec<(KeyboardShortcut, Command)> = DEFAULT_SHORTCUTS
            .iter()
            .copied()
            .filter(|(shortcut, command)| {
                !overridden.contains(command) && !taken.contains(shortcut)
            })
            .chain(
                overrides
                    .iter()
                    .filter_map(|o| Some((o.shortcut?, o.command))),
            )
            .collect();
        let mut match_order: Vec<usize> = (0..bindings.len()).collect();
        // A stable sort keeps definition order among equally specific shortcuts.
        match_order.sort_by_key(|&index| Reverse(modifier_count(bindings[index].0.modifiers)));
        Self {
            bindings,
            match_order,
        }
    }

    /// The shortcut shown for `command` (its first binding), if it has any.
    pub fn shortcut(&self, command: Command) -> Option<KeyboardShortcut> {
        self.bindings
            .iter()
            .find(|(_, bound)| *bound == command)
            .map(|&(shortcut, _)| shortcut)
    }

    /// Every shortcut bound to `command`.
    pub fn shortcuts(&self, command: Command) -> impl Iterator<Item = KeyboardShortcut> + '_ {
        self.bindings
            .iter()
            .filter(move |(_, bound)| *bound == command)
            .map(|&(shortcut, _)| shortcut)
    }

    /// The command `shortcut` runs, if any.
    pub fn command(&self, shortcut: KeyboardShortcut) -> Option<Command> {
        self.bindings
            .iter()
            .find(|(bound, _)| *bound == shortcut)
            .map(|&(_, command)| command)
    }

    /// Consume the first shortcut pressed this frame and return its command.
    ///
    /// # Arguments
    ///
    /// * `ctx` - egui context whose input is inspected (matched keys are consumed).
    pub fn consume(&self, ctx: &egui::Context) -> Option<Command> {
        ctx.input_mut(|input| {
            self.match_order
                .iter()
                .map(|&index| self.bindings[index])
                .find(|(shortcut, _)| input.consume_shortcut(shortcut))
                .map(|(_, command)| command)
        })
    }
}

/// The shortcut for `key` pressed with `modifiers`, in the form the keymap stores.
///
/// Key events report Ctrl as both `ctrl` and `command` (on Windows and Linux), while
/// shortcuts are written with `command` alone; this keeps one spelling so a pressed
/// combination equals the same default and duplicates are found.
///
/// # Arguments
///
/// * `modifiers` - The modifiers held, as a key event reports them.
/// * `key` - The key pressed.
pub fn shortcut_from_keys(modifiers: Modifiers, key: Key) -> KeyboardShortcut {
    let modifiers = Modifiers {
        alt: modifiers.alt,
        shift: modifiers.shift,
        command: modifiers.ctrl || modifiers.command || modifiers.mac_cmd,
        // `..NONE` fills the remaining fields (ctrl, mac_cmd) with "not held".
        ..NONE
    };
    KeyboardShortcut::new(modifiers, key)
}

/// How many modifier keys a shortcut needs (Ctrl and Cmd count as one).
fn modifier_count(modifiers: Modifiers) -> u8 {
    u8::from(modifiers.alt)
        + u8::from(modifiers.shift)
        + u8::from(modifiers.ctrl || modifiers.command || modifiers.mac_cmd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_command_is_listed_once() {
        let unique: HashSet<Command> = Command::ALL.iter().copied().collect();
        assert_eq!(unique.len(), Command::ALL.len());
        for (_, command) in DEFAULT_SHORTCUTS {
            assert!(unique.contains(command), "{command:?} missing from ALL");
        }
    }

    #[test]
    fn no_duplicate_default_shortcuts() {
        let unique: HashSet<KeyboardShortcut> = DEFAULT_SHORTCUTS.iter().map(|(s, _)| *s).collect();
        assert_eq!(unique.len(), DEFAULT_SHORTCUTS.len());
    }

    #[test]
    fn more_specific_shortcuts_are_tried_first() {
        let keymap = Keymap::new(&[]);
        let position = |wanted: KeyboardShortcut| {
            keymap
                .match_order
                .iter()
                .position(|&index| keymap.bindings[index].0 == wanted)
                .expect("bound")
        };
        assert!(position(key(CTRL_SHIFT, Key::R)) < position(key(CTRL, Key::R)));
        assert!(position(key(Modifiers::SHIFT, Key::Delete)) < position(key(NONE, Key::Delete)));
    }

    #[test]
    fn defaults_show_their_first_shortcut() {
        let keymap = Keymap::new(&[]);
        assert_eq!(keymap.shortcut(Command::Copy), Some(key(NONE, Key::F5)));
        assert_eq!(
            keymap.shortcut(Command::GoUp),
            Some(key(NONE, Key::Backspace))
        );
        assert_eq!(keymap.shortcuts(Command::Trash).count(), 2, "F8 and Delete");
    }

    #[test]
    fn pressed_ctrl_matches_the_written_shortcut() {
        let pressed = Modifiers {
            ctrl: true,
            command: true,
            ..NONE
        };
        assert_eq!(shortcut_from_keys(pressed, Key::R), key(CTRL, Key::R));
        assert_eq!(
            shortcut_from_keys(Modifiers::SHIFT, Key::F8),
            key(Modifiers::SHIFT, Key::F8)
        );
    }

    #[test]
    fn overrides_replace_and_take_keys() {
        let mut overrides = Vec::new();
        // Give F5 (Copy's default) to Refresh: Refresh loses Ctrl+R, Copy loses F5.
        set_shortcut(&mut overrides, Command::Refresh, Some(key(NONE, Key::F5)));
        let keymap = Keymap::new(&overrides);
        assert_eq!(keymap.command(key(NONE, Key::F5)), Some(Command::Refresh));
        assert_eq!(keymap.command(key(CTRL, Key::R)), None);
        assert_eq!(keymap.shortcut(Command::Copy), None);

        // Binding the same key to another command takes it from Refresh.
        set_shortcut(&mut overrides, Command::Search, Some(key(NONE, Key::F5)));
        let keymap = Keymap::new(&overrides);
        assert_eq!(keymap.command(key(NONE, Key::F5)), Some(Command::Search));
        assert_eq!(keymap.shortcut(Command::Refresh), None);

        // Resetting Copy brings F5 back only if nobody else holds it.
        reset_shortcut(&mut overrides, Command::Search);
        reset_shortcut(&mut overrides, Command::Refresh);
        assert_eq!(Keymap::new(&overrides), Keymap::new(&[]));
    }
}
