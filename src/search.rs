//! Searching for files: through Everything (Windows, when it is running) or with the
//! built-in parallel search, which works everywhere.
//!
//! Results arrive in batches on a background thread, so the UI stays responsive and
//! can show the first hits while a large tree is still being walked.

use std::fs::{self, DirEntry};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::SystemTime;

use rayon::iter::{IntoParallelRefIterator, ParallelIterator};

use crate::format::{format_size, format_time, path_label};

/// The most results one search keeps (more would only slow the UI down).
pub const MAX_RESULTS: usize = 10_000;

/// Where to search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    /// This folder and everything below it.
    Folder(PathBuf),
    /// Every drive (fast only with Everything's index).
    Everywhere,
}

/// Which search engine produced the results.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    /// The Everything index (Windows), answering in milliseconds.
    Everything,
    /// The app's own parallel walk of the file system.
    BuiltIn,
}

impl Engine {
    /// Display name.
    pub fn label(self) -> &'static str {
        match self {
            Self::Everything => "Everything",
            Self::BuiltIn => "built-in search",
        }
    }
}

/// One search result, with its display text formatted on the worker thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    path: PathBuf,
    name: Box<str>,
    folder: Box<str>,
    is_dir: bool,
    size_text: Box<str>,
    modified_text: Box<str>,
}

impl SearchHit {
    fn new(path: PathBuf, is_dir: bool, size: Option<u64>, modified: Option<SystemTime>) -> Self {
        Self {
            name: path_label(&path).into(),
            folder: path
                .parent()
                .map(|parent| parent.display().to_string())
                .unwrap_or_default()
                .into(),
            size_text: size
                .filter(|_| !is_dir)
                .map(format_size)
                .unwrap_or_default()
                .into(),
            modified_text: modified.map(format_time).unwrap_or_default().into(),
            path,
            is_dir,
        }
    }

    /// Full path of the item.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// File or folder name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The folder containing the item.
    pub fn folder(&self) -> &str {
        &self.folder
    }

    /// Whether the item is a folder.
    pub fn is_dir(&self) -> bool {
        self.is_dir
    }

    /// Formatted size (empty for folders).
    pub fn size_text(&self) -> &str {
        &self.size_text
    }

    /// Formatted modification time.
    pub fn modified_text(&self) -> &str {
        &self.modified_text
    }
}

/// Case-insensitive name matching for the built-in engine: `*` and `?` wildcards
/// match the whole name; otherwise every space-separated word must appear in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Matcher {
    /// All of these lower-case words appear in the name.
    Words(Vec<String>),
    /// The whole lower-case name matches this wildcard pattern.
    Wildcard(Vec<char>),
}

impl Matcher {
    /// Build a matcher from what the user typed.
    ///
    /// # Arguments
    ///
    /// * `pattern` - Words, or a wildcard pattern such as `*.rs` or `report-??.pdf`.
    pub fn new(pattern: &str) -> Self {
        let lower = pattern.trim().to_lowercase();
        if lower.contains(['*', '?']) {
            Self::Wildcard(lower.chars().collect())
        } else {
            Self::Words(lower.split_whitespace().map(str::to_owned).collect())
        }
    }

    /// Whether `name` matches.
    ///
    /// # Arguments
    ///
    /// * `name` - A file or folder name.
    pub fn matches(&self, name: &str) -> bool {
        let name = name.to_lowercase();
        match self {
            Self::Words(words) => !words.is_empty() && words.iter().all(|word| name.contains(word)),
            Self::Wildcard(pattern) => wildcard_matches(pattern, &name.chars().collect::<Vec<_>>()),
        }
    }
}

