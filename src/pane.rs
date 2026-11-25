//! State for a lister pane: its tabs, each with history, an async-loaded listing,
//! a quick filter, sorting and selection.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use crate::archive;
use crate::entry::{FileEntry, list_directory_streamed};
use crate::error::FsResult;
use crate::format::path_label;
use crate::sort::{SortSpec, sort_entries};

/// How often a slow listing shows what it has read so far. Quicker folders finish
/// within it and appear all at once, sorted in the background as before.
const STREAM_INTERVAL: Duration = Duration::from_millis(150);

/// Whether a tab's listing is ready.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadState {
    /// A background read is in flight.
    Loading,
    /// The listing is up to date.
    Ready,
    /// The last read failed with this message.
    Failed(String),
}

/// How a click or key press should change the selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SelectMode {
    /// Select only the target (plain click / arrow key).
    #[default]
    Replace,
    /// Toggle the target, keep the rest (Ctrl+click).
    Toggle,
    /// Select the range from the anchor to the target (Shift+click / Shift+arrow).
    Range,
    /// Move the cursor without touching the selection (Ctrl+arrow).
    CursorOnly,
}

/// Cached numbers for the status bar, recomputed only when the view changes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ViewStats {
    /// Rows currently shown (after hidden-file and quick-filter rules).
    pub visible: usize,
    /// Selected rows among the visible ones.
    pub selected: usize,
    /// Selected sub-folders.
    pub selected_dirs: usize,
    /// Total bytes of selected rows with a known size.
    pub selected_bytes: u64,
}

/// A message from a background listing.
#[derive(Debug)]
enum LoadMessage {
    /// Entries read so far from a slow folder (unsorted); more follow.
    Partial(Vec<FileEntry>),
    /// The remaining entries, sorted; the listing is complete.
    Done(FsResult<Listing>),
}

/// A finished background listing.
#[derive(Debug)]
struct Listing {
    entries: Vec<FileEntry>,
    /// Space available to the user on the folder's drive.
    free_space: Option<u64>,
}

/// An in-place rename in progress (F2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineRename {
    /// The entry's name when renaming started; it identifies the row even if the
    /// listing reloads meanwhile.
    pub original: OsString,
    /// The name being typed.
    pub text: String,
    /// Set until the text box has taken focus and selected the name.
    pub needs_focus: bool,
}

/// What to restore after a listing (re)loads.
#[derive(Debug, Default)]
struct Restore {
    selected: HashSet<Box<str>>,
    cursor: Option<Box<str>>,
}

/// One folder tab in a lister.
#[derive(Debug)]
pub struct Tab {
    path: PathBuf,
    back: Vec<PathBuf>,
    forward: Vec<PathBuf>,
    entries: Vec<FileEntry>,
    /// Indices into `entries` that pass the filters, in ascending (= sorted) order.
    visible: Vec<usize>,
    /// Index into `entries` of the keyboard cursor.
    cursor: Option<usize>,
    /// Index into `entries` where Shift-range selection starts.
    anchor: Option<usize>,
    filter: String,
    sort: SortSpec,
    show_hidden: bool,
    state: LoadState,
    pending: Option<Receiver<LoadMessage>>,
    /// Whether partial results of the current load are shown as they arrive (when
    /// opening a folder) rather than held back (when refreshing one, so the shown
    /// listing does not shrink and regrow).
    show_partial: bool,
    /// Whether `entries` currently holds partial results of the current load.
    showing_partial: bool,
    /// Partial results held back until the load completes.
    held_back: Vec<FileEntry>,
    free_space: Option<u64>,
    renaming: Option<InlineRename>,
    restore: Restore,
    stats: ViewStats,
    scroll_to_cursor: bool,
}

impl Tab {
    /// Create a tab and start loading `path` in the background.
    ///
    /// # Arguments
    ///
    /// * `path` - Folder to show.
    /// * `sort` - Initial sort order.
    /// * `show_hidden` - Whether hidden entries are visible.
    /// * `ctx` - egui context, used to wake the UI when loading completes.
    pub fn new(path: PathBuf, sort: SortSpec, show_hidden: bool, ctx: &egui::Context) -> Self {
        let mut tab = Self {
            path,
            back: Vec::new(),
            forward: Vec::new(),
            entries: Vec::new(),
            visible: Vec::new(),
            cursor: None,
            anchor: None,
            filter: String::new(),
            sort,
            show_hidden,
            state: LoadState::Loading,
            pending: None,
            show_partial: true,
            showing_partial: false,
            held_back: Vec::new(),
            restore: Restore::default(),
            stats: ViewStats::default(),
            free_space: None,
            renaming: None,
            scroll_to_cursor: false,
        };
        tab.start_load(true, ctx);
        tab
    }

