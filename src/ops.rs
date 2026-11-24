//! File operations: copy, move, delete, rename, new folder and folder sizes.
//!
//! Long-running work (copy/move/delete) runs on a background thread so the UI stays
//! responsive; inside that thread, folder trees are processed in parallel with rayon.

use std::ffi::OsString;
use std::fs::{self, DirEntry};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use rayon::iter::{IntoParallelRefIterator, ParallelIterator};
use serde::{Deserialize, Serialize};

use crate::error::{FsError, FsResult};

/// What to do when a copy or move target already exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ConflictPolicy {
    /// Leave the existing item alone and skip the source.
    Skip,
    /// Replace existing files (folders are merged).
    Overwrite,
    /// Keep both by giving the new item a numbered name, e.g. `report (2).txt`.
    #[default]
    KeepBoth,
}

impl ConflictPolicy {
    /// Every policy, in display order.
    pub const ALL: [Self; 3] = [Self::KeepBoth, Self::Overwrite, Self::Skip];

    /// Human-readable label for menus.
    pub fn label(self) -> &'static str {
        match self {
            Self::Skip => "Skip existing",
            Self::Overwrite => "Overwrite existing",
            Self::KeepBoth => "Keep both (rename)",
        }
    }
}

/// Copy or move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferKind {
    /// Duplicate the sources at the destination.
    Copy,
    /// Relocate the sources to the destination.
    Move,
}

impl TransferKind {
    /// The verb shown in dialogs, e.g. "Copy".
    pub fn verb(self) -> &'static str {
        match self {
            Self::Copy => "Copy",
            Self::Move => "Move",
        }
    }
}

/// A long-running operation to execute in the background.
#[derive(Debug, Clone, PartialEq)]
pub enum Operation {
    /// Copy or move `sources` into the `destination` folder.
    Transfer {
        /// Copy or move.
        kind: TransferKind,
        /// Items to transfer.
        sources: Vec<PathBuf>,
        /// Folder that receives the items.
        destination: PathBuf,
        /// How to resolve name collisions.
        policy: ConflictPolicy,
    },
    /// Delete `sources`, either to the recycle bin/trash or permanently.
    Delete {
        /// Items to delete.
        sources: Vec<PathBuf>,
        /// `true` skips the trash and removes the data for good.
        permanent: bool,
    },
}

impl Operation {
    /// A short description such as "Copying 3 item(s)".
    pub fn label(&self) -> String {
        match self {
            Self::Transfer { kind, sources, .. } => {
                let verb = match kind {
                    TransferKind::Copy => "Copying",
                    TransferKind::Move => "Moving",
                };
                format!("{verb} {} item(s)", sources.len())
            }
            Self::Delete { sources, permanent } => {
                let verb = if *permanent { "Deleting" } else { "Trashing" };
                format!("{verb} {} item(s)", sources.len())
            }
        }
    }

    /// Run the operation on the current thread, recording progress and errors in `shared`.
    fn run(&self, shared: &Shared) {
        match self {
            Self::Transfer {
                kind,
                sources,
                destination,
                policy,
            } => transfer(sources, destination, *kind, *policy, shared),
            Self::Delete { sources, permanent } => delete(sources, *permanent, shared),
        }
    }
}

/// Byte-level progress shared between the worker and the UI via lock-free atomics.
#[derive(Debug, Default)]
struct Progress {
    bytes_done: AtomicU64,
    bytes_total: AtomicU64,
}

impl Progress {
    fn add_done(&self, bytes: u64) {
        // `Relaxed` is enough: the UI only needs an approximate, eventually-correct value.
        self.bytes_done.fetch_add(bytes, Ordering::Relaxed);
    }
}

/// State shared between a worker thread and its [`OpHandle`].
#[derive(Debug, Default)]
struct Shared {
    progress: Progress,
    cancelled: AtomicBool,
    errors: Mutex<Vec<FsError>>,
}

impl Shared {
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    fn push_error(&self, error: FsError) {
        // A poisoned mutex only means another thread panicked mid-push; the Vec is still usable.
        self.errors
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(error);
    }