/// Iterative wildcard matching (`*` = any run, `?` = any one character), linear in
/// practice: on a mismatch it backtracks only to the most recent `*`.
fn wildcard_matches(pattern: &[char], text: &[char]) -> bool {
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        match pattern.get(p) {
            Some('*') => {
                star = Some((p, t));
                p += 1;
            }
            Some(&c) if c == '?' || c == text[t] => {
                p += 1;
                t += 1;
            }
            _ => match star {
                // Let the last `*` swallow one more character and retry.
                Some((star_p, star_t)) => {
                    p = star_p + 1;
                    t = star_t + 1;
                    star = Some((star_p, star_t + 1));
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}

/// A running (or finished) search.
#[derive(Debug)]
pub struct Search {
    engine: Engine,
    results: Vec<SearchHit>,
    batches: Option<Receiver<Vec<SearchHit>>>,
    cancelled: Arc<AtomicBool>,
}

impl Search {
    /// Start searching on a background thread, using Everything when it answers.
    ///
    /// # Arguments
    ///
    /// * `pattern` - What to look for.
    /// * `scope` - Where to look.
    /// * `ctx` - egui context, woken as results arrive.
    pub fn start(pattern: &str, scope: Scope, ctx: &egui::Context) -> Self {
        let (sender, batches) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let engine = if everything::search(pattern, &scope, &sender).is_ok() {
            Engine::Everything
        } else {
            let pattern = pattern.to_owned();
            let worker_cancelled = Arc::clone(&cancelled);
            let ctx = ctx.clone();
            thread::spawn(move || {
                built_in_search(&Matcher::new(&pattern), &scope, &sender, &worker_cancelled);
                ctx.request_repaint();
            });
            Engine::BuiltIn
        };
        Self {
            engine,
            results: Vec::new(),
            batches: Some(batches),
            cancelled,
        }
    }

    /// Collect results that arrived since the last call. Call once per frame.
    pub fn poll(&mut self) {
        let Some(batches) = &self.batches else {
            return;
        };
        loop {
            match batches.try_recv() {
                Ok(batch) => self.results.extend(batch),
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.batches = None;
                    return;
                }
            }
        }
    }

    /// The engine in use.
    pub fn engine(&self) -> Engine {
        self.engine
    }

    /// Results so far.
    pub fn results(&self) -> &[SearchHit] {
        &self.results
    }

    /// Whether more results may still arrive.
    pub fn is_running(&self) -> bool {
        self.batches.is_some()
    }

    /// Whether the result limit was reached (there may be more matches).
    pub fn is_truncated(&self) -> bool {
        self.results.len() >= MAX_RESULTS
    }

    /// Stop a running search.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

impl Drop for Search {
    fn drop(&mut self) {
        // A replaced or closed search stops its worker instead of walking on.
        self.cancel();
    }
}

/// The folders the built-in engine walks for `scope`.
fn roots(scope: &Scope) -> Vec<PathBuf> {
    match scope {
        Scope::Folder(folder) => vec![folder.clone()],
        Scope::Everywhere => crate::sidebar::discover_roots(),
    }
}

/// The built-in engine: walk `scope` in parallel, sending matching items in one batch
/// per folder, until done, cancelled, or [`MAX_RESULTS`] are found.
///
/// # Arguments
///
/// * `matcher` - Which names match.
/// * `scope` - Where to search.
/// * `sender` - Receives batches of hits.
/// * `cancelled` - Checked before each folder; set it to stop early.
pub fn built_in_search(
    matcher: &Matcher,
    scope: &Scope,
    sender: &Sender<Vec<SearchHit>>,
    cancelled: &AtomicBool,
) {
    let found = AtomicUsize::new(0);
    let walk = Walk {
        matcher,
        sender,
        cancelled,
        found: &found,
    };
    roots(scope).par_iter().for_each(|root| walk.folder(root));
}

/// Shared state of one built-in search walk.
struct Walk<'a> {
    matcher: &'a Matcher,
    sender: &'a Sender<Vec<SearchHit>>,
    cancelled: &'a AtomicBool,
    found: &'a AtomicUsize,
}

impl Walk<'_> {
    fn should_stop(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed) || self.found.load(Ordering::Relaxed) >= MAX_RESULTS
    }

    /// Search one folder, then its sub-folders in parallel. Links are not followed.
    fn folder(&self, dir: &Path) {
        if self.should_stop() {
            return;
        }
        let Ok(read) = fs::read_dir(dir) else {
            return;
        };
        let children: Vec<DirEntry> = read.filter_map(Result::ok).collect();
        let hits: Vec<SearchHit> = children
            .iter()
            .filter(|child| self.matcher.matches(&child.file_name().to_string_lossy()))
            .map(|child| {
                let metadata = child.metadata().ok();
                SearchHit::new(
                    child.path(),
                    child.file_type().is_ok_and(|kind| kind.is_dir()),
                    metadata.as_ref().map(fs::Metadata::len),
                    metadata.and_then(|metadata| metadata.modified().ok()),
                )
            })
            .collect();
        if !hits.is_empty() {
            let room =
                MAX_RESULTS.saturating_sub(self.found.fetch_add(hits.len(), Ordering::Relaxed));
            // The receiver is gone only if the search was dropped; stop quietly then.
            let _ = self.sender.send(hits.into_iter().take(room).collect());
        }
        children
            .par_iter()
            .filter(|child| child.file_type().is_ok_and(|kind| kind.is_dir()))
            .for_each(|child| self.folder(&child.path()));
    }
}

