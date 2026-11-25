//! Live refresh: watch the folders shown in listers and report which ones changed.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

/// A folder is refreshed once it has been quiet this long...
pub const QUIET: Duration = Duration::from_millis(250);
/// ...or at least this often while it keeps changing (e.g. during a download).
pub const MAX_WAIT: Duration = Duration::from_secs(1);

/// When a folder first and last changed since it was last refreshed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pending {
    first: Instant,
    last: Instant,
}

/// Coalesces bursts of change notifications into one refresh per folder.
#[derive(Debug, Default)]
struct Debouncer {
    pending: HashMap<PathBuf, Pending>,
}

impl Debouncer {
    /// Record that `folder` changed at `now`.
    fn note(&mut self, folder: PathBuf, now: Instant) {
        self.pending
            .entry(folder)
            .and_modify(|pending| pending.last = now)
            .or_insert(Pending {
                first: now,
                last: now,
            });
    }

    /// Remove and return the folders due for a refresh at `now`.
    fn take_ready(&mut self, now: Instant) -> Vec<PathBuf> {
        self.pending
            .extract_if(|_, pending| now - pending.last >= QUIET || now - pending.first >= MAX_WAIT)
            .map(|(folder, _)| folder)
            .collect()
    }

    fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
}

/// Watches a set of folders (not their sub-folders) for changes.
pub struct FolderWatcher {
    /// `None` when the OS refused to create a watcher; listers then refresh manually.
    watcher: Option<RecommendedWatcher>,
    watched: HashSet<PathBuf>,
    changes: Receiver<PathBuf>,
    debouncer: Debouncer,
}

impl FolderWatcher {
    /// Create a watcher.
    ///
    /// # Arguments
    ///
    /// * `notify` - Called from the watcher's thread after each change, e.g. to wake
    ///   the UI so it can poll.
    pub fn new(notify: impl Fn() + Send + 'static) -> Self {
        let (sender, changes) = mpsc::channel();
        let watcher = notify::recommended_watcher(move |result: notify::Result<Event>| {
            let Ok(event) = result else {
                return;
            };
            // Reads (including our own directory listing) change nothing; reacting to
            // them would refresh forever.
            if matches!(event.kind, EventKind::Access(_)) {
                return;
            }
            for path in event.paths {
                // A changed entry dirties the folder holding it; a watched folder
                // that is itself deleted or renamed reports its own path.
                if let Some(parent) = path.parent() {
                    // Sending fails only once the UI is gone.
                    let _ = sender.send(parent.to_path_buf());
                }
                let _ = sender.send(path);
            }
            notify();
        })
        .ok();
        Self {
            watcher,
            watched: HashSet::new(),
            changes,
            debouncer: Debouncer::default(),
        }
    }

    /// Watch exactly `folders`: start watching new ones, stop watching the rest.
    ///
    /// # Arguments
    ///
    /// * `folders` - The folders currently shown (duplicates are fine).
    pub fn sync<'a>(&mut self, folders: impl IntoIterator<Item = &'a Path>) {
        let Some(watcher) = self.watcher.as_mut() else {
            return;
        };
        let wanted: HashSet<&Path> = folders.into_iter().collect();
        self.watched.retain(|folder| {
            let keep = wanted.contains(folder.as_path());
            if !keep {
                // The folder may already be gone, in which case so is its watch.
                let _ = watcher.unwatch(folder);
            }
            keep
        });
        for folder in wanted {
            if !self.watched.contains(folder) {
                // Remember failures too (e.g. an unreadable folder), so a refused
                // watch is not retried on every frame.
                let _ = watcher.watch(folder, RecursiveMode::NonRecursive);
                self.watched.insert(folder.to_path_buf());
            }
        }
    }

    /// Collect change notifications and return the watched folders due a refresh.
    ///
    /// # Arguments
    ///
    /// * `now` - The current time (a parameter so the timing can be tested).
    pub fn poll(&mut self, now: Instant) -> Vec<PathBuf> {
        for path in self.changes.try_iter() {
            if self.watched.contains(&path) {
                self.debouncer.note(path, now);
            }
        }
        self.debouncer.take_ready(now)
    }

    /// Whether changes are waiting out the debounce delay (poll again after [`QUIET`]).
    pub fn has_pending(&self) -> bool {
        !self.debouncer.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::thread;

    use super::*;

    #[test]
    fn quiet_folder_is_refreshed_once() {
        let mut debouncer = Debouncer::default();
        let start = Instant::now();
        let folder = PathBuf::from("folder");
        debouncer.note(folder.clone(), start);
        debouncer.note(folder.clone(), start + Duration::from_millis(100));

        assert!(
            debouncer
                .take_ready(start + Duration::from_millis(200))
                .is_empty()
        );
        let ready = debouncer.take_ready(start + Duration::from_millis(100) + QUIET);
        assert_eq!(ready, [folder]);
        assert!(debouncer.is_empty());
    }

    #[test]
    fn busy_folder_is_refreshed_at_least_every_max_wait() {
        let mut debouncer = Debouncer::default();
        let start = Instant::now();
        let folder = PathBuf::from("downloads");
        // A change every 100 ms never leaves a quiet gap...
        for step in 0..=10 {
            debouncer.note(folder.clone(), start + Duration::from_millis(100 * step));
        }
        // ...but the folder is still refreshed once MAX_WAIT has passed.
        assert_eq!(debouncer.take_ready(start + MAX_WAIT), [folder]);
    }

    #[test]
    fn reports_changes_in_watched_folders_only() {
        let watched = tempfile::tempdir().expect("create watched dir");
        let other = tempfile::tempdir().expect("create other dir");
        let mut watcher = FolderWatcher::new(|| {});
        watcher.sync([watched.path()]);

        fs::write(other.path().join("ignored.txt"), b"x").expect("write unwatched");
        fs::write(watched.path().join("new.txt"), b"x").expect("write watched");

        // Notifications arrive asynchronously; poll with the clock pushed past QUIET.
        let deadline = Instant::now() + Duration::from_secs(5);
        let ready = loop {
            let ready = watcher.poll(Instant::now() + QUIET);
            if !ready.is_empty() || Instant::now() > deadline {
                break ready;
            }
            thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(ready, [watched.path().to_path_buf()]);
    }

    #[test]
    fn sync_stops_watching_closed_folders() {
        let first = tempfile::tempdir().expect("create first dir");
        let second = tempfile::tempdir().expect("create second dir");
        let mut watcher = FolderWatcher::new(|| {});
        watcher.sync([first.path(), second.path()]);
        watcher.sync([second.path()]);
        assert_eq!(
            watcher.watched,
            HashSet::from([second.path().to_path_buf()])
        );
    }
}
