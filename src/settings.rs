//! User settings persisted between sessions by eframe's storage.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::ops::ConflictPolicy;
use crate::pane::home_dir;
use crate::sort::SortColumn;
use crate::theme::Theme;

/// Smallest allowed UI zoom factor.
pub const MIN_ZOOM: f32 = 0.5;
/// Largest allowed UI zoom factor.
pub const MAX_ZOOM: f32 = 3.0;
/// Range of the text size setting, as a multiple of egui's default sizes.
pub const TEXT_SCALE_RANGE: std::ops::RangeInclusive<f32> = 0.75..=2.0;

/// Everything remembered between runs.
///
/// `#[serde(default)]` fills any field missing from an older save file with its
/// default, so adding settings never breaks existing users.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Colour theme.
    pub theme: Theme,
    /// UI zoom factor (Ctrl+scroll, Ctrl +/-).
    pub zoom: f32,
    /// Show two listers side by side.
    pub dual_pane: bool,
    /// Show the folder tree / favorites sidebar.
    pub show_sidebar: bool,
    /// Show hidden files and folders.
    pub show_hidden: bool,
    /// Show the preview pane.
    pub show_preview: bool,
    /// Visible lister columns, in order (Name is always included).
    pub columns: Vec<SortColumn>,
    /// Conflict policy pre-selected in copy/move dialogs.
    pub conflict_policy: ConflictPolicy,
    /// Favorite folders shown in the sidebar.
    pub favorites: Vec<PathBuf>,
    /// Open tab paths for the left and right listers.
    pub tabs: [Vec<PathBuf>; 2],
    /// Active tab index for each lister.
    pub active_tabs: [usize; 2],
    /// Which lister had focus.
    pub active_pane: usize,
    /// Ask before moving items to the recycle bin / trash (permanent delete always asks).
    pub confirm_trash: bool,
    /// Open both listers here at start-up; `None` reopens the last session's tabs.
    pub start_folder: Option<PathBuf>,
    /// Text size as a multiple of the default (independent of zoom).
    pub text_scale: f32,
}

/// The user-editable preferences, as shown in the settings window.
#[derive(Debug, Clone, PartialEq)]
pub struct Preferences {
    /// Colour theme.
    pub theme: Theme,
    /// Default conflict policy for copy and move.
    pub conflict_policy: ConflictPolicy,
    /// Ask before moving items to the trash.
    pub confirm_trash: bool,
    /// Start folder as typed; empty means "reopen the last session".
    pub start_folder: String,
    /// Text size multiple.
    pub text_scale: f32,
}

impl Settings {
    /// The current preferences, for editing in the settings window.
    pub fn preferences(&self) -> Preferences {
        Preferences {
            theme: self.theme,
            conflict_policy: self.conflict_policy,
            confirm_trash: self.confirm_trash,
            start_folder: self
                .start_folder
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_default(),
            text_scale: self.text_scale,
        }
    }

    /// Store edited preferences.
    ///
    /// # Arguments
    ///
    /// * `preferences` - The values from the settings window.
    ///
    /// # Errors
    ///
    /// Returns a message (and keeps the old start folder) if the start folder is not
    /// an existing folder; the other preferences are still applied.
    pub fn apply_preferences(&mut self, preferences: Preferences) -> Result<(), String> {
        self.theme = preferences.theme;
        self.conflict_policy = preferences.conflict_policy;
        self.confirm_trash = preferences.confirm_trash;
        self.text_scale = preferences
            .text_scale
            .clamp(*TEXT_SCALE_RANGE.start(), *TEXT_SCALE_RANGE.end());
        let start_folder = preferences.start_folder.trim();
        if start_folder.is_empty() {
            self.start_folder = None;
            return Ok(());
        }
        let path = PathBuf::from(start_folder);
        if !path.is_dir() {
            return Err(format!("Start folder not found: {start_folder}"));
        }
        self.start_folder = Some(path);
        Ok(())
    }
}

/// Scale every text style relative to egui's defaults.
///
/// # Arguments
///
/// * `ctx` - egui context to restyle.
/// * `scale` - Multiple of the default text sizes.
pub fn apply_text_scale(ctx: &egui::Context, scale: f32) {
    ctx.all_styles_mut(|style| {
        style.text_styles = egui::style::default_text_styles()
            .into_iter()
            .map(|(text_style, mut font)| {
                font.size *= scale;
                (text_style, font)
            })
            .collect();
    });
}

impl Default for Settings {
    fn default() -> Self {
        let home = home_dir();
        // Seed favorites with the usual user folders that actually exist.
        let favorites = std::iter::once(home.clone())
            .chain(
                ["Desktop", "Documents", "Downloads", "Pictures"]
                    .iter()
                    .map(|name| home.join(name)),
            )
            .filter(|path| path.is_dir())
            .collect();
        Self {
            theme: Theme::default(),
            zoom: 1.0,
            dual_pane: true,
            show_sidebar: true,
            show_hidden: false,
            show_preview: false,
            columns: SortColumn::DEFAULT_VISIBLE.to_vec(),
            conflict_policy: ConflictPolicy::default(),
            favorites,
            tabs: [vec![home.clone()], vec![home]],
            active_tabs: [0, 0],
            active_pane: 0,
            confirm_trash: true,
            start_folder: None,
            text_scale: 1.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_dark_dual_pane_at_home() {
        let settings = Settings::default();
        assert_eq!(settings.theme, Theme::Dark);
        assert!(settings.dual_pane);
        assert!((settings.zoom - 1.0).abs() < f32::EPSILON);
        assert_eq!(settings.tabs[0], [home_dir()]);
    }

    #[test]
    fn preferences_round_trip_and_validate_start_folder() {
        let mut settings = Settings::default();
        let mut preferences = settings.preferences();
        preferences.confirm_trash = false;
        preferences.text_scale = 9.0;
        preferences.start_folder = std::env::temp_dir().display().to_string();
        assert_eq!(settings.apply_preferences(preferences.clone()), Ok(()));
        assert!(!settings.confirm_trash);
        assert!((settings.text_scale - 2.0).abs() < f32::EPSILON, "clamped");
        assert_eq!(settings.start_folder, Some(std::env::temp_dir()));

        preferences.start_folder = "/definitely/not/here".to_owned();
        assert!(settings.apply_preferences(preferences).is_err());
        assert_eq!(settings.start_folder, Some(std::env::temp_dir()), "kept");
    }

    #[test]
    fn deserialising_partial_data_fills_defaults() {
        // eframe persists settings as RON, so parse an older, partial RON save.
        let parsed: Settings = ron::from_str("(theme: Gray, zoom: 1.5)").expect("parse settings");
        assert_eq!(parsed.theme, Theme::Gray);
        assert!((parsed.zoom - 1.5).abs() < f32::EPSILON);
        assert!(parsed.dual_pane);
    }
}
