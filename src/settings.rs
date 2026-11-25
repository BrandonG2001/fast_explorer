//! User settings persisted between sessions by eframe's storage.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::command::{Command, KeyOverride};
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
/// The toolbar's command buttons until the user customizes them.
pub const DEFAULT_TOOLBAR: [Command; 5] = [
    Command::Search,
    Command::Undo,
    Command::Refresh,
    Command::SwapPanes,
    Command::AddFavorite,
];

/// How a lister shows a folder's contents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum FolderView {
    /// A table of names, sizes and dates.
    #[default]
    Details,
    /// A grid of picture tiles.
    Thumbnails,
}

/// How the two listers are arranged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Split {
    /// Left and right.
    #[default]
    SideBySide,
    /// One above the other.
    Stacked,
}

/// Which side of the window the sidebar sits on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SidebarSide {
    /// Left of the listers.
    #[default]
    Left,
    /// Right of the listers.
    Right,
}

/// Where the preview pane sits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PreviewPlace {
    /// Right of the listers.
    #[default]
    Right,
    /// Below the listers.
    Bottom,
}

/// A named arrangement of the window: which panels show and where, and the tabs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedLayout {
    /// The name shown in the Layout menu.
    pub name: String,
    /// Two listers or one.
    pub dual_pane: bool,
    /// Side by side or stacked.
    pub split: Split,
    /// Whether the sidebar shows.
    pub show_sidebar: bool,
    /// Which side the sidebar is on.
    pub sidebar_side: SidebarSide,
    /// Whether the preview pane shows.
    pub show_preview: bool,
    /// Where the preview pane is.
    pub preview_place: PreviewPlace,
    /// Tab folders for the two listers.
    pub tabs: [Vec<PathBuf>; 2],
    /// Active tab of each lister.
    pub active_tabs: [usize; 2],
}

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
    /// How the two listers are arranged.
    pub split: Split,
    /// Which side the sidebar is on.
    pub sidebar_side: SidebarSide,
    /// Where the preview pane is.
    pub preview_place: PreviewPlace,
    /// Layouts the user saved, in menu order.
    pub layouts: Vec<SavedLayout>,
    /// The user's changes to the default keyboard shortcuts.
    pub key_overrides: Vec<KeyOverride>,
    /// The toolbar's command buttons, in order.
    pub toolbar: Vec<Command>,
    /// Views the user chose for folders. A folder not listed uses the view of its
    /// nearest listed parent, or [`FolderView::Details`] when there is none; only
    /// choices that differ from what the folder would inherit are kept.
    pub folder_views: BTreeMap<PathBuf, FolderView>,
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
    /// The view a folder inherits: the choice for it or its nearest parent.
    ///
    /// # Arguments
    ///
    /// * `folder` - Where to start looking; `ancestors()` yields the folder
    ///   itself first, then each parent up to the root.
    fn inherited_view(&self, folder: Option<&Path>) -> FolderView {
        folder
            .into_iter()
            .flat_map(Path::ancestors)
            .find_map(|ancestor| self.folder_views.get(ancestor).copied())
            .unwrap_or_default()
    }

    /// Whether `folder` is shown as thumbnails rather than the detail table.
    ///
    /// # Arguments
    ///
    /// * `folder` - The folder a lister is showing.
    pub fn shows_thumbnails(&self, folder: &Path) -> bool {
        self.inherited_view(Some(folder)) == FolderView::Thumbnails
    }

    /// Switch `folder` (and the subfolders that follow it) between thumbnails
    /// and the detail table, remembering the choice for the next visit and run.
    ///
    /// # Arguments
    ///
    /// * `folder` - The folder a lister is showing.
    pub fn toggle_thumbnails(&mut self, folder: &Path) {
        let view = match self.inherited_view(Some(folder)) {
            FolderView::Details => FolderView::Thumbnails,
            FolderView::Thumbnails => FolderView::Details,
        };
        // A choice equal to the parent's adds nothing, so it is dropped; this
        // also keeps switching back and forth from growing the saved list.
        if view == self.inherited_view(folder.parent()) {
            self.folder_views.remove(folder);
        } else {
            self.folder_views.insert(folder.to_path_buf(), view);
        }
    }

    /// Snapshot the current arrangement under `name`.
    ///
    /// # Arguments
    ///
    /// * `name` - The layout's name.
    /// * `tabs` - The listers' current tab folders.
    /// * `active_tabs` - Each lister's active tab.
    pub fn capture_layout(
        &self,
        name: String,
        tabs: [Vec<PathBuf>; 2],
        active_tabs: [usize; 2],
    ) -> SavedLayout {
        SavedLayout {
            name,
            dual_pane: self.dual_pane,
            split: self.split,
            show_sidebar: self.show_sidebar,
            sidebar_side: self.sidebar_side,
            show_preview: self.show_preview,
            preview_place: self.preview_place,
            tabs,
            active_tabs,
        }
    }

    /// Save `layout`, replacing a saved layout with the same name (ignoring case).
    pub fn save_layout(&mut self, layout: SavedLayout) {
        match self
            .layouts
            .iter_mut()
            .find(|saved| saved.name.eq_ignore_ascii_case(&layout.name))
        {
            Some(saved) => *saved = layout,
            None => self.layouts.push(layout),
        }
    }

    /// Switch to `layout`: its panels, placement and tabs.
    pub fn apply_layout(&mut self, layout: &SavedLayout) {
        self.dual_pane = layout.dual_pane;
        self.split = layout.split;
        self.show_sidebar = layout.show_sidebar;
        self.sidebar_side = layout.sidebar_side;
        self.show_preview = layout.show_preview;
        self.preview_place = layout.preview_place;
        self.tabs.clone_from(&layout.tabs);
        self.active_tabs = layout.active_tabs;
    }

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
            split: Split::default(),
            sidebar_side: SidebarSide::default(),
            preview_place: PreviewPlace::default(),
            layouts: Vec::new(),
            key_overrides: Vec::new(),
            toolbar: DEFAULT_TOOLBAR.to_vec(),
            folder_views: BTreeMap::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbnails_are_remembered_per_folder() {
        let mut settings = Settings::default();
        let pictures = Path::new("pictures");
        let screenshots = pictures.join("screenshots");
        settings.toggle_thumbnails(&screenshots);
        assert!(settings.shows_thumbnails(&screenshots));
        // The parent keeps the detail table.
        assert!(!settings.shows_thumbnails(pictures));
        settings.toggle_thumbnails(&screenshots);
        assert!(!settings.shows_thumbnails(&screenshots));
        assert!(settings.folder_views.is_empty());
    }

    #[test]
    fn subfolders_follow_their_nearest_chosen_parent() {
        let mut settings = Settings::default();
        let photos = Path::new("photos");
        let trip = photos.join("trip");
        let scans = trip.join("scans");
        let deep = scans.join("2024");
        settings.toggle_thumbnails(photos);
        assert!(settings.shows_thumbnails(&deep));
        // A subfolder can opt out, and its own subfolders follow it.
        settings.toggle_thumbnails(&scans);
        assert!(settings.shows_thumbnails(&trip));
        assert!(!settings.shows_thumbnails(&deep));
        // Switching it back matches the parent again, so nothing is kept for it.
        settings.toggle_thumbnails(&scans);
        assert!(settings.shows_thumbnails(&deep));
        assert_eq!(settings.folder_views.len(), 1);
    }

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
    fn layouts_save_by_name_and_restore() {
        let mut settings = Settings {
            split: Split::Stacked,
            sidebar_side: SidebarSide::Right,
            ..Settings::default()
        };
        let tabs = [
            vec![PathBuf::from("/a")],
            vec![PathBuf::from("/b"), PathBuf::from("/c")],
        ];
        let work = settings.capture_layout("Work".to_owned(), tabs.clone(), [0, 1]);
        settings.save_layout(work);

        settings.split = Split::SideBySide;
        let replaced = settings.capture_layout("WORK".to_owned(), tabs.clone(), [0, 0]);
        settings.save_layout(replaced);
        assert_eq!(settings.layouts.len(), 1, "same name (any case) replaces");

        let saved = settings.layouts[0].clone();
        settings.split = Split::Stacked;
        settings.tabs = [Vec::new(), Vec::new()];
        settings.apply_layout(&saved);
        assert_eq!(settings.split, Split::SideBySide);
        assert_eq!(settings.sidebar_side, SidebarSide::Right);
        assert_eq!(settings.tabs, tabs);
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
