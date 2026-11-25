//! File operations: copy, move, delete, rename, new folder, undo and folder sizes.
//!
//! Long-running work (copy/move/delete/undo) runs on a background thread so the UI
//! stays responsive; inside that thread, folder trees are processed in parallel with
//! rayon. When a copy or move meets an existing item and the policy is
//! [`ConflictPolicy::Ask`], the worker publishes a [`ConflictQuestion`] and waits for
//! the UI to answer through [`OpHandle::answer`].

use std::borrow::Cow;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, DirEntry};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use rayon::iter::{IntoParallelRefIterator, ParallelIterator};
use serde::{Deserialize, Serialize};

use crate::archive::{self, Archive, Member};
use crate::error::{FsError, FsResult};

/// How often a worker waiting for a conflict answer checks for cancellation.
const ANSWER_POLL: Duration = Duration::from_millis(100);

/// What to do when a copy or move target already exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ConflictPolicy {
    /// Ask the user about each conflict (with an "apply to all" option).
    #[default]
    Ask,
    /// Leave the existing item alone and skip the source.
    Skip,
    /// Replace existing files (folders are merged).
    Overwrite,
    /// Keep both by giving the new item a numbered name, e.g. `report (2).txt`.
    KeepBoth,
}

impl ConflictPolicy {
    /// Every policy, in display order.
    pub const ALL: [Self; 4] = [Self::Ask, Self::KeepBoth, Self::Overwrite, Self::Skip];

    /// Human-readable label for menus.
    pub fn label(self) -> &'static str {
        match self {
            Self::Ask => "Ask for each",
            Self::Skip => "Skip existing",
            Self::Overwrite => "Overwrite existing",
            Self::KeepBoth => "Keep both (rename)",
        }
    }

    /// The fixed answer this policy gives every conflict, or `None` for [`Self::Ask`].
    fn fixed(self) -> Option<Resolution> {
        match self {
            Self::Ask => None,
            Self::Skip => Some(Resolution::Skip),
            Self::Overwrite => Some(Resolution::Overwrite),
            Self::KeepBoth => Some(Resolution::KeepBoth),
        }
    }
}

/// The answer to one conflict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    /// Leave the existing item; do not copy or move this one.
    Skip,
    /// Replace the existing file, or merge into the existing folder.
    Overwrite,
    /// Give the incoming item a numbered name.
    KeepBoth,
}

/// A conflict the worker is waiting for the user to resolve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictQuestion {
    /// The item being copied or moved.
    pub source: PathBuf,
    /// The existing item it would replace.
    pub target: PathBuf,
}

/// A user's answer, sent from the UI to the waiting worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Answer {
    resolution: Resolution,
    apply_to_all: bool,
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

/// An item that was moved (or renamed), remembered so the move can be undone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovedItem {
    original: PathBuf,
    current: PathBuf,
}

/// A completed move or rename that can be reversed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoEntry {
    label: String,
    items: Vec<MovedItem>,
}

impl UndoEntry {
    /// An undo entry for renaming `original` to `current`.
    ///
    /// # Arguments
    ///
    /// * `original` - Path before the rename.
    /// * `current` - Path after the rename.
    pub fn rename(original: PathBuf, current: PathBuf) -> Self {
        let name = original.file_name().unwrap_or_default().to_string_lossy();
        Self {
            label: format!("rename of '{name}'"),
            items: vec![MovedItem { original, current }],
        }
    }

    /// An undo entry for a batch rename.
    ///
    /// # Arguments
    ///
    /// * `renamed` - `(original path, new path)` for each renamed item.
    pub fn renames(renamed: Vec<(PathBuf, PathBuf)>) -> Self {
        Self {
            label: format!("rename of {} item(s)", renamed.len()),
            items: renamed
                .into_iter()
                .map(|(original, current)| MovedItem { original, current })
                .collect(),
        }
    }

    /// What will be undone, e.g. "move of 3 item(s)".
    pub fn label(&self) -> &str {
        &self.label
    }

    /// The background operation that puts every item back where it was.
    pub fn into_operation(self) -> Operation {
        Operation::Restore { items: self.items }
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
    /// Move items back to where they were before a move or rename (undo).
    Restore {
        /// The items and their original locations.
        items: Vec<MovedItem>,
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
            Self::Restore { items } => format!("Undoing: restoring {} item(s)", items.len()),
        }
    }

