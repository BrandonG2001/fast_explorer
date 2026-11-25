//! Fixtures shared by the performance budget tests and the criterion benchmarks.
//!
//! Benchmarks pull this file in with `#[path = "../tests/support/mod.rs"]`, so the
//! same folder shapes are measured in both places.

// Each consumer (tests, benches) uses a different subset of these helpers.
#![allow(dead_code)]

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use fast_explorer::entry::{FileEntry, list_directory};
use fast_explorer::ops::{ConflictPolicy, OpHandle, Operation, TransferKind};
use fast_explorer::pane::{LoadState, Tab};
use fast_explorer::sort::SortSpec;
use rayon::iter::{IntoParallelIterator, ParallelIterator};
use tempfile::TempDir;

/// Files in the flat "large folder" fixture.
pub const FLAT_FILES: usize = 20_000;
/// Entries in the in-memory listing used for sort benchmarks (a very large folder).
pub const BIG_LISTING: usize = 100_000;
/// Sub-folders in the nested-tree fixture.
pub const TREE_DIRS: usize = 100;
/// Files in each sub-folder of the nested-tree fixture.
pub const TREE_FILES_PER_DIR: usize = 100;
/// Files copied by the copy benchmark.
pub const COPY_FILES: usize = 1_000;
/// Width and height of the photo fixture: 12 megapixels, a typical camera photo.
pub const PHOTO_SIZE: (u32, u32) = (4_000, 3_000);

/// Write a zip at `path` holding `files` (name, contents), deflate-compressed.
pub fn write_zip(path: &Path, files: &[(&str, &[u8])]) {
    use std::io::Write;
    let mut writer = zip::ZipWriter::new(File::create(path).expect("create zip"));
    for (name, contents) in files {
        writer
            .start_file(*name, zip::write::SimpleFileOptions::default())
            .expect("start zip member");
        writer.write_all(contents).expect("write zip member");
    }
    writer.finish().expect("finish zip");
}

/// A zip of [`FLAT_FILES`] empty files: most at its root, every twentieth in one of
/// [`TREE_DIRS`] folders, like a large photo or source archive.
pub fn big_zip() -> (TempDir, PathBuf) {
    big_zip_with(&[])
}

/// [`big_zip`] plus a [`photo`] stored as `photo.jpg`, to time thumbnails of
/// photos inside a large archive.
pub fn photo_zip() -> (TempDir, PathBuf) {
    let (_photo_dir, photo) = photo();
    let jpeg = fs::read(&photo).expect("read photo");
    big_zip_with(&[("photo.jpg", &jpeg)])
}

/// Write the [`big_zip`] entries, then `extra` (name, contents), stored uncompressed.
fn big_zip_with(extra: &[(&str, &[u8])]) -> (TempDir, PathBuf) {
    use std::io::{BufWriter, Write};
    let temp = tempfile::tempdir().expect("create temp dir");
    let path = temp.path().join("big.zip");
    let file = BufWriter::new(File::create(&path).expect("create zip"));
    let mut writer = zip::ZipWriter::new(file);
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for index in 0..FLAT_FILES {
        let name = if index % 20 == 0 {
            format!("folder_{}/{}", index % TREE_DIRS, file_name(index))
        } else {
            file_name(index)
        };
        writer.start_file(name, stored).expect("start zip member");
    }
    for (name, contents) in extra {
        writer.start_file(*name, stored).expect("start zip member");
        writer.write_all(contents).expect("write zip member");
    }
    writer.finish().expect("finish zip");
    (temp, path)
}

/// Realistic, varied name for file number `index`: mixed case, embedded numbers
/// (so natural sorting has work to do) and several extensions.
fn file_name(index: usize) -> String {
    match index % 4 {
        0 => format!("file_{index}.txt"),
        1 => format!("Report {index} final.pdf"),
        2 => format!("IMG_{index:06}.jpg"),
        _ => format!("notes-{}-{index}.md", index % 97),
    }
}

