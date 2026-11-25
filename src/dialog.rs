//! Modal dialogs: copy/move, conflicts, delete confirmation, new folder, settings,
//! keyboard shortcuts and the toolbar.

use std::borrow::Cow;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use egui::{Event, Key, KeyboardShortcut, TextEdit, Ui};

use crate::batch_rename::{Rule, check, new_names};
use crate::command::{
    Command, KeyOverride, Keymap, reset_shortcut, set_shortcut, shortcut_from_keys,
};
use crate::format::{format_size, format_time, path_label};
use crate::ops::{ConflictPolicy, ConflictQuestion, Resolution, TransferKind};
use crate::settings::{DEFAULT_TOOLBAR, Preferences, TEXT_SCALE_RANGE};
use crate::theme::Theme;

/// Maximum number of item names listed in confirmation dialogs.
const MAX_LISTED: usize = 8;
/// Rows shown in the batch-rename preview (all items are still checked and renamed).
const MAX_PREVIEW: usize = 200;

/// The shortcut editor's state: the overrides being edited, and the command waiting
/// for its new keys, if any.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ShortcutEditor {
    /// The edited overrides; saved only when the dialog is confirmed.
    overrides: Vec<KeyOverride>,
    /// The command whose new keys are being recorded.
    capturing: Option<Command>,
    /// What the last change did to another command, if anything.
    note: Option<String>,
}

impl ShortcutEditor {
    /// Start editing `overrides` (a copy of the saved ones).
    pub fn new(overrides: Vec<KeyOverride>) -> Self {
        Self {
            overrides,
            ..Self::default()
        }
    }

    /// The edited overrides, to save.
    pub fn into_overrides(self) -> Vec<KeyOverride> {
        self.overrides
    }

    /// Bind `shortcut` to the command being recorded; Escape alone cancels.
    ///
    /// # Arguments
    ///
    /// * `shortcut` - The keys just pressed.
    /// * `describe` - Turns a shortcut into display text (e.g. "Ctrl+R").
    fn record(
        &mut self,
        shortcut: KeyboardShortcut,
        describe: impl Fn(&KeyboardShortcut) -> String,
    ) {
        let Some(command) = self.capturing.take() else {
            return;
        };
        if shortcut == KeyboardShortcut::new(egui::Modifiers::NONE, Key::Escape) {
            return;
        }
        let previous = Keymap::new(&self.overrides).command(shortcut);
        self.note = previous
            .filter(|&owner| owner != command)
            .map(|owner| format!("{} was taken from {}", describe(&shortcut), owner.label()));
        set_shortcut(&mut self.overrides, command, Some(shortcut));
    }
}

/// The batch-rename dialog's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchRename {
    /// Folder containing the items.
    pub dir: PathBuf,
    /// Current names, in lister order.
    pub originals: Vec<OsString>,
    /// Use the template instead of find and replace.
    pub use_template: bool,
    /// Text to find.
    pub find: String,
    /// Replacement text.
    pub replace: String,
    /// Whether find is case-sensitive.
    pub match_case: bool,
    /// Template such as `[S]_[N].[E]`.
    pub pattern: String,
    /// First number for `[N]`.
    pub start: u64,
    /// Minimum digits for `[N]`.
    pub digits: usize,
}

impl BatchRename {
    /// A dialog for renaming `originals` in `dir`.
    ///
    /// # Arguments
    ///
    /// * `dir` - Folder containing the items.
    /// * `originals` - Current names, in the order they will be numbered.
    pub fn new(dir: PathBuf, originals: Vec<OsString>) -> Self {
        Self {
            dir,
            originals,
            use_template: false,
            find: String::new(),
            replace: String::new(),
            match_case: false,
            pattern: "[S]_[N].[E]".to_owned(),
            start: 1,
            digits: 2,
        }
    }

    /// The rule the current settings describe.
    pub fn rule(&self) -> Rule {
        if self.use_template {
            Rule::Template {
                pattern: self.pattern.clone(),
                start: self.start,
                digits: self.digits,
            }
        } else {
            Rule::Replace {
                find: self.find.clone(),
                replace: self.replace.clone(),
                match_case: self.match_case,
            }
        }
    }

    /// The proposed new names, one per original.
    pub fn proposed(&self) -> Vec<String> {
        let names: Vec<Cow<'_, str>> = self
            .originals
            .iter()
            .map(|name| name.to_string_lossy())
            .collect();
        let names: Vec<&str> = names.iter().map(AsRef::as_ref).collect();
        new_names(&names, &self.rule())
    }
}

