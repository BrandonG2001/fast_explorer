//! The system clipboard: copying, cutting and pasting files, and text for text boxes.
//!
//! Files travel in the format other file managers use (CF_HDROP on Windows, a URI list
//! on Linux), so files copied here paste in Explorer and vice versa.

use std::path::PathBuf;

use arboard::Clipboard;
use egui::{Event, Key, Modifiers};

use crate::ops::TransferKind;

/// The system clipboard plus the app's memory of what it cut.
pub struct FileClipboard {
    /// `None` when no clipboard is available (e.g. a headless Linux session).
    clipboard: Option<Clipboard>,
    /// The files this app last cut, so pasting exactly those moves them.
    cut: Option<Vec<PathBuf>>,
}

impl FileClipboard {
    /// Connect to the system clipboard.
    pub fn new() -> Self {
        Self {
            clipboard: Clipboard::new().ok(),
            cut: None,
        }
    }

    /// Put `paths` on the clipboard as files.
    ///
    /// # Arguments
    ///
    /// * `paths` - Files and folders to copy or cut.
    /// * `cut` - Remember them as cut, so the next paste in this app moves them.
    ///
    /// # Errors
    ///
    /// Returns a message if the clipboard is unavailable or refused the data.
    pub fn set_files(&mut self, paths: &[PathBuf], cut: bool) -> Result<(), String> {
        let clipboard = self.clipboard.as_mut().ok_or("no clipboard is available")?;
        clipboard
            .set()
            .file_list(paths)
            .map_err(|error| error.to_string())?;
        self.cut = cut.then(|| sorted(paths.to_vec()));
        Ok(())
    }

    /// Read files from the clipboard and decide whether pasting copies or moves them.
    ///
    /// # Returns
    ///
    /// The files and the operation to use, or `None` if the clipboard holds no files.
    /// A cut is pasted only once: afterwards the same files would be copied.
    pub fn take_files(&mut self) -> Option<(Vec<PathBuf>, TransferKind)> {
        let files = self.clipboard.as_mut()?.get().file_list().ok()?;
        if files.is_empty() {
            return None;
        }
        let kind = paste_kind(self.cut.as_deref(), &files);
        if kind == TransferKind::Move {
            self.cut = None;
        }
        Some((files, kind))
    }

    /// Give the focused text box the usual Ctrl+X / Ctrl+C / Ctrl+V behaviour.
    ///
    /// The app receives these keys itself (to work on files), so while a text box has
    /// focus they are turned back into egui's text clipboard events here.
    ///
    /// # Arguments
    ///
    /// * `ctx` - egui context whose input is rewritten (call before drawing widgets).
    pub fn forward_text_shortcuts(&mut self, ctx: &egui::Context) {
        let (cut, copy, paste) = ctx.input_mut(|input| {
            (
                input.consume_key(Modifiers::COMMAND, Key::X),
                input.consume_key(Modifiers::COMMAND, Key::C),
                input.consume_key(Modifiers::COMMAND, Key::V),
            )
        });
        let pasted = if paste {
            self.clipboard
                .as_mut()
                .and_then(|clipboard| clipboard.get_text().ok())
                .filter(|text| !text.is_empty())
        } else {
            None
        };
        ctx.input_mut(|input| {
            if cut {
                input.events.push(Event::Cut);
            }
            if copy {
                input.events.push(Event::Copy);
            }
            if let Some(text) = pasted {
                input.events.push(Event::Paste(text.replace("\r\n", "\n")));
            }
        });
    }
}

impl Default for FileClipboard {
    fn default() -> Self {
        Self::new()
    }
}

/// Paths in a stable order, so a cut can be recognised however the clipboard orders it.
fn sorted(mut paths: Vec<PathBuf>) -> Vec<PathBuf> {
    paths.sort_unstable();
    paths
}

/// Move the files if they are exactly what this app cut; copy anything else
/// (including files cut in other programs, whose "cut" flag is not readable here).
fn paste_kind(cut: Option<&[PathBuf]>, files: &[PathBuf]) -> TransferKind {
    match cut {
        Some(cut) if cut == sorted(files.to_vec()) => TransferKind::Move,
        _ => TransferKind::Copy,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn pasting_what_was_cut_moves_it() {
        let cut = sorted(paths(&["/a/x", "/a/y"]));
        // The clipboard may list the files in another order.
        assert_eq!(
            paste_kind(Some(&cut), &paths(&["/a/y", "/a/x"])),
            TransferKind::Move
        );
    }

    #[test]
    fn anything_else_is_copied() {
        let cut = sorted(paths(&["/a/x"]));
        assert_eq!(
            paste_kind(Some(&cut), &paths(&["/a/x", "/a/z"])),
            TransferKind::Copy
        );
        assert_eq!(paste_kind(None, &paths(&["/a/x"])), TransferKind::Copy);
    }

    #[test]
    fn text_shortcuts_become_clipboard_events() {
        let ctx = egui::Context::default();
        let mut clipboard = FileClipboard {
            clipboard: None,
            cut: None,
        };
        let press = |key| Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::COMMAND,
        };
        let input = egui::RawInput {
            events: vec![press(Key::C), press(Key::X)],
            ..egui::RawInput::default()
        };
        let mut events = Vec::new();
        let mut output = ctx.run_ui(input, |ui| {
            clipboard.forward_text_shortcuts(ui.ctx());
            events = ui.input(|input| input.events.clone());
        });
        output.textures_delta.clear();
        assert!(
            events.contains(&Event::Copy) && events.contains(&Event::Cut),
            "{events:?}"
        );
    }
}