    /// Whether this operation's completed moves can be undone afterwards.
    fn is_undoable(&self) -> bool {
        matches!(
            self,
            Self::Transfer {
                kind: TransferKind::Move,
                ..
            }
        )
    }

    /// Run the operation on the current thread, recording progress and errors in `shared`.
    fn run(&self, shared: &Shared) {
        match self {
            Self::Transfer {
                kind,
                sources,
                destination,
                policy,
            } => {
                *lock(&shared.conflicts.remembered) = policy.fixed();
                transfer(sources, destination, *kind, shared);
            }
            Self::Delete { sources, permanent } => delete(sources, *permanent, shared),
            Self::Restore { items } => restore(items, shared),
        }
    }
}

/// Lock a mutex, recovering the data if another thread panicked while holding it
/// (the protected values here stay valid even then).
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Progress shared between the worker and the UI via lock-free atomics.
#[derive(Debug, Default)]
struct Progress {
    bytes_done: AtomicU64,
    bytes_total: AtomicU64,
    files_done: AtomicU64,
    files_total: AtomicU64,
}

impl Progress {
    fn set_total(&self, totals: TreeTotals) {
        self.bytes_total.store(totals.bytes, Ordering::Relaxed);
        self.files_total.store(totals.files, Ordering::Relaxed);
    }

    fn add_done(&self, totals: TreeTotals) {
        // `Relaxed` is enough: the UI only needs an approximate, eventually-correct value.
        self.bytes_done.fetch_add(totals.bytes, Ordering::Relaxed);
        self.files_done.fetch_add(totals.files, Ordering::Relaxed);
    }
}

/// Wakes the UI from the worker thread. A newtype so `Shared` can derive `Debug`
/// (closures do not implement it).
struct Notifier(Box<dyn Fn() + Send + Sync>);

impl fmt::Debug for Notifier {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Notifier")
    }
}

impl Default for Notifier {
    fn default() -> Self {
        Self(Box::new(|| {}))
    }
}

/// Conflict-prompt state shared by the worker threads of one operation.
#[derive(Debug, Default)]
struct Conflicts {
    /// The answer for every remaining conflict: a fixed policy, or "apply to all".
    remembered: Mutex<Option<Resolution>>,
    /// Held while asking, so parallel copy threads ask one question at a time.
    turn: Mutex<()>,
    /// The question the UI should show now.
    question: Mutex<Option<ConflictQuestion>>,
    /// Where the UI's answers arrive (`None` when no UI is attached, e.g. in tests).
    answers: Mutex<Option<Receiver<Answer>>>,
}

/// State shared between a worker thread and its [`OpHandle`].
#[derive(Debug, Default)]
struct Shared {
    progress: Progress,
    cancelled: AtomicBool,
    errors: Mutex<Vec<FsError>>,
    conflicts: Conflicts,
    skipped: AtomicU64,
    moved: Mutex<Vec<MovedItem>>,
    notify: Notifier,
}

impl Shared {
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    fn push_error(&self, error: FsError) {
        lock(&self.errors).push(error);
    }

    fn error_count(&self) -> usize {
        lock(&self.errors).len()
    }

    fn skipped(&self) -> u64 {
        self.skipped.load(Ordering::Relaxed)
    }

    /// Record a skipped item: it counts as done for progress, but not as copied.
    fn note_skip(&self, totals: TreeTotals) {
        self.skipped.fetch_add(1, Ordering::Relaxed);
        self.progress.add_done(totals);
    }

    /// Decide what to do about `source` meeting the existing `target`: the remembered
    /// answer if there is one, otherwise ask the UI and block until it answers.
    /// Cancelling the operation, or having no UI attached, counts as "skip".
    fn resolve(&self, source: &Path, target: &Path) -> Resolution {
        if let Some(resolution) = *lock(&self.conflicts.remembered) {
            return resolution;
        }
        let _turn = lock(&self.conflicts.turn);
        // Another thread may have been answered "apply to all" while we waited.
        if let Some(resolution) = *lock(&self.conflicts.remembered) {
            return resolution;
        }
        *lock(&self.conflicts.question) = Some(ConflictQuestion {
            source: source.to_path_buf(),
            target: target.to_path_buf(),
        });
        (self.notify.0)();
        let answer = self.wait_for_answer();
        // The UI clears the question when it answers; clear it here for cancellation.
        *lock(&self.conflicts.question) = None;
        let Some(answer) = answer else {
            return Resolution::Skip;
        };
        if answer.apply_to_all {
            *lock(&self.conflicts.remembered) = Some(answer.resolution);
        }
        answer.resolution
    }