/// A dialog awaiting the user's answer.
#[derive(Debug, Clone, PartialEq)]
pub enum Dialog {
    /// Confirm a copy or move; the destination is editable.
    Transfer {
        /// Copy or move.
        kind: TransferKind,
        /// Items to transfer.
        sources: Vec<PathBuf>,
        /// Destination folder as editable text.
        destination: String,
        /// Collision handling.
        policy: ConflictPolicy,
    },
    /// Confirm deletion.
    Delete {
        /// Items to delete.
        sources: Vec<PathBuf>,
        /// Skip the trash.
        permanent: bool,
    },
    /// Create a folder.
    NewFolder {
        /// Parent folder.
        dir: PathBuf,
        /// Edited folder name.
        name: String,
    },
    /// Resolve a copy/move conflict reported by a running operation.
    Conflict {
        /// Which operation is waiting for the answer.
        op_id: u64,
        /// The incoming item and the existing one it collides with.
        question: ConflictQuestion,
        /// Both items are folders, so "overwrite" means merging them.
        merge: bool,
        /// Size and date of the existing item, read once when the dialog opened.
        existing: String,
        /// Size and date of the incoming item.
        incoming: String,
        /// Use the same answer for every later conflict of this operation.
        apply_to_all: bool,
        /// The answer picked, set when the dialog is confirmed.
        choice: Option<Resolution>,
    },
    /// The settings window.
    Settings(Preferences),
    /// Rename many items at once.
    BatchRename(Box<BatchRename>),
    /// Name the current layout to save it.
    SaveLayout(String),
    /// View and change the keyboard shortcuts.
    Shortcuts(Box<ShortcutEditor>),
    /// Choose and order the toolbar's command buttons.
    Toolbar(Vec<Command>),
}

/// The result of showing a dialog for one frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogOutcome {
    /// Still open.
    Pending,
    /// Dismissed without acting.
    Cancelled,
    /// The user pressed OK / Enter.
    Confirmed,
}

impl Dialog {
    /// A conflict dialog for `question`, asked by operation `op_id`.
    ///
    /// # Arguments
    ///
    /// * `op_id` - Id of the waiting [`crate::ops::OpHandle`].
    /// * `question` - The conflict to resolve.
    pub fn conflict(op_id: u64, question: ConflictQuestion) -> Self {
        let merge = question.source.is_dir() && question.target.is_dir();
        Self::Conflict {
            op_id,
            merge,
            existing: describe(&question.target),
            incoming: describe(&question.source),
            question,
            apply_to_all: false,
            choice: None,
        }
    }

    /// Window title.
    fn title(&self) -> String {
        match self {
            Self::Transfer { kind, .. } => kind.verb().to_owned(),
            Self::Delete {
                permanent: true, ..
            } => "Delete permanently".to_owned(),
            Self::Delete {
                permanent: false, ..
            } => "Delete".to_owned(),
            Self::NewFolder { .. } => "New folder".to_owned(),
            Self::Conflict { merge: true, .. } => "Folder already exists".to_owned(),
            Self::Conflict { merge: false, .. } => "File already exists".to_owned(),
            Self::Settings(_) => "Settings".to_owned(),
            Self::BatchRename(rename) => format!("Rename {} item(s)", rename.originals.len()),
            Self::SaveLayout(_) => "Save layout".to_owned(),
            Self::Shortcuts(_) => "Keyboard shortcuts".to_owned(),
            Self::Toolbar(_) => "Customize toolbar".to_owned(),
        }
    }

    /// Show the dialog as a modal for one frame.
    ///
    /// # Arguments
    ///
    /// * `ctx` - egui context.
    ///
    /// # Returns
    ///
    /// Whether the dialog is still open, cancelled, or confirmed.
    pub fn show(&mut self, ctx: &egui::Context) -> DialogOutcome {
        let mut outcome = DialogOutcome::Pending;
        let modal = egui::Modal::new(egui::Id::unique("dialog")).show(ctx, |ui| {
            ui.set_min_width(360.0);
            ui.heading(self.title());
            ui.add_space(6.0);
            self.body(ui);
            ui.add_space(8.0);
            ui.horizontal(|ui| outcome = self.buttons(ui));
        });
        // A stray click beside a conflict prompt must not cancel a whole copy, so it
        // closes only through its own buttons.
        let dismissable = !matches!(self, Self::Conflict { .. });
        if outcome == DialogOutcome::Pending && dismissable && modal.should_close() {
            outcome = DialogOutcome::Cancelled;
        }
        outcome
    }

