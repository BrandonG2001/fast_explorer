//! Thumbnails for the thumbnails view: small pictures of images and PDFs, decoded on
//! background threads and kept in a bounded cache of GPU textures.
//!
//! Each frame the listers ask for the thumbnails they are drawing; whatever is not
//! cached yet becomes the workers' to-do list for the next frame, replacing the old
//! one. Scrolling quickly through thousands of photos therefore only decodes what is
//! on screen when the scrolling stops, instead of queuing every file passed on the way.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::SystemTime;

use egui::{ColorImage, TextureHandle, TextureOptions};

use crate::preview::decode_thumbnail;

/// Thumbnails are decoded to fit in this many pixels per side.
pub const THUMBNAIL_SIDE: u32 = 128;
/// Most thumbnails kept at once (128 x 128 RGBA is 64 KB, so about 38 MB).
const MAX_CACHED: usize = 600;

/// A file and its modification time: an edited file gets a new thumbnail.
type Key = (PathBuf, Option<SystemTime>);

/// A decoded thumbnail, or `None` when the file could not be decoded.
type Decoded = (Key, Option<ColorImage>);

/// The workers' to-do list, shared with the UI thread.
#[derive(Debug, Default)]
struct Queue {
    /// Files to decode, most wanted first.
    todo: VecDeque<Key>,
    /// Files a worker is decoding right now (not queued again meanwhile).
    taken: HashSet<PathBuf>,
    /// Set when the cache is dropped, so the workers exit.
    closed: bool,
}

/// The queue plus the condition variable idle workers sleep on.
///
/// A `Mutex` is the right tool here: the UI replaces the whole list each frame and
/// workers remove single items, both brief, and `Condvar` needs a `Mutex`.
#[derive(Debug, Default)]
struct Shared {
    queue: Mutex<Queue>,
    work_available: Condvar,
}

impl Shared {
    /// Lock the queue. A worker that panicked mid-update cannot leave it inconsistent
    /// (every update is a single push, pop or replace), so a poisoned lock is reused.
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What the cache holds for one file.
#[derive(Clone)]
enum Slot {
    /// The thumbnail, uploaded to the GPU.
    Ready(TextureHandle),
    /// The file could not be decoded; not retried until it changes.
    Unavailable,
}

/// The thumbnail cache and its decoding workers.
pub struct Thumbnails {
    /// Cached thumbnails by path, with the modification time they were made from.
    slots: HashMap<PathBuf, (Option<SystemTime>, Slot)>,
    /// Cached paths, oldest first, for eviction.
    order: VecDeque<PathBuf>,
    /// The most thumbnails kept.
    capacity: usize,
    /// Thumbnails asked for this frame but not cached.
    wanted: Vec<Key>,
    /// Whether the last published to-do list was empty (skips needless locking).
    published_empty: bool,
    shared: Arc<Shared>,
    results: Receiver<Decoded>,
}

// egui's `TextureHandle` has no `Debug`, so summarise the cache instead of deriving.
impl std::fmt::Debug for Thumbnails {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Thumbnails")
            .field("cached", &self.slots.len())
            .field("capacity", &self.capacity)
            .field("wanted", &self.wanted.len())
            .finish_non_exhaustive()
    }
}

impl Thumbnails {
    /// Start the cache and one decoding worker per spare CPU core.
    ///
    /// # Arguments
    ///
    /// * `ctx` - egui context, repainted whenever a thumbnail is ready.
    pub fn new(ctx: &egui::Context) -> Self {
        Self::with_capacity(ctx, MAX_CACHED)
    }

