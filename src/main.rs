//! Fast Explorer: a dual-pane file manager inspired by Directory Opus.

// Release builds on Windows are GUI apps: don't open a console window alongside.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use anyhow::{Context, anyhow};
use fast_explorer::app::ExplorerApp;

/// The window/taskbar icon, compiled into the binary (`include_bytes!` embeds the file).
const ICON_PNG: &[u8] = include_bytes!("../assets/icon.png");

/// The window title, and the name settings are saved under.
const APP_NAME: &str = "Fast Explorer";

fn main() -> anyhow::Result<()> {
    let icon = eframe::icon_data::from_png_bytes(ICON_PNG).context("decode embedded icon")?;
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(APP_NAME)
            // Linux desktops match a window to its menu entry (and icon) by this id,
            // which must equal the installed `fast-explorer.desktop` file's name.
            .with_app_id("fast-explorer")
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([640.0, 400.0])
            .with_icon(icon),
        // Deliver Ctrl+C/X/V (and Shift+Delete on Windows) as key presses, so they
        // can act on files; `FileClipboard` hands them back to text boxes.
        clipboard_shortcuts: false,
        // Setting an app id would otherwise move the settings to a folder named after
        // it, so keep them where they have always been (named after the app).
        persistence_path: eframe::storage_dir(APP_NAME).map(|folder| folder.join("app.ron")),
        ..Default::default()
    };
    eframe::run_native(
        APP_NAME,
        options,
        // The closure builds the app once eframe has a window and GPU context.
        Box::new(|creation| Ok(Box::new(ExplorerApp::new(creation)))),
    )
    // eframe's error type is not `Send + Sync`, so convert it to text for anyhow.
    .map_err(|error| anyhow!("failed to start the UI: {error}"))
}