    /// The button row; returns the outcome when one is clicked.
    fn buttons(&mut self, ui: &mut Ui) -> DialogOutcome {
        if let Self::Conflict { merge, choice, .. } = self {
            let overwrite = if *merge { "Merge folders" } else { "Overwrite" };
            for (label, resolution) in [
                (overwrite, Resolution::Overwrite),
                ("Skip", Resolution::Skip),
                ("Keep both", Resolution::KeepBoth),
            ] {
                if ui.button(label).clicked() {
                    *choice = Some(resolution);
                    return DialogOutcome::Confirmed;
                }
            }
            return if ui.button("Cancel operation").clicked() {
                DialogOutcome::Cancelled
            } else {
                DialogOutcome::Pending
            };
        }
        if ui.button("OK").clicked() || ui.input(|i| i.key_pressed(Key::Enter)) {
            return DialogOutcome::Confirmed;
        }
        if ui.button("Cancel").clicked() {
            return DialogOutcome::Cancelled;
        }
        DialogOutcome::Pending
    }

    /// The dialog-specific content.
    fn body(&mut self, ui: &mut Ui) {
        match self {
            Self::Transfer {
                kind,
                sources,
                destination,
                policy,
            } => {
                ui.label(format!("{} {} item(s) to:", kind.verb(), sources.len()));
                list_names(ui, sources);
                focused_text_edit(ui, destination);
                egui::ComboBox::from_label("If the target exists")
                    .selected_text(policy.label())
                    .show_ui(ui, |ui| {
                        for option in ConflictPolicy::ALL {
                            ui.selectable_value(policy, option, option.label());
                        }
                    });
            }
            Self::Delete { sources, permanent } => {
                let text = if *permanent {
                    format!(
                        "Permanently delete {} item(s)? This cannot be undone.",
                        sources.len()
                    )
                } else {
                    format!("Move {} item(s) to the recycle bin / trash?", sources.len())
                };
                ui.label(text);
                list_names(ui, sources);
            }
            Self::NewFolder { name, .. } => {
                ui.label("Folder name:");
                focused_text_edit(ui, name);
            }
            Self::Conflict {
                question,
                existing,
                incoming,
                apply_to_all,
                ..
            } => {
                let folder = question.target.parent().map(path_label).unwrap_or_default();
                ui.label(format!(
                    "'{}' already exists in '{folder}'.",
                    path_label(&question.target)
                ));
                egui::Grid::new("conflict_details").show(ui, |ui| {
                    ui.strong("Existing");
                    ui.label(existing.as_str());
                    ui.end_row();
                    ui.strong("Incoming");
                    ui.label(incoming.as_str());
                    ui.end_row();
                });
                ui.checkbox(apply_to_all, "Apply to all remaining conflicts");
            }
            Self::Settings(preferences) => settings_grid(ui, preferences),
            Self::BatchRename(rename) => batch_rename_form(ui, rename),
            Self::SaveLayout(name) => {
                ui.label("Layout name (an existing name is replaced):");
                focused_text_edit(ui, name);
            }
            Self::Shortcuts(editor) => shortcut_editor(ui, editor),
            Self::Toolbar(commands) => toolbar_editor(ui, commands),
        }
    }
}

/// A text box announced (and found by tests) under the visible label `label`.
fn labelled_text_edit(ui: &mut Ui, label: &str, text: &mut String) -> egui::Response {
    let label = ui.label(label);
    ui.add(TextEdit::singleline(text).desired_width(220.0))
        .labelled_by(label.id)
}