    fn error_count(&self) -> usize {
        self.errors
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    fn take_errors(&self) -> Vec<FsError> {
        std::mem::take(&mut *self.errors.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

/// The outcome of a finished background operation.
#[derive(Debug)]
pub struct OpReport {
    /// Description of the operation, from [`Operation::label`].
    pub label: String,
    /// Every error encountered; the operation continues past individual failures.
    pub errors: Vec<FsError>,
    /// Whether the user cancelled before completion.
    pub cancelled: bool,
}

/// A handle to an operation running on a background thread.
#[derive(Debug)]
pub struct OpHandle {
    label: String,
    shared: Arc<Shared>,
    done: Receiver<OpReport>,
}

impl OpHandle {
    /// Start `operation` on a new thread.
    ///
    /// # Arguments
    ///
    /// * `operation` - What to do.
    /// * `notify` - Called from the worker when it finishes (e.g. to repaint the UI).
    ///
    /// # Returns
    ///
    /// A handle for polling progress, cancelling and collecting the report.
    pub fn spawn(operation: Operation, notify: impl Fn() + Send + 'static) -> Self {
        let shared = Arc::new(Shared::default());
        let (sender, done) = mpsc::channel();
        let label = operation.label();
        // `Arc::clone` bumps a reference count; both threads then share one `Shared`.
        let worker_shared = Arc::clone(&shared);
        let worker_label = label.clone();
        // `move` transfers ownership of the captured values into the new thread.
        thread::spawn(move || {
            operation.run(&worker_shared);
            let report = OpReport {
                label: worker_label,
                errors: worker_shared.take_errors(),
                cancelled: worker_shared.is_cancelled(),
            };
            // Sending only fails if the UI dropped the handle, in which case nobody cares.
            let _ = sender.send(report);
            notify();
        });
        Self {
            label,
            shared,
            done,
        }
    }

    /// Description of the running operation.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Completed fraction in `0.0..=1.0`, by bytes.
    pub fn fraction(&self) -> f32 {
        let progress = &self.shared.progress;
        let total = progress.bytes_total.load(Ordering::Relaxed);
        if total == 0 {
            return 0.0;
        }
        (progress.bytes_done.load(Ordering::Relaxed) as f64 / total as f64).min(1.0) as f32
    }

    /// Ask the worker to stop as soon as possible.
    pub fn cancel(&self) {
        self.shared.cancelled.store(true, Ordering::Relaxed);
    }

    /// Return the report if the operation has finished, without blocking.
    pub fn try_finish(&self) -> Option<OpReport> {
        self.done.try_recv().ok()
    }
}

/// Total size and file count of a file or folder tree.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TreeTotals {
    /// Sum of file sizes in bytes.
    pub bytes: u64,
    /// Number of files.
    pub files: u64,
}

impl std::ops::Add for TreeTotals {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        Self {
            bytes: self.bytes + other.bytes,
            files: self.files + other.files,
        }
    }
}

/// Measure a file or folder tree, walking sub-folders in parallel.
///
/// Symlinks are not followed, so link cycles cannot cause infinite recursion.
/// Unreadable folders count as empty.
///
/// # Arguments
///
/// * `path` - File or folder to measure.
///
/// # Returns
///
/// The total bytes and file count.
pub fn tree_totals(path: &Path) -> TreeTotals {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => folder_totals(path),
        Ok(metadata) => TreeTotals {
            bytes: metadata.len(),
            files: 1,
        },
        Err(_) => TreeTotals::default(),
    }
}

/// Measure a folder's contents using only what the directory scan already returned.
///
/// `DirEntry::file_type` never needs an extra system call, and on Windows
/// `DirEntry::metadata` is free too, so there is no separate per-file lookup.
/// Neither follows symlinks, so a link is counted as a file and never walked into.
fn folder_totals(dir: &Path) -> TreeTotals {
    read_children(dir)
        .unwrap_or_default()
        .par_iter()
        .map(|child| match child.file_type() {
            Ok(file_type) if file_type.is_dir() => folder_totals(&child.path()),
            Ok(_) => TreeTotals {
                bytes: child.metadata().map_or(0, |metadata| metadata.len()),
                files: 1,
            },
            Err(_) => TreeTotals::default(),
        })
        .reduce(TreeTotals::default, |a, b| a + b)
}

/// Collect a folder's children so they can be processed in parallel.
fn read_children(dir: &Path) -> FsResult<Vec<DirEntry>> {
    Ok(fs::read_dir(dir)
        .map_err(FsError::io("read directory", dir))?
        .filter_map(Result::ok)
        .collect())
}

/// Find an unused sibling name such as `report (2).txt` or `folder (3)`.
///
/// # Arguments
///
/// * `path` - The desired path, which already exists.
///
/// # Returns
///
/// The first numbered variant that does not exist.
pub fn unique_path(path: &Path) -> PathBuf {
    let is_dir = path.is_dir();
    let (stem, extension) = if is_dir {
        (path.file_name().unwrap_or_default(), None)
    } else {
        (path.file_stem().unwrap_or_default(), path.extension())
    };
    (2_u64..)
        .map(|number| {
            let mut name = OsString::from(stem);
            name.push(format!(" ({number})"));
            if let Some(extension) = extension {
                name.push(".");
                name.push(extension);
            }
            path.with_file_name(name)
        })
        .find(|candidate| fs::symlink_metadata(candidate).is_err())
        .expect("an unbounded counter always yields an unused name")
}

/// Decide where `source` should land in `destination`, or `None` to skip it.
fn resolve_target(source: &Path, destination: &Path, policy: ConflictPolicy) -> Option<PathBuf> {
    let target = destination.join(source.file_name()?);
    if fs::symlink_metadata(&target).is_err() {
        return Some(target);
    }
    match policy {
        ConflictPolicy::Skip => None,
        // Overwriting an item with itself would destroy it, so treat that as a skip.
        ConflictPolicy::Overwrite => (target != source).then_some(target),
        ConflictPolicy::KeepBoth => Some(unique_path(&target)),
    }
}

/// Copy or move every source into `destination`.
fn transfer(
    sources: &[PathBuf],
    destination: &Path,
    kind: TransferKind,
    policy: ConflictPolicy,
    shared: &Shared,
) {
    let totals: Vec<TreeTotals> = sources.par_iter().map(|path| tree_totals(path)).collect();
    let grand_total = totals.iter().fold(TreeTotals::default(), |a, &b| a + b);
    shared
        .progress
        .bytes_total
        .store(grand_total.bytes, Ordering::Relaxed);

    // `zip` walks two iterators in lock-step, like Python's `zip`.
    for (source, source_totals) in sources.iter().zip(totals) {
        if shared.is_cancelled() {
            return;
        }
        // A destination can only lie inside a source when that source is a folder.
        if destination.starts_with(source) {
            shared.push_error(FsError::IntoItself(source.clone()));
            continue;
        }
        let Some(target) = resolve_target(source, destination, policy) else {
            shared.progress.add_done(source_totals.bytes);
            continue;
        };
        match kind {
            TransferKind::Copy => copy_tree(source, &target, shared),
            TransferKind::Move => move_item(source, &target, source_totals, shared),
        }
    }
}

/// Recursively copy `source` to `target`, copying folder contents in parallel.
fn copy_tree(source: &Path, target: &Path, shared: &Shared) {
    if shared.is_cancelled() {
        return;
    }
    let metadata = match fs::symlink_metadata(source) {
        Ok(metadata) => metadata,
        Err(error) => return shared.push_error(FsError::io("read", source)(error)),
    };
    if metadata.is_symlink() {
        if let Err(error) = copy_symlink(source, target) {
            shared.push_error(error);
        }
        return;
    }
    if !metadata.is_dir() {
        // `fs::copy` uses the fastest OS primitive (CopyFileEx / copy_file_range).
        match fs::copy(source, target) {
            Ok(bytes) => shared.progress.add_done(bytes),
            Err(error) => shared.push_error(FsError::io("copy", source)(error)),
        }
        return;
    }
    if let Err(error) = fs::create_dir_all(target) {
        return shared.push_error(FsError::io("create folder", target)(error));
    }
    match read_children(source) {
        Ok(children) => children.par_iter().for_each(|child| {
            copy_tree(&child.path(), &target.join(child.file_name()), shared);
        }),
        Err(error) => shared.push_error(error),
    }
}

/// Recreate the symbolic link `source` at `target`, pointing at the same place.
///
/// Links are copied as links (like `cp -P`), never followed, so a link to a folder
/// cannot pull a whole other tree into the copy or loop forever. An existing
/// non-folder `target` is replaced, matching how `fs::copy` overwrites files.
fn copy_symlink(source: &Path, target: &Path) -> FsResult<()> {
    let link_target = fs::read_link(source).map_err(FsError::io("read link", source))?;
    if fs::symlink_metadata(target).is_ok_and(|metadata| !metadata.is_dir()) {
        remove_item(target).map_err(FsError::io("replace", target))?;
    }
    create_symlink(source, &link_target, target).map_err(|error| {
        if is_privilege_error(&error) {
            FsError::SymlinkPrivilege(target.to_path_buf())
        } else {
            FsError::io("create link", target)(error)
        }
    })
}

/// Create a symlink at `link` pointing to `link_target` (Unix: one kind of link).
#[cfg(unix)]
fn create_symlink(_source: &Path, link_target: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(link_target, link)
}

/// Create a symlink at `link` pointing to `link_target`. Windows has separate file
/// and folder links, so mirror the kind of the `source` link being copied.
#[cfg(windows)]
fn create_symlink(source: &Path, link_target: &Path, link: &Path) -> io::Result<()> {
    if is_folder_link(&fs::symlink_metadata(source)?.file_type()) {
        std::os::windows::fs::symlink_dir(link_target, link)
    } else {
        std::os::windows::fs::symlink_file(link_target, link)
    }
}

/// Whether an error means Windows refused to create a link for lack of privilege.
fn is_privilege_error(error: &io::Error) -> bool {
    /// `ERROR_PRIVILEGE_NOT_HELD`: links need Developer Mode or admin rights.
    const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;
    cfg!(windows) && error.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD)
}