    /// Wait for the UI's answer, giving up when the operation is cancelled.
    fn wait_for_answer(&self) -> Option<Answer> {
        let answers = lock(&self.conflicts.answers);
        let receiver = answers.as_ref()?;
        while !self.is_cancelled() {
            match receiver.recv_timeout(ANSWER_POLL) {
                Ok(answer) => return Some(answer),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return None,
            }
        }
        None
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
    /// How many conflicting items were skipped.
    pub skipped: u64,
    /// How to reverse the completed moves, for a move that moved anything.
    pub undo: Option<UndoEntry>,
}

/// A handle to an operation running on a background thread.
#[derive(Debug)]
pub struct OpHandle {
    id: u64,
    label: String,
    shared: Arc<Shared>,
    answers: Sender<Answer>,
    done: Receiver<OpReport>,
}

impl OpHandle {
    /// Start `operation` on a new thread.
    ///
    /// # Arguments
    ///
    /// * `operation` - What to do.
    /// * `notify` - Called from the worker whenever the UI should look again: when a
    ///   conflict needs an answer and when the operation finishes.
    ///
    /// # Returns
    ///
    /// A handle for polling progress, answering conflicts, cancelling and collecting
    /// the report.
    pub fn spawn(operation: Operation, notify: impl Fn() + Send + Sync + 'static) -> Self {
        /// Source of unique handle ids, so dialogs can refer to an operation safely.
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);