/// The batch-rename form and its live preview.
fn batch_rename_form(ui: &mut Ui, rename: &mut BatchRename) {
    ui.horizontal(|ui| {
        ui.radio_value(&mut rename.use_template, false, "Find and replace");
        ui.radio_value(&mut rename.use_template, true, "Template");
    });
    egui::Grid::new("batch_rename")
        .num_columns(2)
        .show(ui, |ui| {
            if rename.use_template {
                labelled_text_edit(ui, "Template", &mut rename.pattern);
                ui.end_row();
                ui.label("Start at");
                ui.add(egui::DragValue::new(&mut rename.start));
                ui.end_row();
                ui.label("Digits");
                ui.add(egui::DragValue::new(&mut rename.digits).range(1..=9));
                ui.end_row();
                ui.weak("Tokens");
                ui.weak("[N] number, [S] name, [E] extension, [F] full name");
            } else {
                let find = labelled_text_edit(ui, "Find", &mut rename.find);
                if ui.memory(|memory| memory.focused().is_none()) {
                    find.request_focus();
                }
                ui.end_row();
                labelled_text_edit(ui, "Replace with", &mut rename.replace);
                ui.end_row();
                ui.label("");
                ui.checkbox(&mut rename.match_case, "Match case");
            }
            ui.end_row();
        });
    ui.separator();
    let proposed = rename.proposed();
    let problems = check(&rename.dir, &rename.originals, &proposed);
    let count = problems.iter().flatten().count();
    if count > 0 {
        ui.colored_label(
            ui.visuals().error_fg_color,
            format!("{count} name(s) need fixing before renaming"),
        );
    }
    egui::ScrollArea::vertical()
        .max_height(260.0)
        .show(ui, |ui| {
            egui::Grid::new("batch_rename_preview")
                .striped(true)
                .show(ui, |ui| {
                    for ((original, new), problem) in rename
                        .originals
                        .iter()
                        .zip(&proposed)
                        .zip(&problems)
                        .take(MAX_PREVIEW)
                    {
                        ui.label(original.to_string_lossy());
                        ui.weak("->");
                        match problem {
                            Some(problem) => ui.colored_label(
                                ui.visuals().error_fg_color,
                                format!("{new}  ({})", problem.label()),
                            ),
                            None => ui.label(new.as_str()),
                        };
                        ui.end_row();
                    }
                });
            if rename.originals.len() > MAX_PREVIEW {
                ui.weak(format!(
                    "... and {} more",
                    rename.originals.len() - MAX_PREVIEW
                ));
            }
        });
}

/// The settings window's form.
fn settings_grid(ui: &mut Ui, preferences: &mut Preferences) {
    egui::Grid::new("settings")
        .num_columns(2)
        .spacing([16.0, 8.0])
        .show(ui, |ui| {
            ui.label("Theme");
            egui::ComboBox::from_id_salt("settings_theme")
                .selected_text(preferences.theme.label())
                .show_ui(ui, |ui| {
                    for theme in Theme::ALL {
                        ui.selectable_value(&mut preferences.theme, theme, theme.label());
                    }
                });
            ui.end_row();

            ui.label("If a copy target exists");
            egui::ComboBox::from_id_salt("settings_policy")
                .selected_text(preferences.conflict_policy.label())
                .show_ui(ui, |ui| {
                    for policy in ConflictPolicy::ALL {
                        ui.selectable_value(
                            &mut preferences.conflict_policy,
                            policy,
                            policy.label(),
                        );
                    }
                });
            ui.end_row();

            ui.label("Recycle bin / trash");
            ui.checkbox(
                &mut preferences.confirm_trash,
                "Ask before moving items there",
            );
            ui.end_row();

            ui.label("Start folder");
            ui.add(
                TextEdit::singleline(&mut preferences.start_folder)
                    .hint_text("Empty: reopen the last session's tabs")
                    .desired_width(280.0),
            );
            ui.end_row();

            ui.label("Text size");
            ui.add(
                egui::Slider::new(&mut preferences.text_scale, TEXT_SCALE_RANGE)
                    .custom_formatter(|value, _| format!("{:.0}%", value * 100.0)),
            );
            ui.end_row();
        });
}

/// "Folder" or "12.0 KB, modified 2026-11-23 21:36" for a conflict dialog.
fn describe(path: &Path) -> String {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => "Folder".to_owned(),
        Ok(metadata) => {
            let modified = metadata.modified().map(format_time).unwrap_or_default();
            format!("{}, modified {modified}", format_size(metadata.len()))
        }
        Err(_) => "(no longer exists)".to_owned(),
    }
}

/// A full-width text box that grabs focus when nothing else has it.
fn focused_text_edit(ui: &mut Ui, text: &mut String) {
    let response = ui.add(TextEdit::singleline(text).desired_width(f32::INFINITY));
    if ui.memory(|memory| memory.focused().is_none()) {
        response.request_focus();
    }
}