    /// The folder this tab shows.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Short title for the tab strip: the folder name, or the full path for roots.
    pub fn title(&self) -> String {
        path_label(&self.path)
    }

    /// Current load state.
    pub fn state(&self) -> &LoadState {
        &self.state
    }

    /// All loaded entries in sorted order (including filtered-out ones).
    pub fn entries(&self) -> &[FileEntry] {
        &self.entries
    }

    /// Indices into [`Self::entries`] of the rows to display.
    pub fn visible(&self) -> &[usize] {
        &self.visible
    }

    /// Entry index of the keyboard cursor.
    pub fn cursor(&self) -> Option<usize> {
        self.cursor
    }

    /// The current sort order.
    pub fn sort(&self) -> SortSpec {
        self.sort
    }

    /// Free space on this folder's drive, as of the last load.
    pub fn free_space(&self) -> Option<u64> {
        self.free_space
    }

    /// Start renaming the cursor entry in place.
    pub fn start_rename(&mut self) {
        self.renaming = self.cursor_entry().map(|entry| InlineRename {
            original: entry.os_name().to_os_string(),
            text: entry.name().to_owned(),
            needs_focus: true,
        });
    }

    /// Take the in-progress rename out while drawing (see [`Self::put_rename`]).
    pub fn take_rename(&mut self) -> Option<InlineRename> {
        self.renaming.take()
    }

    /// Put an in-progress rename back after drawing.
    pub fn put_rename(&mut self, rename: InlineRename) {
        self.renaming = Some(rename);
    }

    /// Clear the quick filter.
    ///
    /// # Returns
    ///
    /// `true` if there was a filter to clear.
    pub fn clear_filter(&mut self) -> bool {
        if self.filter.is_empty() {
            return false;
        }
        self.filter.clear();
        self.rebuild_view();
        true
    }

    /// Cached status-bar numbers.
    pub fn stats(&self) -> ViewStats {
        self.stats
    }

    /// Mutable access to the quick-filter text; call [`Self::rebuild_view`] after editing.
    pub fn filter_mut(&mut self) -> &mut String {
        &mut self.filter
    }

    /// Whether a back / forward step is available.
    pub fn can_go_back(&self) -> bool {
        !self.back.is_empty()
    }

    /// Whether a forward step is available.
    pub fn can_go_forward(&self) -> bool {
        !self.forward.is_empty()
    }

    /// Return and clear the "scroll the cursor into view" request.
    pub fn take_scroll_request(&mut self) -> bool {
        std::mem::take(&mut self.scroll_to_cursor)
    }

    /// Navigate to `path`, recording history. Navigating to the current folder refreshes it.
    ///
    /// # Arguments
    ///
    /// * `path` - Destination folder.
    /// * `ctx` - egui context for the load notification.
    pub fn navigate(&mut self, path: PathBuf, ctx: &egui::Context) {
        if path == self.path {
            return self.refresh(ctx);
        }
        let previous = std::mem::replace(&mut self.path, path);
        self.back.push(previous);
        self.forward.clear();
        self.reset_for_new_folder(None, ctx);
    }

    /// Show `item` in this tab: go to its folder (if needed) and select it.
    ///
    /// # Arguments
    ///
    /// * `item` - Full path of a file or folder (e.g. a search result).
    /// * `ctx` - egui context for the load notification.
    pub fn reveal(&mut self, item: &Path, ctx: &egui::Context) {
        let (Some(folder), Some(name)) = (item.parent(), item.file_name()) else {
            return;
        };
        let name: Box<str> = name.to_string_lossy().into();
        if folder != self.path {
            let previous = std::mem::replace(&mut self.path, folder.to_path_buf());
            self.back.push(previous);
            self.forward.clear();
            self.filter.clear();
            self.renaming = None;
        }
        self.refresh_and_focus(&name, ctx);
    }