        let (answers, answer_receiver) = mpsc::channel();
        let shared = Arc::new(Shared {
            notify: Notifier(Box::new(notify)),
            ..Shared::default()
        });
        *lock(&shared.conflicts.answers) = Some(answer_receiver);
        let (sender, done) = mpsc::channel();
        let label = operation.label();
        // `Arc::clone` bumps a reference count; both threads then share one `Shared`.
        let worker_shared = Arc::clone(&shared);
        let worker_label = label.clone();
        // `move` transfers ownership of the captured values into the new thread.
        thread::spawn(move || {
            operation.run(&worker_shared);
            let moved = std::mem::take(&mut *lock(&worker_shared.moved));
            let undo = (operation.is_undoable() && !moved.is_empty()).then(|| UndoEntry {
                label: format!("move of {} item(s)", moved.len()),
                items: moved,
            });
            let report = OpReport {
                label: worker_label,
                errors: std::mem::take(&mut *lock(&worker_shared.errors)),
                cancelled: worker_shared.is_cancelled(),
                skipped: worker_shared.skipped(),
                undo,
            };
            // Sending only fails if the UI dropped the handle, in which case nobody cares.
            let _ = sender.send(report);
            (worker_shared.notify.0)();
        });
        Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            label,
            shared,
            answers,
            done,
        }
    }

    /// A unique id for this operation.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Description of the running operation.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Completed fraction in `0.0..=1.0`: by bytes, or by files when there are no
    /// bytes to count (deletes, empty files).
    pub fn fraction(&self) -> f32 {
        let progress = &self.shared.progress;
        let ratio = |done: &AtomicU64, total: &AtomicU64| {
            let total = total.load(Ordering::Relaxed);
            (total > 0).then(|| done.load(Ordering::Relaxed) as f64 / total as f64)
        };
        ratio(&progress.bytes_done, &progress.bytes_total)
            .or_else(|| ratio(&progress.files_done, &progress.files_total))
            .map_or(0.0, |fraction| fraction.min(1.0) as f32)
    }

    /// Files processed so far and the total, e.g. for "120 of 1,000 files".
    pub fn files(&self) -> (u64, u64) {
        let progress = &self.shared.progress;
        (
            progress.files_done.load(Ordering::Relaxed),
            progress.files_total.load(Ordering::Relaxed),
        )
    }

    /// The conflict the worker is waiting on, if any.
    pub fn pending_conflict(&self) -> Option<ConflictQuestion> {
        lock(&self.shared.conflicts.question).clone()
    }

    /// Answer the pending conflict.
    ///
    /// # Arguments
    ///
    /// * `resolution` - What to do with the conflicting item.
    /// * `apply_to_all` - Use the same answer for every later conflict.
    pub fn answer(&self, resolution: Resolution, apply_to_all: bool) {
        // Clear the question first, so the UI never shows (and answers) it twice.
        *lock(&self.shared.conflicts.question) = None;
        // Fails only if the worker already finished, when the answer is moot.
        let _ = self.answers.send(Answer {
            resolution,
            apply_to_all,
        });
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

impl TreeTotals {
    /// Totals for a single file of `bytes` bytes.
    fn file(bytes: u64) -> Self {
        Self { bytes, files: 1 }
    }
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
        Ok(metadata) => TreeTotals::file(metadata.len()),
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
            Ok(_) => TreeTotals::file(child.metadata().map_or(0, |metadata| metadata.len())),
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

/// Decide where a top-level `source` should land in `destination`, or `None` to skip.
fn resolve_target(
    source: &Path,
    destination: &Path,
    kind: TransferKind,
    totals: TreeTotals,
    shared: &Shared,
) -> Option<PathBuf> {
    let target = destination.join(source.file_name()?);
    if fs::symlink_metadata(&target).is_err() {
        return Some(target);
    }
    if target == source {
        // Copying an item into its own folder makes a numbered copy beside it;
        // moving it there is a no-op (handled by `move_item`). Never ask.
        return Some(match kind {
            TransferKind::Copy => unique_path(&target),
            TransferKind::Move => target,
        });
    }
    match shared.resolve(source, &target) {
        Resolution::Skip => {
            shared.note_skip(totals);
            None
        }
        Resolution::Overwrite => Some(target),
        Resolution::KeepBoth => Some(unique_path(&target)),
    }
}

/// Decide what to do with a file being merged into a folder that already exists,
/// or `None` to skip it. `Cow` avoids allocating when the target is used as-is.
fn resolve_merged_file<'a>(
    source: &Path,
    target: &'a Path,
    bytes: u64,
    shared: &Shared,
) -> Option<Cow<'a, Path>> {
    if fs::symlink_metadata(target).is_err() {
        return Some(Cow::Borrowed(target));
    }
    match shared.resolve(source, target) {
        Resolution::Skip => {
            shared.note_skip(TreeTotals::file(bytes));
            None
        }
        Resolution::Overwrite => Some(Cow::Borrowed(target)),
        Resolution::KeepBoth => Some(Cow::Owned(unique_path(target))),
    }
}

/// Where one transfer source comes from.
enum Source {
    /// A file or folder on disk.
    Disk,
    /// An item inside an archive, copied out by extracting it.
    Packed(Packed),
}

/// An archive item to extract: the open archive and the item's members.
struct Packed {
    archive: Archive,
    members: Vec<Member>,
}

/// Work out what transferring `source` involves and how much it is.
fn plan_source(source: &Path, kind: TransferKind) -> FsResult<(Source, TreeTotals)> {
    let Some(place) = archive::locate(source) else {
        return Ok((Source::Disk, tree_totals(source)));
    };
    if kind == TransferKind::Move {
        return Err(FsError::ReadOnlyArchive(source.to_path_buf()));
    }
    let archive = Archive::open(place.archive())?;
    let members = archive.members(place.inner())?;
    let totals = members
        .iter()
        .filter(|member| !member.is_dir())
        .fold(TreeTotals::default(), |totals, member| {
            totals + TreeTotals::file(member.size())
        });
    Ok((Source::Packed(Packed { archive, members }), totals))
}