/// List the first few item names, then "... and N more".
fn list_names(ui: &mut Ui, paths: &[PathBuf]) {
    for path in paths.iter().take(MAX_LISTED) {
        ui.monospace(path_label(path));
    }
    if paths.len() > MAX_LISTED {
        ui.weak(format!("... and {} more", paths.len() - MAX_LISTED));
    }
}

/// The keys pressed this frame, taken from the input so they do nothing else (Enter
/// does not confirm the dialog, Escape does not close it).
fn take_pressed_shortcut(ui: &Ui) -> Option<KeyboardShortcut> {
    ui.input_mut(|input| {
        let index = input.events.iter().position(|event| {
            matches!(
                event,
                Event::Key {
                    pressed: true,
                    repeat: false,
                    ..
                }
            )
        })?;
        match input.events.remove(index) {
            Event::Key { key, modifiers, .. } => Some(shortcut_from_keys(modifiers, key)),
            _ => None,
        }
    })
}

/// Every command with its keys. Clicking the keys records new ones; "Reset" goes back
/// to the default and "No shortcut" (while recording) removes them.
fn shortcut_editor(ui: &mut Ui, editor: &mut ShortcutEditor) {
    if editor.capturing.is_some()
        && let Some(shortcut) = take_pressed_shortcut(ui)
    {
        let ctx = ui.ctx().clone();
        editor.record(shortcut, |shortcut| ctx.format_shortcut(shortcut));
    }
    let keymap = Keymap::new(&editor.overrides);
    match editor.capturing {
        Some(command) => ui.strong(format!(
            "Press the new keys for {} (Escape cancels)",
            command.label()
        )),
        None => ui.label("Click a command's keys to change them."),
    };
    if let Some(note) = &editor.note {
        ui.colored_label(ui.visuals().warn_fg_color, note.as_str());
    }
    let mut action = None;
    egui::ScrollArea::vertical()
        .max_height(420.0)
        .show(ui, |ui| {
            egui::Grid::new("shortcuts").striped(true).show(ui, |ui| {
                for command in Command::ALL {
                    ui.label(command.label());
                    let recording = editor.capturing == Some(command);
                    let keys = if recording {
                        "Press keys...".to_owned()
                    } else {
                        let keys: Vec<String> = keymap
                            .shortcuts(command)
                            .map(|shortcut| ui.ctx().format_shortcut(&shortcut))
                            .collect();
                        if keys.is_empty() {
                            "None".to_owned()
                        } else {
                            keys.join(", ")
                        }
                    };
                    if ui.selectable_label(recording, keys).clicked() {
                        action = Some((command, ShortcutAction::Record));
                    }
                    ui.horizontal(|ui| {
                        if recording && ui.button("No shortcut").clicked() {
                            action = Some((command, ShortcutAction::Remove));
                        }
                        let overridden = editor
                            .overrides
                            .iter()
                            .any(|existing| existing.command == command);
                        if overridden && ui.button("Reset").clicked() {
                            action = Some((command, ShortcutAction::Reset));
                        }
                    });
                    ui.end_row();
                }
                for (keys, description) in [
                    ("Ctrl+Scroll / Ctrl +/-", "Zoom"),
                    ("Arrows, PgUp/PgDn, Home/End", "Move cursor"),
                    ("Shift+movement / Shift+click", "Extend selection"),
                    ("Ctrl+click", "Toggle selection"),
                    ("Type letters", "Jump to name"),
                ] {
                    ui.label(description);
                    ui.monospace(keys);
                    ui.end_row();
                }
            });
        });
    let Some((command, action)) = action else {
        return;
    };
    editor.note = None;
    match action {
        ShortcutAction::Record => editor.capturing = Some(command),
        ShortcutAction::Remove => {
            editor.capturing = None;
            set_shortcut(&mut editor.overrides, command, None);
        }
        ShortcutAction::Reset => {
            editor.capturing = None;
            reset_shortcut(&mut editor.overrides, command);
        }
    }
}

/// What a click in the shortcut editor asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShortcutAction {
    /// Record new keys.
    Record,
    /// Remove the command's keys.
    Remove,
    /// Go back to the default keys.
    Reset,
}

/// Columns in the toolbar editor's grid of commands.
const TOOLBAR_GRID_COLUMNS: usize = 4;