    /// Go to the parent folder, placing the cursor on the folder we came from.
    pub fn go_up(&mut self, ctx: &egui::Context) {
        let Some(parent) = self.path.parent().map(Path::to_path_buf) else {
            return;
        };
        let child = self
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into());
        let previous = std::mem::replace(&mut self.path, parent);
        self.back.push(previous);
        self.forward.clear();
        self.reset_for_new_folder(child, ctx);
    }

    /// Step back in history.
    pub fn go_back(&mut self, ctx: &egui::Context) {
        if let Some(path) = self.back.pop() {
            let previous = std::mem::replace(&mut self.path, path);
            self.forward.push(previous);
            self.reset_for_new_folder(None, ctx);
        }
    }

    /// Step forward in history.
    pub fn go_forward(&mut self, ctx: &egui::Context) {
        if let Some(path) = self.forward.pop() {
            let previous = std::mem::replace(&mut self.path, path);
            self.back.push(previous);
            self.reset_for_new_folder(None, ctx);
        }
    }

    /// Reload the current folder, keeping the selection and cursor by name.
    pub fn refresh(&mut self, ctx: &egui::Context) {
        self.restore = Restore {
            selected: self
                .entries
                .iter()
                .filter(|entry| entry.is_selected())
                .map(|entry| entry.name().into())
                .collect(),
            cursor: self.cursor_entry().map(|entry| entry.name().into()),
        };
        self.start_load(false, ctx);
    }

    /// Reload the current folder and put the cursor (and selection) on `name`,
    /// e.g. after renaming or creating an item.
    ///
    /// # Arguments
    ///
    /// * `name` - Display name of the entry to focus.
    /// * `ctx` - egui context for the load notification.
    pub fn refresh_and_focus(&mut self, name: &str, ctx: &egui::Context) {
        self.restore = Restore {
            selected: HashSet::from([name.into()]),
            cursor: Some(name.into()),
        };
        self.start_load(false, ctx);
    }

    fn reset_for_new_folder(&mut self, cursor_name: Option<Box<str>>, ctx: &egui::Context) {
        self.filter.clear();
        self.renaming = None;
        self.restore = Restore {
            selected: HashSet::new(),
            cursor: cursor_name,
        };
        self.start_load(true, ctx);
    }

    /// Spawn a background thread that lists and sorts the folder.
    ///
    /// # Arguments
    ///
    /// * `show_partial` - Show a slow folder's entries as they are read.
    /// * `ctx` - egui context for the load notification.
    fn start_load(&mut self, show_partial: bool, ctx: &egui::Context) {
        let (sender, receiver) = mpsc::channel();
        let path = self.path.clone();
        let sort = self.sort;
        // `Context` is a cheap, thread-safe handle (an `Arc` internally).
        let ctx = ctx.clone();
        thread::spawn(move || {
            // Sending fails only if the tab moved on and dropped the receiver:
            // a stale result, so it is ignored.
            let send = |message| {
                if sender.send(message).is_ok() {
                    ctx.request_repaint();
                }
            };
            // Inside an archive there is no free space to report: it is read-only.
            let listed = match archive::locate(&path) {
                Some(place) => archive::list(&place).map(|entries| (entries, None)),
                None => list_directory_streamed(&path, STREAM_INTERVAL, |batch| {
                    send(LoadMessage::Partial(batch));
                })
                .map(|entries| (entries, fs4::available_space(&path).ok())),
            };
            let result = listed.map(|(mut entries, free_space)| {
                sort_entries(&mut entries, sort);
                Listing {
                    entries,
                    free_space,
                }
            });
            send(LoadMessage::Done(result));
        });
        // Replacing the receiver drops any older one, discarding its stale results.
        self.pending = Some(receiver);
        self.state = LoadState::Loading;
        self.show_partial = show_partial;
        self.showing_partial = false;
        self.held_back.clear();
    }

    /// Apply background load results, if any. Call once per frame.
    ///
    /// # Returns
    ///
    /// `true` if the listing changed.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        // `while let` keeps going while the pattern matches, like a Python `while`
        // loop around a walrus assignment.
        while let Some(message) = self.pending.as_ref().and_then(|rx| rx.try_recv().ok()) {
            changed = true;
            match message {
                LoadMessage::Partial(batch) => self.add_partial(batch),
                LoadMessage::Done(result) => {
                    self.pending = None;
                    self.finish_load(result);
                }
            }
        }
        changed
    }

    /// Show (or hold back) entries read so far by a slow load.
    fn add_partial(&mut self, batch: Vec<FileEntry>) {
        if !self.show_partial {
            self.held_back.extend(batch);
            return;
        }
        if !self.showing_partial {
            // The first batch replaces the previous folder's listing.
            self.entries.clear();
            self.cursor = None;
            self.anchor = None;
            self.showing_partial = true;
        }
        self.entries.extend(batch);
        self.resort();
        self.rebuild_view();
    }

    /// Apply a completed load: the full listing, then the cursor and selection to
    /// restore.
    fn finish_load(&mut self, result: FsResult<Listing>) {
        match result {
            Ok(listing) => {
                let streamed = std::mem::take(&mut self.held_back);
                if self.showing_partial {
                    // Keep what the user selected while the folder was loading, and
                    // their cursor unless a specific one was asked for.
                    let restore = &mut self.restore;
                    restore.selected.extend(
                        self.entries
                            .iter()
                            .filter(|entry| entry.is_selected())
                            .map(|entry| entry.name().into()),
                    );
                    if restore.cursor.is_none() {
                        restore.cursor = self
                            .cursor
                            .and_then(|index| self.entries.get(index))
                            .map(|entry| entry.name().into());
                    }
                } else {
                    self.entries.clear();
                }
                self.entries.extend(streamed);
                if self.entries.is_empty() {
                    // Nothing streamed: the listing arrived whole, already sorted.
                    self.entries = listing.entries;
                } else {
                    self.entries.extend(listing.entries);
                    sort_entries(&mut self.entries, self.sort);
                }
                self.free_space = listing.free_space;
                self.state = LoadState::Ready;
            }
            Err(error) => {
                self.entries.clear();
                self.state = LoadState::Failed(error.to_string());
            }
        }
        self.showing_partial = false;
        let restore = std::mem::take(&mut self.restore);
        for entry in &mut self.entries {
            entry.set_selected(restore.selected.contains(entry.name()));
        }
        self.cursor = restore
            .cursor
            .and_then(|name| self.entries.iter().position(|entry| *entry.name() == *name));
        self.anchor = self.cursor;
        self.rebuild_view();
        self.scroll_to_cursor = true;
    }

    /// Recompute visible rows and stats after the filter or hidden-file setting changed.
    pub fn rebuild_view(&mut self) {
        let needle = self.filter.to_lowercase();
        let show_hidden = self.show_hidden;
        self.visible = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| show_hidden || !entry.is_hidden())
            .filter(|(_, entry)| needle.is_empty() || entry.name_lower().contains(&needle))
            .map(|(index, _)| index)
            .collect();
        if self
            .cursor
            .is_none_or(|cursor| self.position_of(cursor).is_none())
        {
            self.cursor = self.visible.first().copied();
            self.anchor = self.cursor;
        }
        self.update_stats();
    }

    /// Show or hide hidden entries.
    pub fn set_show_hidden(&mut self, show_hidden: bool) {
        self.show_hidden = show_hidden;
        self.rebuild_view();
    }

    /// Re-sort the listing, keeping the cursor and selection on the same entries.
    pub fn set_sort(&mut self, sort: SortSpec) {
        self.sort = sort;
        self.resort();
        self.rebuild_view();
        self.scroll_to_cursor = true;
    }

    /// Sort the entries by the current order, keeping the cursor on the same entry
    /// (the selection travels with the entries themselves).
    fn resort(&mut self) {
        let cursor_name: Option<Box<str>> = self.cursor_entry().map(|entry| entry.name().into());
        sort_entries(&mut self.entries, self.sort);
        self.cursor = cursor_name
            .and_then(|name| self.entries.iter().position(|entry| *entry.name() == *name));
        self.anchor = self.cursor;
    }

    /// Position of an entry index within `visible` (binary search: `visible` is ascending).
    fn position_of(&self, entry_index: usize) -> Option<usize> {
        self.visible.binary_search(&entry_index).ok()
    }

    /// The entry under the keyboard cursor.
    pub fn cursor_entry(&self) -> Option<&FileEntry> {
        self.cursor.and_then(|index| self.entries.get(index))
    }

    /// Apply a click or key press on the row at `entry_index`.
    ///
    /// # Arguments
    ///
    /// * `entry_index` - Index into [`Self::entries`].
    /// * `mode` - How the selection should change.
    pub fn select(&mut self, entry_index: usize, mode: SelectMode) {
        match mode {
            SelectMode::Replace => {
                self.clear_selection_silently();
                self.entries[entry_index].set_selected(true);
                self.anchor = Some(entry_index);
            }
            SelectMode::Toggle => {
                let entry = &mut self.entries[entry_index];
                entry.set_selected(!entry.is_selected());
                self.anchor = Some(entry_index);
            }
            SelectMode::Range => {
                let anchor = self.anchor.and_then(|a| self.position_of(a)).unwrap_or(0);
                let target = self.position_of(entry_index).unwrap_or(anchor);
                self.clear_selection_silently();
                let (start, end) = (anchor.min(target), anchor.max(target));
                for &index in &self.visible[start..=end] {
                    self.entries[index].set_selected(true);
                }
            }
            SelectMode::CursorOnly => {}
        }
        self.cursor = Some(entry_index);
        self.update_stats();
    }

    /// Move the cursor by `delta` visible rows (clamped), applying `mode` at the target.
    ///
    /// # Arguments
    ///
    /// * `delta` - Rows to move; negative moves up. Use `isize::MIN`/`MAX` for Home/End.
    /// * `mode` - Selection behaviour at the new position.
    pub fn move_cursor(&mut self, delta: isize, mode: SelectMode) {
        let Some(last) = self.visible.len().checked_sub(1) else {
            return;
        };
        let current = self.cursor.and_then(|c| self.position_of(c)).unwrap_or(0);
        let target = current.saturating_add_signed(delta).min(last);
        self.select(self.visible[target], mode);
        self.scroll_to_cursor = true;
    }

    /// Jump the cursor to the first visible entry whose name starts with `prefix`
    /// (lower-case), selecting it. Used for find-as-you-type.
    ///
    /// # Returns
    ///
    /// `true` if a match was found.
    pub fn jump_to_prefix(&mut self, prefix: &str) -> bool {
        let found = self
            .visible
            .iter()
            .copied()
            .find(|&index| self.entries[index].name_lower().starts_with(prefix));
        if let Some(index) = found {
            self.select(index, SelectMode::Replace);
            self.scroll_to_cursor = true;
        }
        found.is_some()
    }

    /// Select or deselect every visible row.
    pub fn select_all(&mut self, selected: bool) {
        for &index in &self.visible {
            self.entries[index].set_selected(selected);
        }
        self.update_stats();
    }

    fn clear_selection_silently(&mut self) {
        for entry in &mut self.entries {
            entry.set_selected(false);
        }
    }

    /// Full paths of the selected, visible entries.
    pub fn selected_paths(&self) -> Vec<PathBuf> {
        self.visible
            .iter()
            .map(|&index| &self.entries[index])
            .filter(|entry| entry.is_selected())
            .map(|entry| self.path.join(entry.os_name()))
            .collect()
    }

    /// Record a batch of calculated folder sizes in one pass over the listing.
    ///
    /// # Arguments
    ///
    /// * `sizes` - Map from OS file name to total size in bytes.
    pub fn apply_sizes(&mut self, sizes: &HashMap<&OsStr, u64>) {
        for entry in &mut self.entries {
            if let Some(&bytes) = sizes.get(entry.os_name()) {
                entry.set_size(bytes);
            }
        }
        self.update_stats();
    }

    fn update_stats(&mut self) {
        let mut stats = ViewStats {
            visible: self.visible.len(),
            ..ViewStats::default()
        };
        for entry in self.visible.iter().map(|&index| &self.entries[index]) {
            if entry.is_selected() {
                stats.selected += 1;
                stats.selected_dirs += usize::from(entry.is_dir());
                stats.selected_bytes += entry.size().unwrap_or(0);
            }
        }
        self.stats = stats;
    }
}