/// Create `count` files in `dir` in parallel, with sizes spread from 0 to 4 KiB.
///
/// `set_len` sizes a file without writing its bytes, so fixtures build quickly.
fn create_files(dir: &Path, count: usize) {
    (0..count).into_par_iter().for_each(|index| {
        let file = File::create(dir.join(file_name(index))).expect("create fixture file");
        file.set_len((index % 4096) as u64)
            .expect("size fixture file");
    });
}

/// A folder with [`FLAT_FILES`] files plus one sub-folder per 20 files.
pub fn flat_dir() -> TempDir {
    let temp = tempfile::tempdir().expect("create temp dir");
    create_files(temp.path(), FLAT_FILES);
    (0..FLAT_FILES / 20).into_par_iter().for_each(|index| {
        fs::create_dir(temp.path().join(format!("Folder {index}"))).expect("create fixture dir");
    });
    temp
}

/// A tree of [`TREE_DIRS`] folders holding [`TREE_FILES_PER_DIR`] files each.
pub fn nested_tree() -> TempDir {
    let temp = tempfile::tempdir().expect("create temp dir");
    (0..TREE_DIRS).into_par_iter().for_each(|index| {
        let dir = temp.path().join(format!("dir_{index}"));
        fs::create_dir(&dir).expect("create tree dir");
        create_files(&dir, TREE_FILES_PER_DIR);
    });
    temp
}

/// A folder of [`COPY_FILES`] small files to copy.
pub fn copy_source() -> TempDir {
    let temp = tempfile::tempdir().expect("create temp dir");
    create_files(temp.path(), COPY_FILES);
    temp
}

/// An in-memory listing of [`BIG_LISTING`] entries, built by repeating a real listing
/// of `dir` (listing 100,000 real files would make every run slow to set up).
pub fn big_listing(dir: &Path) -> Vec<FileEntry> {
    let listing = list_directory(dir).expect("list fixture dir");
    listing.iter().cycle().take(BIG_LISTING).cloned().collect()
}

/// Copy every file in `source` into `destination` through the same background
/// [`OpHandle`] path the UI uses, blocking until it finishes.
pub fn copy_all(source: &Path, destination: &Path) {
    let sources = fs::read_dir(source)
        .expect("read copy source")
        .map(|entry| entry.expect("read entry").path())
        .collect();
    let operation = Operation::Transfer {
        kind: TransferKind::Copy,
        sources,
        destination: destination.to_path_buf(),
        policy: ConflictPolicy::Overwrite,
    };
    // The worker calls `notify` once, after its report is ready.
    let (done_sender, done) = mpsc::channel();
    let handle = OpHandle::spawn(operation, move || {
        let _ = done_sender.send(());
    });
    done.recv().expect("copy worker finished");
    let report = handle.try_finish().expect("report is ready after notify");
    assert!(report.errors.is_empty(), "copy failed: {:?}", report.errors);
}

/// Open a tab on `dir` and block until its background load completes.
pub fn loaded_tab(dir: &Path, ctx: &egui::Context) -> Tab {
    let mut tab = Tab::new(dir.to_path_buf(), SortSpec::default(), true, ctx);
    let deadline = Instant::now() + Duration::from_secs(60);
    // `poll` also reports partial results of a slow listing, so wait for the
    // load state to settle rather than for the first change.
    tab.poll();
    while *tab.state() == LoadState::Loading {
        tab.poll();
        assert!(Instant::now() < deadline, "fixture listing did not load");
        std::thread::yield_now();
    }
    tab
}

/// A 12-megapixel JPEG with a colour gradient (so it does not compress to nothing),
/// for measuring how long a thumbnail of a typical photo takes.
pub fn photo() -> (TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().expect("create temp dir");
    let path = dir.path().join("photo.jpg");
    let (width, height) = PHOTO_SIZE;
    // The gradient wraps every 256 pixels; `as u8` keeps the low 8 bits.
    let image = image::RgbImage::from_fn(width, height, |x, y| {
        image::Rgb([x as u8, y as u8, (x ^ y) as u8])
    });
    image.save(&path).expect("write photo");
    (dir, path)
}