/// Relative difference beyond which an indexed folder size counts as wrong. Smaller
/// gaps are normal for folders that change while being measured (e.g. AppData).
const INDEX_TOLERANCE: f64 = 0.005;

/// Whether an indexed folder size is noticeably different from the measured one,
/// meaning the index is out of date (more than half a percent apart).
///
/// # Arguments
///
/// * `indexed` - Size from Everything's index, in bytes.
/// * `measured` - Size from walking the folder, in bytes.
pub fn index_size_is_off(indexed: u64, measured: u64) -> bool {
    indexed.abs_diff(measured) as f64 > measured.max(1) as f64 * INDEX_TOLERANCE
}

/// Folder sizes from Everything's index, when Everything has "Index folder size" on.
///
/// # Arguments
///
/// * `folder` - The folder whose sub-folders are measured.
///
/// # Returns
///
/// `(path, bytes)` for every sub-folder, or `None` if Everything cannot answer (not
/// running, not installed, folder sizes not indexed, or not Windows).
pub fn indexed_folder_sizes(folder: &Path) -> Option<Vec<(PathBuf, u64)>> {
    everything::folder_sizes(folder)
}

/// Bindings to the Everything SDK (`Everything64.dll`), loaded at run time.
#[cfg(windows)]
mod everything {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::{Path, PathBuf};
    use std::sync::mpsc::Sender;
    use std::sync::{Mutex, OnceLock, PoisonError};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use libloading::Library;
    use rayon::iter::{IntoParallelIterator, ParallelIterator};

    use super::{MAX_RESULTS, Scope, SearchHit};

    /// Request the full path, size and modification date of each result.
    const REQUEST_FULL_PATH_SIZE_DATE: u32 = 0x4 | 0x10 | 0x40;
    /// `EVERYTHING_REQUEST_SIZE`, to check whether sizes were actually returned.
    const REQUEST_SIZE: u32 = 0x10;
    /// `EVERYTHING_SORT_PATH_ASCENDING`.
    const SORT_PATH_ASCENDING: u32 = 3;
    /// Longest path Windows supports, in UTF-16 units (plus the terminator).
    const MAX_PATH_WIDE: usize = 32_768;

