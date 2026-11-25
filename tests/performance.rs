//! Performance budgets: hard limits that fail the build when Fast Explorer gets slow.
//!
//! Criterion benchmarks (`cargo bench`) measure precisely and detect small regressions
//! against a saved baseline; these tests instead enforce absolute, user-facing limits.
//! They are `#[ignore]`d because they only mean something in an optimized build, and
//! must run one at a time (`--test-threads=1`): run concurrently, each test's parallel
//! work would slow the others down and the timings would measure contention.
//!
//! ```text
//! cargo test --release --test performance -- --ignored --test-threads=1 --nocapture
//! ```
//!
//! Each budget leaves several times the headroom of the v0.1.0 measurements on a
//! 14-core i5-13600K with NVMe SSD (shown beside each constant), so slower machines pass while
//! a real regression fails. A budget may allow more time on CI (detected through the `CI`
//! variable that GitHub Actions sets), where shared 4-vCPU runners swing widely.

mod support;

use std::time::{Duration, Instant};

use fast_explorer::archive;
use fast_explorer::ops::tree_totals;
use fast_explorer::preview::decode_thumbnail;
use fast_explorer::search::{Matcher, Scope, built_in_search};
use fast_explorer::sort::{SortSpec, sort_entries};
use fast_explorer::thumbnails::THUMBNAIL_SIDE;

/// How to run these tests; shown when they are run the wrong way.
const RUN_COMMAND: &str =
    "cargo test --release --test performance -- --ignored --test-threads=1 --nocapture";

/// Timed runs per budget; the fastest is compared, which filters out OS noise.
const RUNS: usize = 5;

/// A time limit: the local one, and a looser one for shared CI runners.
#[derive(Debug, Clone, Copy)]
struct Budget {
    local: Duration,
    ci: Duration,
}

impl Budget {
    /// The same limit everywhere.
    const fn everywhere(limit: Duration) -> Self {
        Self {
            local: limit,
            ci: limit,
        }
    }

    /// The limit for where the tests are running now.
    fn limit(self) -> Duration {
        // GitHub Actions (like most CI services) sets `CI=true`.
        if std::env::var_os("CI").is_some() {
            self.ci
        } else {
            self.local
        }
    }
}

/// Opening a 20,000-file folder (measured 17 ms; ~44 ms on CI). Well under the
/// ~100-200 ms at which navigation stops feeling instant.
const OPEN_FOLDER_BUDGET: Budget = Budget::everywhere(Duration::from_millis(150));
/// Re-sorting 100,000 entries after a header click (measured 12 ms). Locally it
/// matches the open-folder budget. On GitHub's Windows runners the same code measured
/// 63-158 ms, so CI allows 250 ms: a slow shared runner should not block a release.
const SORT_BUDGET: Budget = Budget {
    local: Duration::from_millis(150),
    ci: Duration::from_millis(250),
};
/// One quick-filter keystroke over 20,000 entries (measured 0.4 ms): must fit in one
/// 60 Hz frame so typing never stutters.
const FILTER_BUDGET: Budget = Budget::everywhere(Duration::from_millis(16));
/// "Get sizes" over 100 folders holding 10,000 files (measured 2 ms; 26 ms in v0.1.0).
const FOLDER_SIZES_BUDGET: Budget = Budget::everywhere(Duration::from_millis(250));
/// Built-in search over 100 folders holding 10,000 files (measured 1.3 ms).
const SEARCH_BUDGET: Budget = Budget::everywhere(Duration::from_millis(250));
/// One thumbnail of a 12-megapixel JPEG (measured 14 ms, down from 37 ms decoding at
/// full size). Each decoding thread fills a screen of photo tiles at this rate.
const THUMBNAIL_BUDGET: Budget = Budget::everywhere(Duration::from_millis(100));
/// Opening a 20,000-file zip (measured 15 ms; only its table of contents is read).
/// It matches the open-folder budget: entering an archive feels like opening a folder.
const OPEN_ARCHIVE_BUDGET: Budget = Budget::everywhere(Duration::from_millis(150));
/// One thumbnail of a 12-megapixel JPEG inside a 20,000-file zip (measured 14 ms):
/// the same budget as on disk, since the archive's table of contents is read once,
/// not per thumbnail.
const ZIPPED_THUMBNAIL_BUDGET: Budget = THUMBNAIL_BUDGET;
/// Copying 1,000 small files (measured 0.42 s; antivirus scanning adds variance).
const COPY_BUDGET: Budget = Budget::everywhere(Duration::from_secs(3));

/// Run `work` [`RUNS`] times and return the fastest duration.
fn best_of(mut work: impl FnMut()) -> Duration {
    best_of_with(|| (), |()| work())
}

/// Like [`best_of`], but each run first gets fresh input from `setup`, untimed.
fn best_of_with<T>(mut setup: impl FnMut() -> T, mut work: impl FnMut(T)) -> Duration {
    (0..RUNS)
        .map(|_| {
            let input = setup();
            let start = Instant::now();
            work(input);
            start.elapsed()
        })
        .min()
        .expect("RUNS is non-zero")
}