    /// Like [`Self::new`], keeping at most `capacity` thumbnails.
    fn with_capacity(ctx: &egui::Context, capacity: usize) -> Self {
        let shared = Arc::new(Shared::default());
        let (sender, results) = mpsc::channel();
        // Leave a core for the UI thread; decoding is CPU-bound.
        let workers = thread::available_parallelism()
            .map_or(1, |cores| cores.get().saturating_sub(1))
            .max(1);
        for _ in 0..workers {
            let shared = Arc::clone(&shared);
            let sender = sender.clone();
            let ctx = ctx.clone();
            thread::spawn(move || work(&shared, &sender, &ctx));
        }
        Self {
            slots: HashMap::new(),
            order: VecDeque::new(),
            capacity,
            wanted: Vec::new(),
            published_empty: true,
            shared,
            results,
        }
    }

    /// Upload the thumbnails the workers finished. Call once per frame, before
    /// drawing.
    ///
    /// # Arguments
    ///
    /// * `ctx` - egui context that owns the textures.
    pub fn poll(&mut self, ctx: &egui::Context) {
        for ((path, modified), image) in self.results.try_iter() {
            let slot = match image {
                Some(image) => Slot::Ready(ctx.load_texture(
                    format!("thumbnail:{}", path.display()),
                    image,
                    TextureOptions::LINEAR,
                )),
                None => Slot::Unavailable,
            };
            if self.slots.insert(path.clone(), (modified, slot)).is_none() {
                self.order.push_back(path);
            }
        }
        while self.order.len() > self.capacity {
            if let Some(oldest) = self.order.pop_front() {
                // Dropping the last `TextureHandle` frees the GPU texture.
                self.slots.remove(&oldest);
            }
        }
    }

    /// The thumbnail of `path`, or `None` while it is being made or if it cannot be.
    /// A missing thumbnail is queued for decoding.
    ///
    /// # Arguments
    ///
    /// * `path` - An image or PDF (see [`crate::preview::has_thumbnail`]).
    /// * `modified` - The file's modification time, to notice edits.
    pub fn get(&mut self, path: &Path, modified: Option<SystemTime>) -> Option<&TextureHandle> {
        // Two lookups: returning a borrow from inside an `if let` and then mutating
        // `self.wanted` after it is a pattern today's borrow checker rejects.
        let cached = self
            .slots
            .get(path)
            .is_some_and(|(made_from, _)| *made_from == modified);
        if !cached {
            self.wanted.push((path.to_path_buf(), modified));
            return None;
        }
        match self.slots.get(path) {
            Some((_, Slot::Ready(texture))) => Some(texture),
            Some((_, Slot::Unavailable)) | None => None,
        }
    }

    /// Hand this frame's missing thumbnails to the workers, replacing what they had
    /// not started yet. Call once per frame, after drawing.
    pub fn publish(&mut self) {
        if self.wanted.is_empty() && self.published_empty {
            return;
        }
        self.published_empty = self.wanted.is_empty();
        let mut queue = self.shared.lock();
        let Queue { todo, taken, .. } = &mut *queue;
        todo.clear();
        todo.extend(
            self.wanted
                .drain(..)
                .filter(|(path, _)| !taken.contains(path)),
        );
        drop(queue);
        self.shared.work_available.notify_all();
    }
}

impl Drop for Thumbnails {
    fn drop(&mut self) {
        self.shared.lock().closed = true;
        self.shared.work_available.notify_all();
    }
}