/// Copy or move every source into `destination`. Items inside archives can be
/// copied out but not moved, and nothing can be put into an archive.
fn transfer(sources: &[PathBuf], destination: &Path, kind: TransferKind, shared: &Shared) {
    if archive::locate(destination).is_some() {
        return shared.push_error(FsError::ReadOnlyArchive(destination.to_path_buf()));
    }
    let plans: Vec<FsResult<(Source, TreeTotals)>> = sources
        .par_iter()
        .map(|source| plan_source(source, kind))
        .collect();
    let grand_total = plans
        .iter()
        .flatten()
        .fold(TreeTotals::default(), |a, (_, b)| a + *b);
    shared.progress.set_total(grand_total);

    // `zip` walks two iterators in lock-step, like Python's `zip`.
    for (source, plan) in sources.iter().zip(plans) {
        if shared.is_cancelled() {
            return;
        }
        let (plan, source_totals) = match plan {
            Ok(plan) => plan,
            Err(error) => {
                shared.push_error(error);
                continue;
            }
        };
        // A destination can only lie inside a source when that source is a folder.
        if destination.starts_with(source) {
            shared.push_error(FsError::IntoItself(source.clone()));
            continue;
        }
        let Some(target) = resolve_target(source, destination, kind, source_totals, shared) else {
            continue;
        };
        let merging = || fs::symlink_metadata(&target).is_ok_and(|m| m.is_dir());
        match (plan, kind) {
            (Source::Disk, TransferKind::Copy) => copy_tree(source, &target, merging(), shared),
            (Source::Disk, TransferKind::Move) => {
                move_item(source, &target, source_totals, shared);
            }
            (Source::Packed(packed), _) => packed.extract(source, &target, merging(), shared),
        }
    }
}

impl Packed {
    /// Extract the item to `target`: folders first, then the files, decompressed in
    /// parallel (each thread with its own reader).
    ///
    /// `source` is the item's path inside the archive (for conflict questions), and
    /// `merging` is true when `target` is an existing folder; only then can files
    /// conflict, so only then is each one checked.
    fn extract(&self, source: &Path, target: &Path, merging: bool, shared: &Shared) {
        let Self { archive, members } = self;
        // `Path::join("")` would add a trailing separator, so the item itself (empty
        // relative path) maps straight to `target`.
        let target_of = |member: &Member| -> PathBuf {
            if member.relative().as_os_str().is_empty() {
                target.to_path_buf()
            } else {
                target.join(member.relative())
            }
        };
        for folder in members.iter().filter(|member| member.is_dir()) {
            let path = target_of(folder);
            if let Err(error) = fs::create_dir_all(&path) {
                return shared.push_error(FsError::io("create folder", &path)(error));
            }
        }
        let files: Vec<&Member> = members.iter().filter(|member| !member.is_dir()).collect();
        // `for_each_init` gives each rayon work unit its own clone of the archive (a
        // cheap handle sharing the parsed table of contents and the open file).
        files.par_iter().for_each_init(
            || archive.clone(),
            |archive, member| {
                if shared.is_cancelled() {
                    return;
                }
                let path = target_of(member);
                let path = if merging {
                    let source = source.join(member.relative());
                    match resolve_merged_file(&source, &path, member.size(), shared) {
                        Some(path) => path.into_owned(),
                        None => return,
                    }
                } else {
                    path
                };
                match archive.extract(member, &path) {
                    Ok(bytes) => shared.progress.add_done(TreeTotals::file(bytes)),
                    Err(error) => shared.push_error(error),
                }
            },
        );
    }
}

/// Recursively copy `source` to `target`, copying folder contents in parallel.
///
/// `merging` is true when `target` is an existing folder being merged into; only
/// then can its contents conflict, so only then is each file checked (a fresh copy
/// pays no extra system call per file).
fn copy_tree(source: &Path, target: &Path, merging: bool, shared: &Shared) {
    if shared.is_cancelled() {
        return;
    }
    let metadata = match fs::symlink_metadata(source) {
        Ok(metadata) => metadata,
        Err(error) => return shared.push_error(FsError::io("read", source)(error)),
    };
    if !metadata.is_dir() {
        let target = if merging {
            match resolve_merged_file(source, target, metadata.len(), shared) {
                Some(target) => target,
                None => return,
            }
        } else {
            Cow::Borrowed(target)
        };
        return copy_file(source, &target, metadata.is_symlink(), shared);
    }
    let merge_children = merging && target.is_dir();
    if let Err(error) = fs::create_dir_all(target) {
        return shared.push_error(FsError::io("create folder", target)(error));
    }
    match read_children(source) {
        Ok(children) => children.par_iter().for_each(|child| {
            copy_tree(
                &child.path(),
                &target.join(child.file_name()),
                merge_children,
                shared,
            );
        }),
        Err(error) => shared.push_error(error),
    }
}