/// A lister: a strip of tabs plus UI-only state such as path editing.
#[derive(Debug)]
pub struct Pane {
    tabs: Vec<Tab>,
    active: usize,
    /// `Some(text)` while the path bar is in text-edit mode.
    pub path_edit: Option<String>,
    /// Set to move keyboard focus to the quick filter on the next frame.
    pub focus_filter: bool,
}

impl Pane {
    /// Create a pane with one tab per path (at least one tab is always created).
    ///
    /// # Arguments
    ///
    /// * `paths` - Folders to open as tabs; empty means the home folder.
    /// * `active` - Index of the tab to activate (clamped).
    /// * `show_hidden` - Whether hidden entries are visible.
    /// * `ctx` - egui context for load notifications.
    pub fn new(paths: &[PathBuf], active: usize, show_hidden: bool, ctx: &egui::Context) -> Self {
        let mut tabs: Vec<Tab> = paths
            .iter()
            .map(|path| Tab::new(nearest_folder(path), SortSpec::default(), show_hidden, ctx))
            .collect();
        if tabs.is_empty() {
            tabs.push(Tab::new(home_dir(), SortSpec::default(), show_hidden, ctx));
        }
        let active = active.min(tabs.len() - 1);
        Self {
            tabs,
            active,
            path_edit: None,
            focus_filter: false,
        }
    }