/// Whether `file_type` is a Windows folder link (removed with `remove_dir`).
#[cfg(windows)]
fn is_folder_link(file_type: &fs::FileType) -> bool {
    // Trait import: adds `is_symlink_dir` to `FileType` on Windows.
    use std::os::windows::fs::FileTypeExt;
    file_type.is_symlink_dir()
}

/// Unix has a single kind of link, always removed with `remove_file`.
#[cfg(unix)]
fn is_folder_link(_file_type: &fs::FileType) -> bool {
    false
}

/// Move `source` to `target`: an instant rename when possible, otherwise copy + delete
/// (needed across drives / file systems, or when merging into an existing folder).
fn move_item(source: &Path, target: &Path, totals: TreeTotals, shared: &Shared) {
    if source == target {
        return shared.progress.add_done(totals.bytes);
    }
    if fs::rename(source, target).is_ok() {
        return shared.progress.add_done(totals.bytes);
    }
    let errors_before = shared.error_count();
    copy_tree(source, target, shared);
    if shared.is_cancelled() || shared.error_count() != errors_before {
        // Keep the source intact if anything went wrong, so no data is lost.
        return;
    }
    if let Err(error) = remove_item(source) {
        shared.push_error(FsError::io("remove", source)(error));
    }
}

/// Delete a file, a link, or a whole folder tree permanently.
///
/// Links are removed themselves; what they point to is never touched.
fn remove_item(path: &Path) -> io::Result<()> {
    let file_type = fs::symlink_metadata(path)?.file_type();
    if file_type.is_dir() {
        fs::remove_dir_all(path)
    } else if is_folder_link(&file_type) {
        fs::remove_dir(path)
    } else {
        fs::remove_file(path)
    }
}