    /// Why Everything could not answer.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Unavailable {
        /// The SDK DLL could not be loaded.
        NoLibrary,
        /// The query failed, usually because Everything is not running.
        QueryFailed,
    }

    // The SDK's functions, with the exact signatures from `Everything.h`
    // (`EVERYTHINGAPI` is `__stdcall`, which Rust spells `extern "system"`).
    type SetSearchW = unsafe extern "system" fn(*const u16);
    type SetDword = unsafe extern "system" fn(u32);
    type QueryW = unsafe extern "system" fn(i32) -> i32;
    type GetDword = unsafe extern "system" fn() -> u32;
    type GetPath = unsafe extern "system" fn(u32, *mut u16, u32) -> u32;
    type GetSize = unsafe extern "system" fn(u32, *mut i64) -> i32;
    type GetFiletime = unsafe extern "system" fn(u32, *mut u64) -> i32;
    type IsFolder = unsafe extern "system" fn(u32) -> i32;

    /// The loaded DLL and its functions.
    struct Api {
        set_search: SetSearchW,
        set_max: SetDword,
        set_request_flags: SetDword,
        set_sort: SetDword,
        query: QueryW,
        num_results: GetDword,
        result_request_flags: GetDword,
        full_path: GetPath,
        size: GetSize,
        date_modified: GetFiletime,
        is_folder: IsFolder,
        /// Kept alive (never unloaded) so the function pointers above stay valid.
        _library: Library,
    }

    impl Api {
        /// Load the DLL from next to the executable (where release packages put it),
        /// or in debug builds from the repository's `vendor` folder.
        fn load() -> Option<Self> {
            let path = crate::bundled::library_path("Everything64.dll", "everything")?;
            // SAFETY: the file is the voidtools Everything SDK DLL (MIT licensed,
            // Authenticode-signed; SHA-256 in vendor/everything/LICENSE.txt). Loading it
            // runs only its standard DLL initialisation.
            let library = unsafe { Library::new(&path) }.ok()?;
            // SAFETY: each symbol is read with the exact signature from `Everything.h`,
            // and dereferenced into a plain function pointer that stays valid because
            // the library is stored alongside it and never unloaded.
            unsafe {
                Some(Self {
                    set_search: *library.get(b"Everything_SetSearchW").ok()?,
                    set_max: *library.get(b"Everything_SetMax").ok()?,
                    set_request_flags: *library.get(b"Everything_SetRequestFlags").ok()?,
                    set_sort: *library.get(b"Everything_SetSort").ok()?,
                    query: *library.get(b"Everything_QueryW").ok()?,
                    num_results: *library.get(b"Everything_GetNumResults").ok()?,
                    result_request_flags: *library
                        .get(b"Everything_GetResultListRequestFlags")
                        .ok()?,
                    full_path: *library.get(b"Everything_GetResultFullPathNameW").ok()?,
                    size: *library.get(b"Everything_GetResultSize").ok()?,
                    date_modified: *library.get(b"Everything_GetResultDateModified").ok()?,
                    is_folder: *library.get(b"Everything_IsFolderResult").ok()?,
                    _library: library,
                })
            }
        }
    }

    /// The SDK keeps the current query in global state, so every use goes through
    /// this one lock; it is loaded the first time a search needs it.
    fn api() -> Option<&'static Mutex<Api>> {
        static API: OnceLock<Option<Mutex<Api>>> = OnceLock::new();
        API.get_or_init(|| Api::load().map(Mutex::new)).as_ref()
    }

    /// One finished query's results, read while holding the lock.
    struct Row {
        path: PathBuf,
        is_dir: bool,
        size: Option<u64>,
        modified: Option<SystemTime>,
    }

    /// Run `search_string` and read every result. Holds the lock for the whole query.
    fn run(search_string: &str, max: usize) -> Result<(Vec<Row>, u32), Unavailable> {
        let api = api().ok_or(Unavailable::NoLibrary)?;
        let api = api.lock().unwrap_or_else(PoisonError::into_inner);
        // UTF-16 with a terminating NUL, as the Win32 "W" functions expect.
        let wide: Vec<u16> = std::ffi::OsStr::new(search_string)
            .encode_wide()
            .chain([0])
            .collect();
        let mut buffer = vec![0_u16; MAX_PATH_WIDE];
        // SAFETY: the pointers passed are valid for the duration of each call
        // (`wide` is NUL-terminated; `buffer` holds MAX_PATH_WIDE units, the length
        // passed), and the lock above serialises access to the SDK's global state.
        unsafe {
            (api.set_search)(wide.as_ptr());
            (api.set_max)(u32::try_from(max).unwrap_or(u32::MAX));
            (api.set_request_flags)(REQUEST_FULL_PATH_SIZE_DATE);
            (api.set_sort)(SORT_PATH_ASCENDING);
            if (api.query)(1) == 0 {
                return Err(Unavailable::QueryFailed);
            }
            let flags = (api.result_request_flags)();
            let count = (api.num_results)();
            let rows = (0..count)
                .map(|index| {
                    let length = (api.full_path)(index, buffer.as_mut_ptr(), MAX_PATH_WIDE as u32);
                    let path = PathBuf::from(OsString::from_wide(&buffer[..length as usize]));
                    let mut size = 0_i64;
                    let mut filetime = 0_u64;
                    Row {
                        path,
                        is_dir: (api.is_folder)(index) != 0,
                        size: ((api.size)(index, &mut size) != 0)
                            .then(|| u64::try_from(size).unwrap_or(0)),
                        modified: ((api.date_modified)(index, &mut filetime) != 0)
                            .then(|| filetime_to_system_time(filetime))
                            .flatten(),
                    }
                })
                .collect();
            Ok((rows, flags))
        }
    }

    /// Windows FILETIME (100 ns ticks since 1601) to `SystemTime`.
    fn filetime_to_system_time(ticks: u64) -> Option<SystemTime> {
        /// Seconds between 1601-01-01 and 1970-01-01.
        const EPOCH_DIFFERENCE_SECS: u64 = 11_644_473_600;
        let since_1601 = Duration::from_nanos(ticks.checked_mul(100)?);
        UNIX_EPOCH.checked_add(since_1601.checked_sub(Duration::from_secs(EPOCH_DIFFERENCE_SECS))?)
    }

    /// Search with Everything and send all results as one batch.
    pub fn search(
        pattern: &str,
        scope: &Scope,
        sender: &Sender<Vec<SearchHit>>,
    ) -> Result<(), Unavailable> {
        // A quoted path ending in a backslash restricts Everything to that folder.
        let search_string = match scope {
            Scope::Folder(folder) => format!("\"{}\\\" {pattern}", folder.display()),
            Scope::Everywhere => pattern.to_owned(),
        };
        let (rows, _) = run(&search_string, MAX_RESULTS)?;
        // An out-of-date index can list files that were deleted since; check each hit
        // still exists (in parallel: one cheap metadata call per result).
        let hits = rows
            .into_par_iter()
            .filter(|row| std::fs::symlink_metadata(&row.path).is_ok())
            .map(|row| SearchHit::new(row.path, row.is_dir, row.size, row.modified))
            .collect();
        // The receiver is held by the caller, which is still running.
        let _ = sender.send(hits);
        Ok(())
    }

    /// Sizes of `folder`'s sub-folders from the index (see `indexed_folder_sizes`).
    pub fn folder_sizes(folder: &Path) -> Option<Vec<(PathBuf, u64)>> {
        let search_string = format!("folder: parent:\"{}\"", folder.display());
        let (rows, flags) = run(&search_string, usize::MAX).ok()?;
        // Without "Index folder size", Everything either omits folder sizes or reports
        // every folder as 0 bytes. All-zero is treated as "not indexed": genuinely empty
        // folders are then simply measured directly, which costs next to nothing.
        let unindexed = rows.iter().all(|row| row.size.is_none_or(|size| size == 0));
        if flags & REQUEST_SIZE == 0 || rows.iter().any(|row| row.size.is_none()) || unindexed {
            return None;
        }
        Some(
            rows.into_iter()
                .map(|row| (row.path, row.size.unwrap_or(0)))
                .collect(),
        )
    }
}