    /// All tabs.
    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    /// Mutable access to all tabs.
    pub fn tabs_mut(&mut self) -> &mut [Tab] {
        &mut self.tabs
    }

    /// Index of the active tab.
    pub fn active_index(&self) -> usize {
        self.active
    }

    /// The active tab.
    pub fn tab(&self) -> &Tab {
        &self.tabs[self.active]
    }

    /// The active tab, mutably.
    pub fn tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }

    /// Activate tab `index` (ignored if out of range).
    pub fn set_active(&mut self, index: usize) {
        if index < self.tabs.len() {
            self.active = index;
            self.path_edit = None;
        }
    }

    /// Open a new tab on `path` and activate it, inheriting the current sort order.
    pub fn open_tab(&mut self, path: PathBuf, show_hidden: bool, ctx: &egui::Context) {
        let sort = self.tab().sort();
        self.tabs.push(Tab::new(path, sort, show_hidden, ctx));
        self.active = self.tabs.len() - 1;
    }

    /// Close tab `index`; the last remaining tab is never closed.
    pub fn close_tab(&mut self, index: usize) {
        if self.tabs.len() > 1 && index < self.tabs.len() {
            self.tabs.remove(index);
            if self.active >= index && self.active > 0 {
                self.active -= 1;
            }
        }
    }

    /// Move tab `from` so it sits before the tab now at `to` (or last, if `to` is the
    /// tab count), and activate it.
    ///
    /// # Arguments
    ///
    /// * `from` - Index of the tab to move.
    /// * `to` - Insertion position, counted before the move.
    pub fn move_tab(&mut self, from: usize, to: usize) {
        if from >= self.tabs.len() {
            return;
        }
        let tab = self.tabs.remove(from);
        // Removing `from` shifts every later position one place left.
        let to = if to > from { to - 1 } else { to };
        self.insert_tab(to, tab);
    }

    /// Remove tab `index` to move it elsewhere; the last tab is never given away.
    ///
    /// # Returns
    ///
    /// The tab, or `None` if it is the only one (or `index` is out of range).
    pub fn take_tab(&mut self, index: usize) -> Option<Tab> {
        if self.tabs.len() < 2 || index >= self.tabs.len() {
            return None;
        }
        let tab = self.tabs.remove(index);
        if self.active >= self.tabs.len() || self.active > index {
            self.active = self.active.saturating_sub(1);
        }
        Some(tab)
    }

    /// Insert `tab` at position `index` (clamped) and activate it.
    pub fn insert_tab(&mut self, index: usize, tab: Tab) {
        let index = index.min(self.tabs.len());
        self.tabs.insert(index, tab);
        self.active = index;
        self.path_edit = None;
    }

    /// Cycle to the next tab, wrapping around.
    pub fn next_tab(&mut self) {
        self.set_active((self.active + 1) % self.tabs.len());
    }

    /// Paths of all tabs, for saving the session.
    pub fn tab_paths(&self) -> Vec<PathBuf> {
        self.tabs.iter().map(|tab| tab.path.clone()).collect()
    }
}