/// Delete `sources`, to the trash or permanently.
fn delete(sources: &[PathBuf], permanent: bool, shared: &Shared) {
    let count = sources.len() as u64;
    shared.progress.bytes_total.store(count, Ordering::Relaxed);
    if !permanent {
        if let Err(error) = trash::delete_all(sources) {
            shared.push_error(error.into());
        }
        return shared.progress.add_done(count);
    }
    sources.par_iter().for_each(|path| {
        if !shared.is_cancelled()
            && let Err(error) = remove_item(path)
        {
            shared.push_error(FsError::io("delete", path)(error));
        }
        shared.progress.add_done(1);
    });
}

/// Validate a user-typed file name.
///
/// # Arguments
///
/// * `name` - The proposed name.
///
/// # Returns
///
/// The name with surrounding whitespace trimmed.
///
/// # Errors
///
/// Returns `FsError::InvalidName` for empty names, `.`/`..`, or names containing
/// a path separator.
pub fn validate_name(name: &str) -> FsResult<&str> {
    let trimmed = name.trim();
    let invalid =
        trimmed.is_empty() || trimmed == "." || trimmed == ".." || trimmed.contains(['/', '\\']);
    if invalid {
        return Err(FsError::InvalidName(name.to_owned()));
    }
    Ok(trimmed)
}

