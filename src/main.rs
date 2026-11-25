//! Fast Explorer: a dual-pane file manager inspired by Directory Opus.

// Release builds on Windows are GUI apps: don't open a console window alongside.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use anyhow::{Context, anyhow};
use fast_explorer::app::ExplorerApp;

/// The window/taskbar icon, compiled into the binary (`include_bytes!` embeds the file).
const ICON_PNG: &[u8] = include_bytes!("../assets/icon.png");

fn main() -> anyhow::Result<()> {
    let icon = eframe::icon_data::from_png_bytes(ICON_PNG).context("decode embedded icon")?;
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Fast Explorer")
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([640.0, 400.0])
            .with_icon(icon),
        // Deliver Ctrl+C/X/V (and Shift+Delete on Windows) as key presses, so they
        // can act on files; `FileClipboard` hands them back to text boxes.
        clipboard_shortcuts: false,
        ..Default::default()
    };
    eframe::run_native(
        "Fast Explorer",
        options,
        // The closure builds the app once eframe has a window and GPU context.
        Box::new(|creation| Ok(Box::new(ExplorerApp::new(creation)))),
    )
    // eframe's error type is not `Send + Sync`, so convert it to text for anyhow.
    .map_err(|error| anyhow!("failed to start the UI: {error}"))
}
