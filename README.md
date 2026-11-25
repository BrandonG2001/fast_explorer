# Fast Explorer

A fast, keyboard-friendly, dual-pane file manager written in Rust, inspired by
[Directory Opus](https://www.gpsoft.com.au/). It runs natively on Windows and Linux
(x86-64 and ARM64) using [egui](https://github.com/emilk/egui) with GPU rendering.

## Features

- **Dual listers** side by side with a draggable splitter (or a single lister).
- **Tabs** in each lister, with back/forward history per tab; drag tabs to reorder
  them or move them to the other lister.
- **Breadcrumb path bar**: click a segment to jump there, or click the empty space
  after it (Ctrl+L) to type a path.
- **Drag and drop** between listers, folders and the sidebar (Ctrl copies, Shift
  moves), and from other programs into a lister.
- **File clipboard**: Ctrl+C / Ctrl+X / Ctrl+V work with Explorer and Linux file
  managers in both directions.
- **Preview pane** (Alt+P) for images, PDFs (first page), text files and folders.
- **Zip archives** open like folders (read-only): browse them with previews and
  thumbnails, open files from them, and copy files and folders out with F5, paste
  or drag.
- **Search** (Ctrl+Shift+F): words or wildcards, in the current folder tree or
  everywhere; uses Everything on Windows when it is running, otherwise a built-in
  parallel search.
- **Batch rename** (Ctrl+Shift+R): find/replace or numbered templates, with a
  live preview.
- **Layouts**: stacked or side-by-side listers, movable sidebar and preview, and
  saved named layouts.
- **Live refresh**: listers update by themselves when files change outside the app.
- **Quick filter** (Ctrl+F) that narrows the listing as you type.
- **Find-as-you-type**: type letters in a lister to jump to the first matching name.
- **Sidebar** with favorites and a folder tree that expands to the current folder.
- **Configurable columns** (right-click a header): Name, Size, Type, Modified,
  Created and Attributes.
- **Natural sorting** (`file2` before `file10`), folders first, by name/size/type/date.
- **Background file operations** with progress bars and cancel buttons: copy, move,
  delete to recycle bin/trash, permanent delete. Folder trees are copied in parallel.
- **Conflict handling** for copy/move: ask for each conflict (with "apply to all"),
  keep both (`name (2).txt`), overwrite / merge, or skip.
- **Undo** (Ctrl+Z) for moves and renames.
- **Get sizes** (Ctrl+G) calculates folder sizes in parallel.
- **Settings window** (Ctrl+,): theme, conflict policy, trash confirmation, start
  folder, text size.
- **Themes**: Dark (default), Light, Dark Blue and Gray.
- **Zoom** with Ctrl+mouse wheel or Ctrl +/-.
- Session (tabs, theme, zoom, favorites, layout) is restored on the next start.

## Installing

Each [GitHub release](https://github.com/BrandonG2001/fast_explorer/releases) has:

| Download | Platform | Notes |
|---|---|---|
| `fast_explorer-vX.Y.Z-windows-x86_64-setup.exe` | Windows x86-64 | Installs for you alone without an administrator prompt (or for all users, if you choose), adds a Start menu entry and an uninstaller. It is not code-signed, so Windows SmartScreen asks once: choose "More info", then "Run anyway". |
| `fast-explorer_X.Y.Z_amd64.deb` / `_arm64.deb` | Debian, Ubuntu and derivatives | `sudo apt install ./fast-explorer_*.deb`; adds `fast-explorer` and a menu entry. |
| `.zip` / `.tar.gz` | All | Portable: unpack anywhere and run the executable inside. |

Settings live in `%APPDATA%\Fast Explorer` on Windows and `~/.local/share/fastexplorer`
on Linux, and are kept when the app is uninstalled.

## Building

Requires a recent stable Rust toolchain (edition 2024).

```sh
cargo build --release
./target/release/fast_explorer      # fast_explorer.exe on Windows
```

On Linux, the usual desktop libraries for X11 or Wayland must be installed
(e.g. `libxkbcommon`, `libwayland`, `libGL`).

The Windows executable gets its icon embedded at build time from `assets/icon.ico`;
the window icon on all platforms comes from `assets/icon.png`.

## Keyboard shortcuts

| Keys | Action |
|---|---|
| Enter / double-click | Open folder or file |
| Ctrl+Enter | Open folder in the other lister |
| Backspace, Alt+Up | Parent folder |
| Alt+Left / Alt+Right | Back / forward |
| Tab | Switch lister |
| Arrows, PgUp/PgDn, Home/End | Move cursor (Shift extends, Ctrl moves without selecting) |
| Space / Insert | Toggle selection |
| Ctrl+A / Ctrl+Shift+A | Select all / none |
| F2 | Rename in place (Enter confirms, Escape cancels) |
| F5 / F6 | Copy / move to the other lister |
| F7 | New folder |
| Delete, F8 | Delete to recycle bin / trash |
| Shift+Delete, Shift+F8 | Delete permanently |
| Ctrl+G | Get folder sizes |
| Ctrl+R | Refresh |
| Ctrl+T / Ctrl+W / Ctrl+Tab | New / close / next tab |
| Ctrl+U | Swap listers |
| Ctrl+M | Show the same folder in the other lister |
| Ctrl+L / Ctrl+F | Edit path / quick filter (Escape clears it) |
| Ctrl+D | Add current folder to favorites |
| Ctrl+Shift+C | Copy selected paths |
| Ctrl+Z | Undo the last move or rename |
| Ctrl+, | Settings |
| Ctrl+Shift+F | Search |
| Ctrl+Shift+R | Batch rename |
| Ctrl+C / Ctrl+X / Ctrl+V | Copy / cut / paste files via the system clipboard |
| Ctrl+H | Show hidden files |
| Ctrl+Shift+D / Ctrl+Shift+B | Toggle dual listers / sidebar |
| Alt+P | Toggle the preview pane |
| Alt+T | Thumbnails view for the current folder and its subfolders, remembered (arrows move by tile and row) |
| F1 | Keyboard shortcuts (view and change them) |

These are the defaults. Press **F1** (or the **Shortcuts** toolbar button) to change
them: click a command's keys, press the new combination (Escape cancels), and confirm
with OK. A combination already used by another command is moved, and the window says
from which one; **Reset** restores a command's defaults.

The toolbar's command buttons are chosen in **Layout > Customize toolbar...**: tick the
commands to show, and order them with Left / Right.

## Project layout

| File | Purpose |
|---|---|
| `src/main.rs` | Entry point, window setup and icon (thin wrapper over the library) |
| `src/lib.rs` | Library root, so benchmarks and tests run the application's own code |
| `src/app.rs` | Application state, command dispatch, toolbars, keyboard handling |
| `src/lister.rs` | Drawing a lister: tabs, path bar, filter, file table, status |
| `src/search.rs` | Search engines: Everything SDK bindings and built-in parallel search |
| `src/search_panel.rs` | Search panel UI |
| `src/bundled.rs` | Locates the native libraries shipped beside the executable |
| `vendor/everything/` | Everything SDK DLL (MIT) loaded at run time on Windows |
| `src/preview.rs` | Preview pane and its background loader |
| `src/pane.rs` | Lister/tab state: history, async loading, filter, sort, selection |
| `src/entry.rs` | Directory entries and parallel directory listing |
| `src/archive.rs` | Zip archives as read-only folders: listing, reading files for previews, parallel extraction |
| `src/ops.rs` | Copy/move/delete/rename/new folder and folder sizes |
| `src/sidebar.rs` | Favorites and the lazy folder tree |
| `src/watch.rs` | Live refresh: folder watching and debouncing |
| `src/batch_rename.rs` | Batch rename: name rules, checks, two-phase apply |
| `src/clipboard.rs` | File and text clipboard |
| `src/thumbnails.rs` | Thumbnail cache and background decoding workers |
| `src/command.rs` | Command enum, default shortcuts and the customizable keymap |
| `src/dialog.rs` | Modal dialogs |
| `src/dnd.rs` | Drag-and-drop targets and copy/move rules |
| `src/sort.rs` | Natural sort and column sorting |
| `src/theme.rs` | Colour themes |
| `src/settings.rs` | Persisted settings |
| `src/format.rs` | Size, date and path formatting |
| `src/error.rs` | Error types |
| `benches/core.rs` | Criterion benchmarks |
| `tests/gui.rs` | GUI tests (egui_kittest) driving the real app headlessly |
| `tests/performance.rs` | Performance budget tests |
| `tests/support/` | Fixture generators shared by benchmarks and budgets |
| `.github/` | CI, benchmark and release workflows (see below) |
| `packaging/` | Windows installer (Inno Setup) and Debian package scripts |

## Development

PDF previews need the PDFium library; fetch it once into `vendor/pdfium/`
(git-ignored) with `bash .github/scripts/fetch-pdfium.sh win-x64` (or `linux-x64`,
`linux-arm64`). Without it the app runs normally and reports that PDF previews are
unavailable.


```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

## Performance

Speed is checked in two complementary ways.

**Benchmarks** (`benches/core.rs`, [criterion](https://github.com/bheisler/criterion.rs))
measure precisely and detect regressions against a saved baseline:

```sh
cargo bench -- --save-baseline main   # record a baseline (e.g. on main)
cargo bench -- --baseline main        # compare your branch against it
```

Criterion reports the change for each benchmark and flags significant regressions.
HTML reports are written to `target/criterion/report/index.html`.

**Budgets** (`tests/performance.rs`) are hard pass/fail limits on what users feel.
They only run in an optimized build:

```sh
cargo test --release --test performance -- --ignored --test-threads=1 --nocapture
```

| Scenario | Measured | Budget |
|---|---|---|
| Open a folder of 20,000 files (list, sort, show) | 18.6 ms | 150 ms |
| Sort 100,000 entries | 12 ms | 150 ms (250 ms on CI) |
| One quick-filter keystroke over 20,000 entries | 0.37 ms | 16 ms (one 60 Hz frame) |
| Folder sizes for 100 folders / 10,000 files | 1.06 ms (26 ms in v0.1.0) | 250 ms |
| Built-in search over 10,000 files | 1.3 ms | 250 ms |
| Copy 1,000 small files | 462 ms | 3 s |

Measured on Windows 11, Intel i5-13600K (14 cores / 20 threads), NVMe SSD, release build. Budgets leave
headroom for slower machines; the sort budget allows more on CI, where shared runners
measured the same code at 63-158 ms. On Linux, `cargo bench` needs a C compiler
(criterion builds a small helper).

## Continuous integration

GitHub Actions runs three workflows, all sharing one setup step
(`.github/actions/setup`: toolchain, Linux GUI libraries, dependency cache).

| Workflow | Runs on | What it does |
|---|---|---|
| `ci.yml` | Every push to `main`/`master` and every pull request | `cargo fmt --check`, then on Windows x86-64, Linux x86-64 and Linux ARM64: clippy (`-D warnings`, benchmarks included), all tests, docs (`-D warnings`) and the performance budgets |
| `bench.yml` | Push to `main`/`master`, or run manually | Full criterion suite on Windows and Linux; HTML reports are kept 90 days as `criterion-*` artifacts |
| `release.yml` | Pushing a `v*` tag, or by hand | Checks the tag matches `Cargo.toml`, runs all of CI, builds the three platforms, then builds and smoke-tests (installs, checks, uninstalls) the Windows installer and the Debian packages, and publishes them with the `.zip` / `.tar.gz` packages as a GitHub release. Run by hand, it builds and tests the packages without publishing. |

To release, bump `version` in `Cargo.toml`, move the CHANGELOG's Unreleased notes
under the new version, commit, then:

```sh
git tag v0.2.0
git push origin v0.2.0
```
