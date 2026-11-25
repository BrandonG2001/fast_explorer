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
    fn deserialising_partial_data_fills_defaults() {
        // eframe persists settings as RON, so parse an older, partial RON save.
        let parsed: Settings = ron::from_str("(theme: Gray, zoom: 1.5)").expect("parse settings");
        assert_eq!(parsed.theme, Theme::Gray);
        assert!((parsed.zoom - 1.5).abs() < f32::EPSILON);
        assert!(parsed.dual_pane);
    }
}