/// Copy one file or link, recording progress or the error.
fn copy_file(source: &Path, target: &Path, is_link: bool, shared: &Shared) {
    if is_link {
        match copy_symlink(source, target) {
            Ok(()) => shared.progress.add_done(TreeTotals::file(0)),
            Err(error) => shared.push_error(error),
        }
        return;
    }
    // `fs::copy` uses the fastest OS primitive (CopyFileEx / copy_file_range).
    match fs::copy(source, target) {
        Ok(bytes) => shared.progress.add_done(TreeTotals::file(bytes)),
        Err(error) => shared.push_error(FsError::io("copy", source)(error)),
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
///
/// The source is deleted only if every part of it arrived: an error, a cancellation
/// or a skipped conflict leaves it in place, so a move never loses data.
fn move_item(source: &Path, target: &Path, totals: TreeTotals, shared: &Shared) {
    if source == target {
        return shared.progress.add_done(totals);
    }
    let record = || {
        lock(&shared.moved).push(MovedItem {
            original: source.to_path_buf(),
            current: target.to_path_buf(),
        });
    };
    if fs::rename(source, target).is_ok() {
        shared.progress.add_done(totals);
        return record();
    }
    let (errors_before, skipped_before) = (shared.error_count(), shared.skipped());
    copy_tree(source, target, target.is_dir(), shared);
    let complete = !shared.is_cancelled()
        && shared.error_count() == errors_before
        && shared.skipped() == skipped_before;
    if !complete {
        return;
    }
    match remove_item(source) {
        Ok(()) => record(),
        Err(error) => shared.push_error(FsError::io("remove", source)(error)),
    }
}

/// Put moved items back where they came from (undo), never overwriting anything.
fn restore(items: &[MovedItem], shared: &Shared) {
    let totals: Vec<TreeTotals> = items
        .par_iter()
        .map(|item| tree_totals(&item.current))
        .collect();
    shared
        .progress
        .set_total(totals.iter().fold(TreeTotals::default(), |a, &b| a + b));
    for (item, item_totals) in items.iter().zip(totals) {
        if shared.is_cancelled() {
            return;
        }
        let occupied = fs::symlink_metadata(&item.original).is_ok()
            && !is_same_file(&item.current, &item.original);
        if occupied {
            shared.push_error(FsError::AlreadyExists(item.original.clone()));
            continue;
        }
        move_item(&item.current, &item.original, item_totals, shared);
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

/// Delete `sources`, to the trash or permanently. Progress counts items.
fn delete(sources: &[PathBuf], permanent: bool, shared: &Shared) {
    let count = sources.len() as u64;
    shared.progress.set_total(TreeTotals {
        bytes: 0,
        files: count,
    });
    if !permanent {
        if let Err(error) = trash::delete_all(sources) {
            shared.push_error(error.into());
        }
        return shared.progress.add_done(TreeTotals {
            bytes: 0,
            files: count,
        });
    }
    sources.par_iter().for_each(|path| {
        if !shared.is_cancelled()
            && let Err(error) = remove_item(path)
        {
            shared.push_error(FsError::io("delete", path)(error));
        }
        shared.progress.add_done(TreeTotals::file(0));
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
        std::mem::take(&mut *lock(&shared.errors))
    }

    fn copy_op(sources: Vec<PathBuf>, destination: &Path, policy: ConflictPolicy) -> Operation {
        Operation::Transfer {
            kind: TransferKind::Copy,
            sources,
            destination: destination.to_path_buf(),
            policy,
        }
    }

    /// A zip holding `top.txt` and `inside/deep.txt`, plus an empty `out` folder.
    fn archive_fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let temp = tempfile::tempdir().expect("create temp dir");
        let archive = temp.path().join("bundle.zip");
        crate::archive::tests::write_zip(
            &archive,
            &[("top.txt", b"top"), ("inside/deep.txt", b"deep")],
        );
        let out = temp.path().join("out");
        fs::create_dir(&out).expect("create out");
        (temp, archive, out)
    }

    #[test]
    fn copying_out_of_an_archive_extracts_files_and_folders() {
        let (_temp, archive, out) = archive_fixture();
        let sources = vec![archive.join("top.txt"), archive.join("inside")];
        assert!(run(copy_op(sources, &out, ConflictPolicy::Skip)).is_empty());
        assert_eq!(fs::read(out.join("top.txt")).expect("read"), b"top");
        assert_eq!(
            fs::read(out.join("inside").join("deep.txt")).expect("read"),
            b"deep"
        );
    }

    #[test]
    fn copying_out_of_an_archive_into_a_folder_merges_by_policy() {
        let (_temp, archive, out) = archive_fixture();
        fs::create_dir(out.join("inside")).expect("create inside");
        fs::write(out.join("inside").join("deep.txt"), b"mine").expect("write");
        let sources = vec![archive.join("inside")];
        assert!(run(copy_op(sources.clone(), &out, ConflictPolicy::Skip)).is_empty());
        assert_eq!(
            fs::read(out.join("inside").join("deep.txt")).expect("read"),
            b"mine"
        );
        // Keeping both makes a numbered folder, as when copying folders on disk.
        assert!(run(copy_op(sources.clone(), &out, ConflictPolicy::KeepBoth)).is_empty());
        assert_eq!(
            fs::read(out.join("inside (2)").join("deep.txt")).expect("read"),
            b"deep"
        );
        // Overwriting merges into the folder, replacing the clashing file.
        assert!(run(copy_op(sources, &out, ConflictPolicy::Overwrite)).is_empty());
        assert_eq!(
            fs::read(out.join("inside").join("deep.txt")).expect("read"),
            b"deep"
        );
    }

    #[test]
    fn archives_cannot_be_moved_from_or_copied_into() {
        let (temp, archive, out) = archive_fixture();
        let moved = Operation::Transfer {
            kind: TransferKind::Move,
            sources: vec![archive.join("top.txt")],
            destination: out.clone(),
            policy: ConflictPolicy::Skip,
        };
        let errors = run(moved);
        assert!(
            matches!(errors[..], [FsError::ReadOnlyArchive(_)]),
            "{errors:?}"
        );
        let loose = temp.path().join("loose.txt");
        fs::write(&loose, b"x").expect("write");
        let errors = run(copy_op(vec![loose], &archive, ConflictPolicy::Skip));
        assert!(
            matches!(errors[..], [FsError::ReadOnlyArchive(_)]),
            "{errors:?}"
        );
        assert!(fs::read_dir(&out).expect("list out").next().is_none());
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

    /// Block until `handle` finishes (bounded, so a bug cannot hang the suite).
    fn wait_report(handle: &OpHandle) -> OpReport {
        handle
            .done
            .recv_timeout(Duration::from_secs(10))
            .expect("operation finished in time")
    }

    /// Block until `handle` asks a conflict question.
    fn wait_question(handle: &OpHandle) -> ConflictQuestion {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(question) = handle.pending_conflict() {
                return question;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "no conflict was asked"
            );
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn spawn(operation: Operation) -> OpHandle {
        OpHandle::spawn(operation, || {})
    }

    fn move_op(sources: Vec<PathBuf>, destination: &Path, policy: ConflictPolicy) -> Operation {
        Operation::Transfer {
            kind: TransferKind::Move,
            sources,
            destination: destination.to_path_buf(),
            policy,
        }
    }

    #[test]
    fn ask_policy_waits_for_the_answer() {
        let (_temp, source, destination) = fixture();
        fs::write(destination.join("a.txt"), b"old").expect("write existing");
        let handle = spawn(copy_op(
            vec![source.join("a.txt")],
            &destination,
            ConflictPolicy::Ask,
        ));

        let question = wait_question(&handle);
        assert_eq!(question.target, destination.join("a.txt"));
        handle.answer(Resolution::Overwrite, false);

        let report = wait_report(&handle);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(fs::read(destination.join("a.txt")).expect("read"), b"abc");
        assert_eq!(handle.files(), (1, 1));
    }

    #[test]
    fn apply_to_all_asks_only_once() {
        let (_temp, source, destination) = fixture();
        fs::write(destination.join("a.txt"), b"old").expect("write existing file");
        fs::create_dir(destination.join("nested")).expect("create existing folder");
        let handle = spawn(copy_op(
            vec![source.join("a.txt"), source.join("nested")],
            &destination,
            ConflictPolicy::Ask,
        ));

        wait_question(&handle);
        handle.answer(Resolution::KeepBoth, true);

        let report = wait_report(&handle);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(destination.join("a (2).txt").exists());
        assert!(destination.join("nested (2)").join("b.txt").exists());
    }

    #[test]
    fn skipping_inside_a_merged_move_keeps_the_source() {
        let (_temp, source, destination) = fixture();
        // The destination already holds a folder named like the source, with a.txt.
        let existing = destination.join("src");
        fs::create_dir(&existing).expect("create existing folder");
        fs::write(existing.join("a.txt"), b"old").expect("write existing file");
        let handle = spawn(move_op(
            vec![source.clone()],
            &destination,
            ConflictPolicy::Ask,
        ));

        wait_question(&handle); // the folder itself: merge it
        handle.answer(Resolution::Overwrite, false);
        let question = wait_question(&handle); // then a.txt inside it: skip
        assert_eq!(question.target, existing.join("a.txt"));
        handle.answer(Resolution::Skip, false);

        let report = wait_report(&handle);
        assert_eq!(report.skipped, 1);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(
            report.undo.is_none(),
            "an incomplete move must not be undoable"
        );
        // Nothing was lost: the skipped file is still in the source.
        assert_eq!(fs::read(source.join("a.txt")).expect("source kept"), b"abc");
        assert_eq!(
            fs::read(existing.join("a.txt")).expect("target kept"),
            b"old"
        );
        assert!(existing.join("nested").join("b.txt").exists());
    }

    #[test]
    fn cancelling_during_a_question_ends_the_operation() {
        let (_temp, source, destination) = fixture();
        fs::write(destination.join("a.txt"), b"old").expect("write existing");
        let handle = spawn(copy_op(
            vec![source.join("a.txt")],
            &destination,
            ConflictPolicy::Ask,
        ));
        wait_question(&handle);
        handle.cancel();

        let report = wait_report(&handle);
        assert!(report.cancelled);
        assert!(handle.pending_conflict().is_none());
        assert_eq!(fs::read(destination.join("a.txt")).expect("read"), b"old");
    }

    #[test]
    fn undo_puts_a_move_back() {
        let (_temp, source, destination) = fixture();
        let report = wait_report(&spawn(move_op(
            vec![source.clone()],
            &destination,
            ConflictPolicy::Skip,
        )));
        let undo = report.undo.expect("a completed move is undoable");
        assert_eq!(undo.label(), "move of 1 item(s)");
        assert!(!source.exists());

        let report = wait_report(&spawn(undo.into_operation()));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(report.undo.is_none(), "undo itself is not undoable");
        assert!(source.join("nested").join("b.txt").exists());
        assert!(!destination.join("src").exists());
    }

    #[test]
    fn undo_puts_a_rename_back() {
        let (_temp, source, _) = fixture();
        let renamed = rename_item(&source, "a.txt".as_ref(), "renamed.txt").expect("rename");
        let undo = UndoEntry::rename(source.join("a.txt"), renamed.clone());
        assert_eq!(undo.label(), "rename of 'a.txt'");

        let errors = run(undo.into_operation());
        assert!(errors.is_empty(), "{errors:?}");
        assert!(source.join("a.txt").exists());
        assert!(!renamed.exists());
    }

    #[test]
    fn undo_never_overwrites_a_new_item() {
        let (_temp, source, _) = fixture();
        let renamed = rename_item(&source, "a.txt".as_ref(), "renamed.txt").expect("rename");
        fs::write(source.join("a.txt"), b"newer").expect("write a new a.txt");

        let errors = run(UndoEntry::rename(source.join("a.txt"), renamed.clone()).into_operation());
        assert!(matches!(errors.as_slice(), [FsError::AlreadyExists(_)]));
        assert_eq!(fs::read(source.join("a.txt")).expect("read"), b"newer");
        assert!(renamed.exists());
    }
}
