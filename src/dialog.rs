//! Modal dialogs: copy/move, conflicts, delete confirmation, new folder and help.

use std::fs;
use std::path::{Path, PathBuf};

use egui::{Key, TextEdit, Ui};

use crate::command::SHORTCUTS;
use crate::format::{format_size, format_time, path_label};
use crate::ops::{ConflictPolicy, ConflictQuestion, Resolution, TransferKind};
use crate::settings::{Preferences, TEXT_SCALE_RANGE};
use crate::theme::Theme;

/// Maximum number of item names listed in confirmation dialogs.
const MAX_LISTED: usize = 8;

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
    /// Keyboard shortcut reference.
    Help,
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
            Self::Help => "Keyboard shortcuts".to_owned(),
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
        if !matches!(self, Self::Help) && ui.button("Cancel").clicked() {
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
            Self::Help => help_grid(ui),
        }
    }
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

/// Two-column table of every shortcut, generated from the shortcut table itself.
fn help_grid(ui: &mut Ui) {
    egui::ScrollArea::vertical()
        .max_height(420.0)
        .show(ui, |ui| {
            egui::Grid::new("shortcuts").striped(true).show(ui, |ui| {
                for (shortcut, command) in SHORTCUTS {
                    ui.monospace(ui.ctx().format_shortcut(shortcut));
                    ui.label(command.label());
                    ui.end_row();
                }
                for (keys, description) in [
                    ("Ctrl+Scroll / Ctrl +/-", "Zoom"),
                    ("Arrows, PgUp/PgDn, Home/End", "Move cursor"),
                    ("Shift+movement / Shift+click", "Extend selection"),
                    ("Ctrl+click", "Toggle selection"),
                    ("Type letters", "Jump to name"),
                ] {
                    ui.monospace(keys);
                    ui.label(description);
                    ui.end_row();
                }
            });
        });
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
    fn dialog_stays_open_without_input() {
        let ctx = egui::Context::default();
        let mut dialog = Dialog::Help;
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
