//! Modal dialogs: copy/move, delete confirmation, rename, new folder and help.

use std::ffi::OsString;
use std::path::PathBuf;

use egui::{Key, TextEdit, Ui};

use crate::command::SHORTCUTS;
use crate::format::path_label;
use crate::ops::{ConflictPolicy, TransferKind};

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
    /// Rename one item.
    Rename {
        /// Folder containing the item.
        dir: PathBuf,
        /// Current OS file name.
        original: OsString,
        /// Edited new name.
        name: String,
    },
    /// Create a folder.
    NewFolder {
        /// Parent folder.
        dir: PathBuf,
        /// Edited folder name.
        name: String,
    },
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
            Self::Rename { .. } => "Rename".to_owned(),
            Self::NewFolder { .. } => "New folder".to_owned(),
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
            ui.horizontal(|ui| {
                let ok = ui.button("OK").clicked() || ui.input(|i| i.key_pressed(Key::Enter));
                if ok {
                    outcome = DialogOutcome::Confirmed;
                }
                if !matches!(self, Self::Help) && ui.button("Cancel").clicked() {
                    outcome = DialogOutcome::Cancelled;
                }
            });
        });
        if outcome == DialogOutcome::Pending && modal.should_close() {
            outcome = DialogOutcome::Cancelled;
        }
        outcome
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
            Self::Rename { original, name, .. } => {
                ui.label(format!("Rename '{}' to:", original.to_string_lossy()));
                focused_text_edit(ui, name);
            }
            Self::NewFolder { name, .. } => {
                ui.label("Folder name:");
                focused_text_edit(ui, name);
            }
            Self::Help => help_grid(ui),
        }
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