/// Fail with a readable message when `measured` exceeds `budget`.
fn assert_within(what: &str, measured: Duration, budget: Budget) {
    // `cfg!` is a compile-time constant; a runtime `if` keeps debug builds compiling
    // while refusing to judge their (meaningless) timings.
    if cfg!(debug_assertions) {
        panic!("performance budgets need an optimized build: {RUN_COMMAND}");
    }
    let budget = budget.limit();
    // Printed (visible with `--nocapture`) so CI logs record every platform's timings.
    eprintln!("{what}: {measured:?} (budget {budget:?})");
    assert!(
        measured <= budget,
        "{what} took {measured:?}, over its budget of {budget:?}"
    );
}

#[test]
#[ignore = "release-only performance budget"]
fn opening_a_large_folder_is_instant() {
    let dir = support::flat_dir();
    let ctx = egui::Context::default();
    let measured = best_of(|| drop(support::loaded_tab(dir.path(), &ctx)));
    assert_within("opening a 20k-file folder", measured, OPEN_FOLDER_BUDGET);
}

#[test]
#[ignore = "release-only performance budget"]
fn sorting_a_huge_listing_is_fast() {
    let dir = support::flat_dir();
    let entries = support::big_listing(dir.path());
    // Each run sorts a fresh unsorted copy; making the copy is not timed.
    let measured = best_of_with(
        || entries.clone(),
        |mut batch| sort_entries(&mut batch, SortSpec::default()),
    );
    assert_within("sorting 100k entries by name", measured, SORT_BUDGET);
}

#[test]
#[ignore = "release-only performance budget"]
fn filter_keystroke_fits_in_a_frame() {
    let dir = support::flat_dir();
    let ctx = egui::Context::default();
    let mut tab = support::loaded_tab(dir.path(), &ctx);
    let measured = best_of(|| {
        let filter = tab.filter_mut();
        filter.clear();
        filter.push_str("report 1");
        tab.rebuild_view();
    });
    assert_within(
        "one filter keystroke over 20k entries",
        measured,
        FILTER_BUDGET,
    );
}

#[test]
#[ignore = "release-only performance budget"]
fn folder_sizes_are_quick() {
    let tree = support::nested_tree();
    let measured = best_of(|| {
        std::hint::black_box(tree_totals(tree.path()));
    });
    assert_within("sizing a 10k-file tree", measured, FOLDER_SIZES_BUDGET);
}

#[test]
#[ignore = "release-only performance budget"]
fn copying_many_small_files_is_quick() {
    let source = support::copy_source();
    let measured = best_of(|| {
        let destination = tempfile::tempdir().expect("create destination");
        support::copy_all(source.path(), destination.path());
    });
    assert_within("copying 1k small files", measured, COPY_BUDGET);
}

#[test]
#[ignore = "release-only performance budget"]
fn built_in_search_is_quick() {
    let tree = support::nested_tree();
    let scope = Scope::Folder(tree.path().to_path_buf());
    let matcher = Matcher::new("file_1");
    let measured = best_of(|| {
        let (sender, receiver) = std::sync::mpsc::channel();
        built_in_search(
            &matcher,
            &scope,
            &sender,
            &std::sync::atomic::AtomicBool::new(false),
        );
        drop(sender);
        std::hint::black_box(receiver.iter().count());
    });
    assert_within("searching a 10k-file tree", measured, SEARCH_BUDGET);
}

#[test]
#[ignore = "release-only performance budget"]
fn opening_a_large_zip_is_quick() {
    let (_dir, path) = support::big_zip();
    let place = archive::locate(&path).expect("an archive");
    let measured = best_of(|| {
        let entries = archive::list(&place).expect("list the archive");
        std::hint::black_box(entries);
    });
    assert_within("opening a 20k-file zip", measured, OPEN_ARCHIVE_BUDGET);
}

#[test]
#[ignore = "release-only performance budget"]
fn photo_thumbnails_inside_zips_are_quick() {
    let (_dir, zip) = support::photo_zip();
    let photo = zip.join("photo.jpg");
    let measured = best_of(|| {
        std::hint::black_box(decode_thumbnail(&photo, THUMBNAIL_SIDE).expect("thumbnail"));
    });
    assert_within(
        "a 12-megapixel JPEG thumbnail in a 20k-file zip",
        measured,
        ZIPPED_THUMBNAIL_BUDGET,
    );
}

#[test]
#[ignore = "release-only performance budget"]
fn photo_thumbnails_are_quick() {
    let (_dir, photo) = support::photo();
    let measured = best_of(|| {
        std::hint::black_box(decode_thumbnail(&photo, THUMBNAIL_SIDE).expect("thumbnail"));
    });
    assert_within("a 12-megapixel JPEG thumbnail", measured, THUMBNAIL_BUDGET);
}