/// Rename the item `old` inside `dir` to `new_name`.
///
/// Case-only renames (`readme` -> `README`) work on case-insensitive file systems.
///
/// # Arguments
///
/// * `dir` - Folder containing the item.
/// * `old` - Current file name.
/// * `new_name` - Desired file name (validated).
///
/// # Returns
///
/// The new full path.
///
/// # Errors
///
/// `FsError::InvalidName`, `FsError::AlreadyExists`, or `FsError::Io`.
pub fn rename_item(dir: &Path, old: &std::ffi::OsStr, new_name: &str) -> FsResult<PathBuf> {
    let new_name = validate_name(new_name)?;
    let old_path = dir.join(old);
    let new_path = dir.join(new_name);
    if fs::symlink_metadata(&new_path).is_ok() && !is_same_file(&old_path, &new_path) {
        return Err(FsError::AlreadyExists(new_path));
    }
    fs::rename(&old_path, &new_path).map_err(FsError::io("rename", &old_path))?;
    Ok(new_path)
}

/// Whether two paths resolve to the same file (e.g. differ only by case on Windows).
fn is_same_file(left: &Path, right: &Path) -> bool {
    matches!((fs::canonicalize(left), fs::canonicalize(right)), (Ok(a), Ok(b)) if a == b)
}

