//! Criterion benchmarks for the operations that decide whether Fast Explorer feels fast.
//!
//! Run with `cargo bench`. Save a baseline with `cargo bench -- --save-baseline main`,
//! then compare later work against it with `cargo bench -- --baseline main`; criterion
//! prints the change for each benchmark and flags statistically significant regressions.
//! HTML reports land in `target/criterion/report/index.html`.

#[path = "../tests/support/mod.rs"]
mod support;

use std::hint::black_box;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use criterion::{BatchSize, Criterion, Throughput, criterion_group, criterion_main};
use fast_explorer::archive;
use fast_explorer::entry::list_directory;
use fast_explorer::ops::tree_totals;
use fast_explorer::preview::decode_thumbnail;
use fast_explorer::search::{Matcher, Scope, built_in_search};
use fast_explorer::sort::{SortColumn, SortSpec, natural_cmp, sort_entries};
use fast_explorer::thumbnails::THUMBNAIL_SIDE;

/// Reading a large folder: the cost behind every navigation.
fn bench_listing(c: &mut Criterion) {
    let dir = support::flat_dir();
    let ctx = egui::Context::default();
    let mut group = c.benchmark_group("listing");
    // Throughput makes criterion report entries per second as well as time.
    group.throughput(Throughput::Elements(support::FLAT_FILES as u64));
    group.bench_function("list_directory_20k", |b| {
        b.iter(|| list_directory(black_box(dir.path())).expect("list"));
    });
    // End to end: background thread, listing, sorting and the first view build.
    group.bench_function("open_tab_20k", |b| {
        b.iter(|| support::loaded_tab(black_box(dir.path()), &ctx));
    });
    group.finish();
}

/// Sorting a very large folder by each column.
fn bench_sorting(c: &mut Criterion) {
    let dir = support::flat_dir();
    let entries = support::big_listing(dir.path());
    let mut group = c.benchmark_group("sort_100k");
    group.throughput(Throughput::Elements(entries.len() as u64));
    for (column, name) in [
        (SortColumn::Name, "name"),
        (SortColumn::Size, "size"),
        (SortColumn::Kind, "type"),
        (SortColumn::Modified, "modified"),
    ] {
        let spec = SortSpec {
            column,
            descending: false,
        };
        // `iter_batched` clones a fresh unsorted copy outside the timed section, so
        // every iteration sorts the same input instead of already-sorted data.
        group.bench_function(name, |b| {
            b.iter_batched(
                || entries.clone(),
                |mut batch| sort_entries(&mut batch, spec),
                BatchSize::LargeInput,
            );
        });
    }
    group.finish();
}

/// The natural-order string comparison at the heart of name sorting.
fn bench_natural_cmp(c: &mut Criterion) {
    let pairs = [
        ("file2.txt", "file10.txt"),
        ("report 2026-11-23 final.pdf", "report 2026-11-23 draft.pdf"),
        ("img_000123.jpg", "img_000124.jpg"),
        ("ünïcode name 7", "ünïcode name 70"),
    ];
    c.bench_function("natural_cmp/4_pairs", |b| {
        b.iter(|| {
            for (left, right) in pairs {
                black_box(natural_cmp(black_box(left), black_box(right)));
            }
        });
    });
}

/// Typing in the quick filter: the view is rebuilt on every keystroke.
fn bench_filter(c: &mut Criterion) {
    let dir = support::flat_dir();
    let ctx = egui::Context::default();
    let mut tab = support::loaded_tab(dir.path(), &ctx);
    let mut group = c.benchmark_group("filter_20k");
    group.throughput(Throughput::Elements(support::FLAT_FILES as u64));
    for (needle, name) in [("report 1", "matching_text"), ("", "cleared")] {
        group.bench_function(name, |b| {
            b.iter(|| {
                let filter = tab.filter_mut();
                filter.clear();
                filter.push_str(needle);
                tab.rebuild_view();
            });
        });
    }
    group.finish();
}

/// "Get sizes" on a folder tree with 10,000 files.
fn bench_folder_sizes(c: &mut Criterion) {
    let tree = support::nested_tree();
    let mut group = c.benchmark_group("folder_sizes");
    group.throughput(Throughput::Elements(
        (support::TREE_DIRS * support::TREE_FILES_PER_DIR) as u64,
    ));
    group.bench_function("tree_totals_10k_files", |b| {
        b.iter(|| tree_totals(black_box(tree.path())));
    });
    group.finish();
}

/// The built-in search (used on Linux, and on Windows without Everything) over a
/// tree of 100 folders and 10,000 files.
fn bench_search(c: &mut Criterion) {
    let tree = support::nested_tree();
    let scope = Scope::Folder(tree.path().to_path_buf());
    let matcher = Matcher::new("file_1");
    let mut group = c.benchmark_group("search");
    group.throughput(Throughput::Elements(
        (support::TREE_DIRS * support::TREE_FILES_PER_DIR) as u64,
    ));
    group.bench_function("built_in_10k_files", |b| {
        b.iter(|| {
            let (sender, receiver) = std::sync::mpsc::channel();
            built_in_search(&matcher, &scope, &sender, &AtomicBool::new(false));
            drop(sender);
            black_box(receiver.iter().map(|batch| batch.len()).sum::<usize>())
        });
    });
    group.finish();
}

/// One thumbnail of a 12-megapixel JPEG (decoding dominates).
fn bench_thumbnail(c: &mut Criterion) {
    let (_dir, photo) = support::photo();
    let mut group = c.benchmark_group("thumbnail");
    group.sample_size(20);
    group.bench_function("jpeg_12mp", |b| {
        b.iter(|| black_box(decode_thumbnail(&photo, THUMBNAIL_SIDE)));
    });
    let (_zip_dir, zip) = support::photo_zip();
    let zipped = zip.join("photo.jpg");
    group.bench_function("jpeg_12mp_in_20k_zip", |b| {
        b.iter(|| black_box(decode_thumbnail(&zipped, THUMBNAIL_SIDE)));
    });
    group.finish();
}

/// Listing the root of a 20,000-file zip from its central directory.
fn bench_archive_listing(c: &mut Criterion) {
    let (_dir, path) = support::big_zip();
    let place = archive::locate(&path).expect("an archive");
    c.bench_function("archive/list_20k_zip", |b| {
        b.iter(|| black_box(archive::list(&place).expect("list the archive")));
    });
}

/// Copying many small files through the background operation path.
fn bench_copy(c: &mut Criterion) {
    let source = support::copy_source();
    let mut group = c.benchmark_group("copy");
    // Disk I/O is slow and noisy: fewer, longer samples give steadier numbers.
    group.sample_size(10);
    group.measurement_time(Duration::from_secs(20));
    group.throughput(Throughput::Elements(support::COPY_FILES as u64));
    group.bench_function("1k_small_files", |b| {
        b.iter_batched(
            || tempfile::tempdir().expect("create destination"),
            |destination| support::copy_all(source.path(), destination.path()),
            BatchSize::PerIteration,
        );
    });
    group.finish();
}

criterion_group!(
    benches,
    bench_listing,
    bench_sorting,
    bench_natural_cmp,
    bench_filter,
    bench_folder_sizes,
    bench_search,
    bench_thumbnail,
    bench_archive_listing,
    bench_copy
);
criterion_main!(benches);