/// The closest folder at or above `path` that still exists, else the home folder.
///
/// Used when restoring saved tabs, so a deleted or unplugged folder opens its
/// nearest surviving parent instead of an error.
///
/// # Arguments
///
/// * `path` - The folder that was saved.
///
/// # Returns
///
/// `path` itself if it is a folder (or a place in an archive), otherwise its
/// nearest existing ancestor.
pub fn nearest_folder(path: &Path) -> PathBuf {
    path.ancestors()
        .find(|ancestor| archive::is_browsable(ancestor))
        .map_or_else(home_dir, Path::to_path_buf)
}

/// The user's home folder, falling back to the current directory.
pub fn home_dir() -> PathBuf {
    std::env::home_dir()
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("/"))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::{Duration, Instant};

    use super::*;

    /// Poll until the background load finishes (bounded so a bug cannot hang the suite).
    fn wait_loaded(tab: &mut Tab) {
        let deadline = Instant::now() + Duration::from_secs(10);
        // `poll` also reports partial results, so wait for the state to settle.
        tab.poll();
        while *tab.state() == LoadState::Loading {
            tab.poll();
            assert!(Instant::now() < deadline, "listing did not load in time");
            thread::yield_now();
        }
    }

    fn fixture() -> (tempfile::TempDir, Tab, egui::Context) {
        let temp = tempfile::tempdir().expect("create temp dir");
        for name in ["b.txt", "a.txt", "c.log"] {
            fs::write(temp.path().join(name), name).expect("write file");
        }
        fs::create_dir(temp.path().join("sub")).expect("create sub");
        let ctx = egui::Context::default();
        let mut tab = Tab::new(temp.path().to_path_buf(), SortSpec::default(), true, &ctx);
        wait_loaded(&mut tab);
        (temp, tab, ctx)
    }

    fn visible_names(tab: &Tab) -> Vec<&str> {
        tab.visible()
            .iter()
            .map(|&i| tab.entries()[i].name())
            .collect()
    }

    fn listing(entries: Vec<FileEntry>) -> LoadMessage {
        LoadMessage::Done(Ok(Listing {
            entries,
            free_space: None,
        }))
    }

    #[test]
    fn slow_folders_show_entries_while_loading() {
        use crate::entry::tests::file_entry;
        let (_temp, mut tab, ctx) = fixture();
        tab.go_up(&ctx);
        tab.restore = Restore::default();
        let (sender, receiver) = mpsc::channel();
        tab.pending = Some(receiver);
        sender
            .send(LoadMessage::Partial(vec![
                file_entry("z.txt", 1),
                file_entry("m.txt", 1),
            ]))
            .expect("send");
        tab.poll();
        // The new folder's first entries replace the old listing, sorted.
        assert_eq!(visible_names(&tab), ["m.txt", "z.txt"]);
        assert_eq!(tab.state(), &LoadState::Loading);
        // A selection made while loading survives the final listing.
        let z = tab.visible()[1];
        tab.select(z, SelectMode::Replace);
        sender
            .send(listing(vec![file_entry("a.txt", 1)]))
            .expect("send");
        tab.poll();
        assert_eq!(visible_names(&tab), ["a.txt", "m.txt", "z.txt"]);
        assert_eq!(tab.state(), &LoadState::Ready);
        assert_eq!(tab.cursor_entry().map(FileEntry::name), Some("z.txt"));
        assert_eq!(tab.stats().selected, 1);
    }

    #[test]
    fn refreshes_hold_partial_results_back() {
        use crate::entry::tests::file_entry;
        let (_temp, mut tab, ctx) = fixture();
        tab.refresh(&ctx);
        let (sender, receiver) = mpsc::channel();
        tab.pending = Some(receiver);
        sender
            .send(LoadMessage::Partial(vec![file_entry("new.txt", 1)]))
            .expect("send");
        tab.poll();
        // The old listing stays whole while the refresh is still reading.
        assert_eq!(visible_names(&tab), ["sub", "a.txt", "b.txt", "c.log"]);
        sender
            .send(listing(vec![file_entry("old.txt", 1)]))
            .expect("send");
        tab.poll();
        assert_eq!(visible_names(&tab), ["new.txt", "old.txt"]);
    }

    #[test]
    fn loads_sorted_with_cursor_on_first_row() {
        let (_temp, tab, _ctx) = fixture();
        assert_eq!(tab.state(), &LoadState::Ready);
        assert_eq!(visible_names(&tab), ["sub", "a.txt", "b.txt", "c.log"]);
        assert_eq!(tab.cursor_entry().map(FileEntry::name), Some("sub"));
    }

    #[test]
    fn filter_narrows_rows() {
        let (_temp, mut tab, _ctx) = fixture();
        tab.filter_mut().push_str("TXT");
        tab.rebuild_view();
        assert_eq!(visible_names(&tab), ["a.txt", "b.txt"]);
        assert_eq!(tab.stats().visible, 2);
    }

    #[test]
    fn range_and_toggle_selection() {
        let (temp, mut tab, _ctx) = fixture();
        tab.move_cursor(1, SelectMode::Replace);
        tab.move_cursor(2, SelectMode::Range);
        assert_eq!(tab.stats().selected, 3);
        let first = tab.visible()[1];
        tab.select(first, SelectMode::Toggle);
        assert_eq!(tab.stats().selected, 2);
        assert_eq!(
            tab.selected_paths(),
            [temp.path().join("b.txt"), temp.path().join("c.log")]
        );
    }

    #[test]
    fn select_all_and_prefix_jump() {
        let (_temp, mut tab, _ctx) = fixture();
        tab.select_all(true);
        assert_eq!(tab.stats().selected, 4);
        assert!(tab.jump_to_prefix("c"));
        assert_eq!(tab.stats().selected, 1);
        assert_eq!(tab.cursor_entry().map(FileEntry::name), Some("c.log"));
        assert!(!tab.jump_to_prefix("zzz"));
    }

    #[test]
    fn history_navigation_and_up() {
        let (temp, mut tab, ctx) = fixture();
        tab.navigate(temp.path().join("sub"), &ctx);
        wait_loaded(&mut tab);
        assert!(tab.can_go_back());

        tab.go_up(&ctx);
        wait_loaded(&mut tab);
        assert_eq!(tab.path(), temp.path());
        assert_eq!(tab.cursor_entry().map(FileEntry::name), Some("sub"));

        tab.go_back(&ctx);
        wait_loaded(&mut tab);
        assert_eq!(tab.path(), temp.path().join("sub"));
        assert!(tab.can_go_forward());
    }

    #[test]
    fn refresh_keeps_selection() {
        let (_temp, mut tab, ctx) = fixture();
        assert!(tab.jump_to_prefix("b"));
        tab.refresh(&ctx);
        wait_loaded(&mut tab);
        assert_eq!(tab.stats().selected, 1);
        assert_eq!(tab.cursor_entry().map(FileEntry::name), Some("b.txt"));
    }

    #[test]
    fn refresh_and_focus_targets_named_entry() {
        let (_temp, mut tab, ctx) = fixture();
        tab.refresh_and_focus("c.log", &ctx);
        wait_loaded(&mut tab);
        assert_eq!(tab.cursor_entry().map(FileEntry::name), Some("c.log"));
        assert_eq!(tab.stats().selected, 1);
    }

    #[test]
    fn apply_sizes_updates_folders_and_stats() {
        let (_temp, mut tab, _ctx) = fixture();
        assert!(tab.jump_to_prefix("sub"));
        tab.apply_sizes(&HashMap::from([(OsStr::new("sub"), 4096)]));
        assert_eq!(tab.cursor_entry().and_then(FileEntry::size), Some(4096));
        assert_eq!(tab.stats().selected_bytes, 4096);
    }

    #[test]
    fn listing_reports_free_space() {
        let (_temp, tab, _ctx) = fixture();
        assert!(tab.free_space().is_some_and(|bytes| bytes > 0));
    }

    #[test]
    fn rename_starts_on_cursor_and_filter_clears() {
        let (_temp, mut tab, _ctx) = fixture();
        assert!(tab.jump_to_prefix("b"));
        tab.start_rename();
        let rename = tab.take_rename().expect("rename started");
        assert_eq!(rename.original, OsString::from("b.txt"));
        assert_eq!(rename.text, "b.txt");

        assert!(!tab.clear_filter(), "nothing to clear");
        tab.filter_mut().push_str("txt");
        tab.rebuild_view();
        assert!(tab.clear_filter());
        assert_eq!(tab.stats().visible, 4);
    }

    #[test]
    fn resort_keeps_cursor_entry() {
        let (_temp, mut tab, _ctx) = fixture();
        assert!(tab.jump_to_prefix("a"));
        tab.set_sort(SortSpec::default().toggled(crate::sort::SortColumn::Name));
        assert_eq!(visible_names(&tab), ["sub", "c.log", "b.txt", "a.txt"]);
        assert_eq!(tab.cursor_entry().map(FileEntry::name), Some("a.txt"));
    }

    #[test]
    fn missing_folder_reports_failure() {
        let ctx = egui::Context::default();
        let mut tab = Tab::new(
            PathBuf::from("/definitely/not/here"),
            SortSpec::default(),
            true,
            &ctx,
        );
        wait_loaded(&mut tab);
        assert!(matches!(tab.state(), LoadState::Failed(_)));
    }

    #[test]
    fn restored_tabs_fall_back_to_nearest_existing_folder() {
        let (temp, _tab, ctx) = fixture();
        let gone = temp.path().join("sub").join("deleted").join("deeper");
        assert_eq!(nearest_folder(&gone), temp.path().join("sub"));
        assert_eq!(nearest_folder(temp.path()), temp.path());

        let pane = Pane::new(&[gone], 0, true, &ctx);
        assert_eq!(pane.tab().path(), temp.path().join("sub"));
    }

    #[test]
    fn tabs_move_within_and_between_panes() {
        let (temp, _tab, ctx) = fixture();
        let paths = [temp.path().to_path_buf(), temp.path().join("sub")];
        let mut pane = Pane::new(&paths, 0, true, &ctx);
        pane.move_tab(0, 2);
        assert_eq!(pane.tabs()[1].path(), temp.path());
        assert_eq!(pane.active_index(), 1, "the moved tab is activated");

        let moved = pane.take_tab(0).expect("two tabs, one can go");
        assert_eq!(moved.path(), temp.path().join("sub"));
        assert!(pane.take_tab(0).is_none(), "the last tab stays");

        let mut other = Pane::new(&[temp.path().to_path_buf()], 0, true, &ctx);
        other.insert_tab(0, moved);
        assert_eq!(other.tabs().len(), 2);
        assert_eq!(other.tab().path(), temp.path().join("sub"));
    }

    #[test]
    fn reveal_goes_to_the_folder_and_selects_the_item() {
        let (temp, mut tab, ctx) = fixture();
        fs::write(temp.path().join("sub").join("inner.txt"), b"x").expect("write");
        tab.reveal(&temp.path().join("sub").join("inner.txt"), &ctx);
        wait_loaded(&mut tab);
        assert_eq!(tab.path(), temp.path().join("sub"));
        assert_eq!(tab.cursor_entry().map(FileEntry::name), Some("inner.txt"));
        assert_eq!(tab.stats().selected, 1);
        assert!(tab.can_go_back(), "revealing records history");
    }

    #[test]
    fn pane_keeps_at_least_one_tab() {
        let (temp, _tab, ctx) = fixture();
        let mut pane = Pane::new(&[temp.path().to_path_buf()], 5, true, &ctx);
        assert_eq!(pane.active_index(), 0);
        pane.open_tab(temp.path().join("sub"), true, &ctx);
        assert_eq!(pane.active_index(), 1);
        pane.close_tab(1);
        pane.close_tab(0);
        assert_eq!(pane.tabs().len(), 1);
        pane.next_tab();
        assert_eq!(pane.active_index(), 0);
    }
}