/// Everything is Windows-only: elsewhere it is never available.
#[cfg(not(windows))]
mod everything {
    use std::path::{Path, PathBuf};
    use std::sync::mpsc::Sender;

    use super::{Scope, SearchHit};

    /// Why Everything could not answer.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Unavailable {
        /// Not a Windows system.
        NotWindows,
    }

    pub fn search(
        _pattern: &str,
        _scope: &Scope,
        _sender: &Sender<Vec<SearchHit>>,
    ) -> Result<(), Unavailable> {
        Err(Unavailable::NotWindows)
    }

    pub fn folder_sizes(_folder: &Path) -> Option<Vec<(PathBuf, u64)>> {
        None
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn index_sizes_within_half_a_percent_are_fine() {
        assert!(!index_size_is_off(1_000_000, 1_000_000));
        assert!(
            !index_size_is_off(1_004_000, 1_000_000),
            "0.4% is live churn"
        );
        assert!(
            index_size_is_off(1_250_000, 1_000_000),
            "25% is a stale index"
        );
        assert!(
            index_size_is_off(1, 0),
            "a stale size for an empty folder is off"
        );
    }

    #[test]
    fn words_must_all_appear() {
        let matcher = Matcher::new("Report 2026");
        assert!(matcher.matches("annual-REPORT-2026.pdf"));
        assert!(!matcher.matches("report-2025.pdf"));
        assert!(
            !Matcher::new("   ").matches("anything"),
            "an empty query matches nothing"
        );
    }

    #[test]
    fn wildcards_match_the_whole_name() {
        let rust = Matcher::new("*.RS");
        assert!(rust.matches("main.rs"));
        assert!(!rust.matches("main.rs.bak"));
        let numbered = Matcher::new("img_??.jpg");
        assert!(numbered.matches("IMG_07.jpg"));
        assert!(!numbered.matches("img_7.jpg"));
        assert!(Matcher::new("a*b*c").matches("aXXbYYc"));
        assert!(!Matcher::new("a*b*c").matches("aXXcYYb"));
    }

    fn fixture() -> tempfile::TempDir {
        let temp = tempfile::tempdir().expect("create temp dir");
        let deep = temp.path().join("one").join("two");
        fs::create_dir_all(&deep).expect("create folders");
        fs::write(temp.path().join("top-match.txt"), b"x").expect("write");
        fs::write(deep.join("deep-match.txt"), b"xyz").expect("write");
        fs::write(deep.join("other.log"), b"").expect("write");
        temp
    }

    #[test]
    fn built_in_search_finds_nested_matches() {
        let temp = fixture();
        let (sender, receiver) = mpsc::channel();
        let scope = Scope::Folder(temp.path().to_path_buf());
        built_in_search(
            &Matcher::new("match"),
            &scope,
            &sender,
            &AtomicBool::new(false),
        );
        drop(sender);
        let mut names: Vec<String> = receiver
            .iter()
            .flatten()
            .map(|hit| hit.name().to_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["deep-match.txt", "top-match.txt"]);
    }

    #[test]
    fn cancelled_search_stops() {
        let temp = fixture();
        let (sender, receiver) = mpsc::channel();
        let scope = Scope::Folder(temp.path().to_path_buf());
        built_in_search(
            &Matcher::new("match"),
            &scope,
            &sender,
            &AtomicBool::new(true),
        );
        drop(sender);
        assert_eq!(receiver.iter().flatten().count(), 0);
    }

    #[test]
    fn search_runs_in_the_background() {
        let temp = fixture();
        let ctx = egui::Context::default();
        let scope = Scope::Folder(temp.path().to_path_buf());
        let mut search = Search::start("deep-match", scope, &ctx);
        let deadline = Instant::now() + Duration::from_secs(10);
        // Everything indexes new files within moments; the built-in walk is immediate.
        while search.results().is_empty() && Instant::now() < deadline {
            if !search.is_running() {
                // Everything may not have indexed the brand-new file yet: retry.
                search =
                    Search::start("deep-match", Scope::Folder(temp.path().to_path_buf()), &ctx);
            }
            thread::sleep(Duration::from_millis(50));
            search.poll();
        }
        let hit = search.results().first().expect("the nested file is found");
        assert_eq!(hit.name(), "deep-match.txt");
        assert_eq!(hit.size_text(), "3 B");
        assert!(hit.path().ends_with("one/two/deep-match.txt"));
    }
}