/// The toolbar's buttons in order (each movable left or right), and every command as
/// a checkbox: ticking adds it at the end, unticking removes it.
fn toolbar_editor(ui: &mut Ui, commands: &mut Vec<Command>) {
    ui.label("Toolbar buttons, left to right:");
    let mut moved = None;
    egui::Grid::new("toolbar_order")
        .striped(true)
        .show(ui, |ui| {
            let last = commands.len().saturating_sub(1);
            for (index, command) in commands.iter().enumerate() {
                ui.label(command.label());
                if ui
                    .add_enabled(index > 0, egui::Button::new("Left"))
                    .clicked()
                {
                    moved = Some((index, index - 1));
                }
                if ui
                    .add_enabled(index < last, egui::Button::new("Right"))
                    .clicked()
                {
                    moved = Some((index, index + 1));
                }
                ui.end_row();
            }
        });
    if let Some((from, to)) = moved {
        commands.swap(from, to);
    }
    ui.separator();
    ui.label("Show on the toolbar:");
    let mut toggled = None;
    egui::Grid::new("toolbar_commands").show(ui, |ui| {
        for (index, command) in Command::ALL.into_iter().enumerate() {
            let mut shown = commands.contains(&command);
            if ui.checkbox(&mut shown, command.label()).changed() {
                toggled = Some((command, shown));
            }
            if index % TOOLBAR_GRID_COLUMNS == TOOLBAR_GRID_COLUMNS - 1 {
                ui.end_row();
            }
        }
    });
    match toggled {
        Some((command, true)) => commands.push(command),
        Some((command, false)) => commands.retain(|&shown| shown != command),
        None => {}
    }
    if ui.button("Reset to default").clicked() {
        *commands = DEFAULT_TOOLBAR.to_vec();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_reflect_dialog_kind() {
        let delete = Dialog::Delete {
            sources: Vec::new(),
            permanent: true,
        };
        assert_eq!(delete.title(), "Delete permanently");
        let transfer = Dialog::Transfer {
            kind: TransferKind::Move,
            sources: Vec::new(),
            destination: String::new(),
            policy: ConflictPolicy::Skip,
        };
        assert_eq!(transfer.title(), "Move");
    }

    #[test]
    fn conflict_dialog_describes_both_items() {
        let temp = tempfile::tempdir().expect("create temp dir");
        let (source, target) = (temp.path().join("new.txt"), temp.path().join("old.txt"));
        fs::write(&source, b"12345").expect("write source");
        fs::create_dir(&target).expect("create target");
        let dialog = Dialog::conflict(7, ConflictQuestion { source, target });
        let Dialog::Conflict {
            op_id,
            merge,
            existing,
            incoming,
            ..
        } = &dialog
        else {
            panic!("expected a conflict dialog");
        };
        assert_eq!(*op_id, 7);
        assert!(!merge, "a file onto a folder is not a merge");
        assert_eq!(existing, "Folder");
        assert!(incoming.starts_with("5 B, modified "), "{incoming}");
        assert_eq!(dialog.title(), "File already exists");
    }

    #[test]
    fn recording_keys_rebinds_and_reports_what_was_taken() {
        let f5 = KeyboardShortcut::new(egui::Modifiers::NONE, Key::F5);
        let describe = |shortcut: &KeyboardShortcut| format!("{:?}", shortcut.logical_key);
        let mut editor = ShortcutEditor::new(Vec::new());
        editor.capturing = Some(Command::Refresh);
        editor.record(f5, describe);
        assert_eq!(
            Keymap::new(&editor.overrides).command(f5),
            Some(Command::Refresh)
        );
        assert_eq!(editor.note.as_deref(), Some("F5 was taken from Copy"));
        assert_eq!(editor.capturing, None);

        // Escape cancels recording without changing anything.
        editor.capturing = Some(Command::Search);
        let before = editor.overrides.clone();
        editor.record(
            KeyboardShortcut::new(egui::Modifiers::NONE, Key::Escape),
            describe,
        );
        assert_eq!(editor.into_overrides(), before);
    }

    #[test]
    fn dialog_stays_open_without_input() {
        let ctx = egui::Context::default();
        let mut dialog = Dialog::Shortcuts(Box::default());
        let mut outcome = DialogOutcome::Cancelled;
        // `run_ui` drives one headless egui frame, letting us exercise UI code in tests.
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            outcome = dialog.show(ui.ctx());
        });
        // Headless runs have no renderer to upload textures to, so discard them.
        output.textures_delta.clear();
        assert_eq!(outcome, DialogOutcome::Pending);
    }
}