/// Create a new folder named `name` inside `dir`.
///
/// # Arguments
///
/// * `dir` - Parent folder.
/// * `name` - Name of the new folder (validated).
///
/// # Returns
///
/// The full path of the created folder.
///
/// # Errors
///
/// `FsError::InvalidName`, `FsError::AlreadyExists`, or `FsError::Io`.
pub fn create_folder(dir: &Path, name: &str) -> FsResult<PathBuf> {
    let path = dir.join(validate_name(name)?);
    match fs::create_dir(&path) {
        Ok(()) => Ok(path),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            Err(FsError::AlreadyExists(path))
        }
        Err(error) => Err(FsError::io("create folder", &path)(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build `root/src` with a file and a nested folder, plus an empty `root/dst`.
    fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let temp = tempfile::tempdir().expect("create temp dir");
        let source = temp.path().join("src");
        let destination = temp.path().join("dst");
        fs::create_dir_all(source.join("nested")).expect("create nested");
        fs::create_dir(&destination).expect("create dst");
        fs::write(source.join("a.txt"), b"abc").expect("write a");
        fs::write(source.join("nested").join("b.txt"), b"hello").expect("write b");
        (temp, source, destination)
    }

    fn run(operation: Operation) -> Vec<FsError> {
        let shared = Shared::default();
        operation.run(&shared);
        shared.take_errors()
    }

    fn copy_op(sources: Vec<PathBuf>, destination: &Path, policy: ConflictPolicy) -> Operation {
        Operation::Transfer {
            kind: TransferKind::Copy,
            sources,
            destination: destination.to_path_buf(),
            policy,
        }
    }

    #[test]
    fn tree_totals_counts_nested_files() {
        let (_temp, source, _) = fixture();
        assert_eq!(tree_totals(&source), TreeTotals { bytes: 8, files: 2 });
    }

    #[test]
    fn copy_folder_recursively() {
        let (_temp, source, destination) = fixture();
        let errors = run(copy_op(
            vec![source.clone()],
            &destination,
            ConflictPolicy::Skip,
        ));
        assert!(errors.is_empty(), "{errors:?}");
        let copied = destination.join("src").join("nested").join("b.txt");
        assert_eq!(fs::read(copied).expect("read copy"), b"hello");
        assert!(source.exists());
    }

    #[test]
    fn keep_both_creates_numbered_copy() {
        let (_temp, source, _) = fixture();
        let file = source.join("a.txt");
        let errors = run(copy_op(vec![file], &source, ConflictPolicy::KeepBoth));
        assert!(errors.is_empty(), "{errors:?}");
        assert!(source.join("a (2).txt").exists());
    }

    #[test]
    fn overwrite_onto_itself_is_skipped_safely() {
        let (_temp, source, _) = fixture();
        let file = source.join("a.txt");
        let errors = run(copy_op(
            vec![file.clone()],
            &source,
            ConflictPolicy::Overwrite,
        ));
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(fs::read(file).expect("read original"), b"abc");
    }

    #[test]
    fn skip_policy_leaves_existing_file() {
        let (_temp, source, destination) = fixture();
        fs::write(destination.join("a.txt"), b"old").expect("write existing");
        let errors = run(copy_op(
            vec![source.join("a.txt")],
            &destination,
            ConflictPolicy::Skip,
        ));
        assert!(errors.is_empty());
        assert_eq!(fs::read(destination.join("a.txt")).expect("read"), b"old");
    }

    #[test]
    fn copy_into_itself_is_rejected() {
        let (_temp, source, _) = fixture();
        let inner = source.join("nested");
        let errors = run(copy_op(vec![source], &inner, ConflictPolicy::KeepBoth));
        assert!(matches!(errors.as_slice(), [FsError::IntoItself(_)]));
    }

    #[test]
    fn move_relocates_tree() {
        let (_temp, source, destination) = fixture();
        let errors = run(Operation::Transfer {
            kind: TransferKind::Move,
            sources: vec![source.clone()],
            destination: destination.clone(),
            policy: ConflictPolicy::Skip,
        });
        assert!(errors.is_empty(), "{errors:?}");
        assert!(!source.exists());
        assert!(destination.join("src").join("a.txt").exists());
    }

    #[test]
    fn permanent_delete_removes_items() {
        let (_temp, source, destination) = fixture();
        let errors = run(Operation::Delete {
            sources: vec![source.clone(), destination.clone()],
            permanent: true,
        });
        assert!(errors.is_empty(), "{errors:?}");
        assert!(!source.exists() && !destination.exists());
    }

    #[test]
    fn handle_reports_completion() {
        let (_temp, source, destination) = fixture();
        let handle = OpHandle::spawn(
            copy_op(vec![source], &destination, ConflictPolicy::Skip),
            || {},
        );
        let report = handle.done.recv().expect("worker sends a report");
        assert!(report.errors.is_empty());
        assert!(!report.cancelled);
        assert!((handle.fraction() - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn validate_name_rejects_bad_names() {
        assert!(validate_name("").is_err());
        assert!(validate_name("  ").is_err());
        assert!(validate_name("..").is_err());
        assert!(validate_name("a/b").is_err());
        assert!(validate_name("a\\b").is_err());
        assert_eq!(validate_name(" ok.txt ").expect("valid"), "ok.txt");
    }

    #[test]
    fn rename_and_create_folder() {
        let (_temp, source, _) = fixture();
        let renamed = rename_item(&source, "a.txt".as_ref(), "c.txt").expect("rename");
        assert!(renamed.exists());
        let clash = rename_item(&source, "c.txt".as_ref(), "nested");
        assert!(matches!(clash, Err(FsError::AlreadyExists(_))));

        assert!(create_folder(&source, "new").expect("create").is_dir());
        assert!(matches!(
            create_folder(&source, "new"),
            Err(FsError::AlreadyExists(_))
        ));
    }

    #[test]
    fn case_only_rename_is_allowed() {
        let (_temp, source, _) = fixture();
        let renamed = rename_item(&source, "a.txt".as_ref(), "A.txt").expect("rename case");
        assert!(renamed.exists());
    }

    /// Create a fixture link, or return `false` when this machine may not create
    /// links (Windows without Developer Mode), so the calling test can skip.
    fn try_link(link_target: &str, link: &Path, folder: bool) -> bool {
        #[cfg(unix)]
        let result = {
            let _ = folder;
            std::os::unix::fs::symlink(link_target, link)
        };
        #[cfg(windows)]
        let result = if folder {
            std::os::windows::fs::symlink_dir(link_target, link)
        } else {
            std::os::windows::fs::symlink_file(link_target, link)
        };
        match result {
            Ok(()) => true,
            Err(error) if is_privilege_error(&error) => {
                eprintln!("skipping: this machine cannot create symbolic links");
                false
            }
            Err(error) => panic!("create fixture link: {error}"),
        }
    }

    #[test]
    fn copy_recreates_links_instead_of_following_them() {
        let (_temp, source, destination) = fixture();
        if !try_link("a.txt", &source.join("file_link"), false)
            || !try_link("nested", &source.join("folder_link"), true)
        {
            return;
        }
        let errors = run(copy_op(vec![source], &destination, ConflictPolicy::Skip));
        assert!(errors.is_empty(), "{errors:?}");

        let copied = destination.join("src");
        for (link, points_to) in [("file_link", "a.txt"), ("folder_link", "nested")] {
            let path = copied.join(link);
            let metadata = fs::symlink_metadata(&path).expect("copied link exists");
            assert!(
                metadata.is_symlink(),
                "{link} was followed instead of copied"
            );
            assert_eq!(
                fs::read_link(&path).expect("read link"),
                Path::new(points_to)
            );
        }
        // The relative links still resolve inside the copy.
        assert_eq!(
            fs::read(copied.join("file_link")).expect("read via link"),
            b"abc"
        );
    }

    #[test]
    fn deleting_a_folder_link_keeps_its_target() {
        let (_temp, source, _) = fixture();
        let link = source.join("folder_link");
        if !try_link("nested", &link, true) {
            return;
        }
        let errors = run(Operation::Delete {
            sources: vec![link.clone()],
            permanent: true,
        });
        assert!(errors.is_empty(), "{errors:?}");
        assert!(fs::symlink_metadata(&link).is_err(), "link was not removed");
        assert!(
            source.join("nested").join("b.txt").exists(),
            "link target was deleted"
        );
    }

    #[test]
    fn folder_sizes_do_not_follow_links() {
        let (_temp, source, _) = fixture();
        if !try_link("nested", &source.join("folder_link"), true) {
            return;
        }
        // a.txt (3) + nested/b.txt (5) + the link itself counted as one entry.
        let totals = tree_totals(&source);
        assert_eq!(totals.files, 3);
        assert!(totals.bytes >= 8);
    }

    #[test]
    fn paths_longer_than_260_characters_work() {
        let (_temp, source, destination) = fixture();
        // Five 60-character folder names push the path well past Windows' old
        // 260-character MAX_PATH limit.
        let deep = (0..5).fold(source.clone(), |path, level| {
            path.join(format!("{level}{}", "x".repeat(59)))
        });
        fs::create_dir_all(&deep).expect("create deep folders");
        fs::write(deep.join("deep.txt"), b"deep").expect("write deep file");
        assert!(deep.join("deep.txt").as_os_str().len() > 300);

        assert_eq!(tree_totals(&source).files, 3);
        let errors = run(copy_op(
            vec![source.clone()],
            &destination,
            ConflictPolicy::Skip,
        ));
        assert!(errors.is_empty(), "{errors:?}");
        let copied_deep = destination.join(
            deep.strip_prefix(source.parent().expect("parent"))
                .expect("deep path is under the fixture root"),
        );
        assert_eq!(
            fs::read(copied_deep.join("deep.txt")).expect("read copy"),
            b"deep"
        );

        let errors = run(Operation::Delete {
            sources: vec![source.clone()],
            permanent: true,
        });
        assert!(errors.is_empty(), "{errors:?}");
        assert!(!source.exists());
    }
}