/// A worker: decode queued files until the cache is dropped.
fn work(shared: &Shared, sender: &Sender<Decoded>, ctx: &egui::Context) {
    loop {
        let key = {
            let mut queue = shared.lock();
            loop {
                if queue.closed {
                    return;
                }
                if let Some(key) = queue.todo.pop_front() {
                    queue.taken.insert(key.0.clone());
                    break key;
                }
                queue = shared
                    .work_available
                    .wait(queue)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };
        let image = decode_thumbnail(&key.0, THUMBNAIL_SIDE);
        let path = key.0.clone();
        // Send before releasing the file, so the UI never queues it again in between.
        if sender.send((key, image)).is_err() {
            return;
        }
        shared.lock().taken.remove(&path);
        ctx.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    /// Ask for `path` every "frame" until its thumbnail is ready or known unavailable.
    fn wait_for(thumbnails: &mut Thumbnails, ctx: &egui::Context, path: &Path) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !thumbnails.slots.contains_key(path) {
            assert!(
                Instant::now() < deadline,
                "no thumbnail for {}",
                path.display()
            );
            thumbnails.poll(ctx);
            let _ = thumbnails.get(path, None);
            thumbnails.publish();
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn png(folder: &Path, name: &str) -> PathBuf {
        let path = folder.join(name);
        image::RgbaImage::new(400, 200)
            .save(&path)
            .expect("write png");
        path
    }

    #[test]
    fn thumbnails_are_decoded_in_the_background() {
        let temp = tempfile::tempdir().expect("create temp dir");
        let path = png(temp.path(), "photo.png");
        let ctx = egui::Context::default();
        let mut thumbnails = Thumbnails::new(&ctx);
        assert!(thumbnails.get(&path, None).is_none(), "not decoded yet");
        wait_for(&mut thumbnails, &ctx, &path);
        let texture = thumbnails.get(&path, None).expect("ready");
        assert_eq!(texture.size(), [128, 64]);
        assert!(
            thumbnails.wanted.is_empty(),
            "a cached thumbnail is not queued"
        );
    }

    #[test]
    fn edited_files_are_decoded_again() {
        let temp = tempfile::tempdir().expect("create temp dir");
        let path = png(temp.path(), "photo.png");
        let ctx = egui::Context::default();
        let mut thumbnails = Thumbnails::new(&ctx);
        wait_for(&mut thumbnails, &ctx, &path);
        let later = Some(SystemTime::now());
        assert!(
            thumbnails.get(&path, later).is_none(),
            "stale thumbnail not used"
        );
        assert_eq!(thumbnails.wanted, vec![(path, later)]);
    }

    #[test]
    fn undecodable_files_are_remembered() {
        let temp = tempfile::tempdir().expect("create temp dir");
        let path = temp.path().join("broken.jpg");
        std::fs::write(&path, "not a jpeg").expect("write");
        let ctx = egui::Context::default();
        let mut thumbnails = Thumbnails::new(&ctx);
        wait_for(&mut thumbnails, &ctx, &path);
        thumbnails.wanted.clear();
        assert!(thumbnails.get(&path, None).is_none());
        assert!(thumbnails.wanted.is_empty(), "not retried");
    }

    #[test]
    fn the_oldest_thumbnails_are_evicted() {
        let temp = tempfile::tempdir().expect("create temp dir");
        let paths: Vec<PathBuf> = (0..3)
            .map(|index| png(temp.path(), &format!("{index}.png")))
            .collect();
        let ctx = egui::Context::default();
        let mut thumbnails = Thumbnails::with_capacity(&ctx, 2);
        for path in &paths {
            wait_for(&mut thumbnails, &ctx, path);
        }
        assert_eq!(thumbnails.slots.len(), 2);
        assert!(!thumbnails.slots.contains_key(&paths[0]), "oldest evicted");
    }

    #[test]
    fn only_the_latest_frame_is_queued() {
        let ctx = egui::Context::default();
        let mut thumbnails = Thumbnails::with_capacity(&ctx, 10);
        // Close the queue first so the workers exit and nothing is taken off it.
        thumbnails.shared.lock().closed = true;
        thumbnails.shared.work_available.notify_all();
        for name in ["a.png", "b.png"] {
            let _ = thumbnails.get(Path::new(name), None);
        }
        thumbnails.publish();
        let _ = thumbnails.get(Path::new("c.png"), None);
        thumbnails.publish();
        let todo: Vec<PathBuf> = thumbnails
            .shared
            .lock()
            .todo
            .iter()
            .map(|k| k.0.clone())
            .collect();
        assert_eq!(
            todo,
            vec![PathBuf::from("c.png")],
            "scrolled-past files dropped"
        );
    }
}
