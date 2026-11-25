# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project uses
[Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.4.0] - 2026-11-25

### Added

- GUI tests with egui_kittest (`tests/gui.rs`): the real app is driven headlessly
  through its accessibility tree (listing, quick filter, new folder, inline rename
  confirm and cancel, settings window).

- Search (Ctrl+Shift+F, or the toolbar): a panel under the listers that finds files
  by words or wildcards (`*.rs`, `img_??.jpg`) in the current folder tree or
  everywhere. On Windows it queries Everything when Everything is running (thousands
  of results in milliseconds); otherwise a built-in parallel search walks the tree.
  Results stream in, are capped at 10,000, and clicking one reveals it in the lister.
- "Get sizes" is quick, then checked: folder sizes from Everything's index (when
  "Index folder size" is enabled) appear at once, then every folder is measured in
  the background and any size that differs by more than 0.5% is corrected, with the
  status bar saying how many were.
- Search results that no longer exist on disk (an out-of-date index) are dropped.
- Batch rename (Ctrl+Shift+R, or the row menu) for the selection: find and replace
  (optionally case-sensitive) or a template with `[N]` counter, `[S]` name, `[E]`
  extension and `[F]` full name. A live preview flags invalid, duplicate and
  already-taken names; renaming goes through temporary names so swaps work, rolls
  back on failure, and is undone with one Ctrl+Z.
- Layout menu: stack the listers (one above the other) instead of side by side,
  put the sidebar on the right, put the preview pane at the bottom, and save the
  whole arrangement (panels, placement and tabs) as a named layout to switch back to
  later. Each panel placement remembers its own size.
- PDF previews: the preview pane renders a PDF's first page with PDFium (Chrome's PDF
  engine), shipped with every package (pinned release, SHA-256 verified, with all of
  its component licenses in `licenses/pdfium`).
- Windows packages include the Everything SDK DLL (MIT licensed, signed by voidtools).
- Custom keyboard shortcuts: the Help window (now F1, "Shortcuts") lists every
  command and lets you record new keys, remove them, or reset to the defaults. Taking
  a combination from another command moves it and says so. Menus, buttons and the
  list all show the current keys, and changes are saved with the settings.
- Thumbnails view (Alt+T, or the toolbar), remembered per folder; subfolders follow
  their nearest switched parent (details when there is none), so a photo folder and
  everything under it use tiles while its parent keeps details: a grid of tiles showing a
  picture of each image and the first page of each PDF, with large glyphs for
  everything else. Tiles select, open, drag, drop, rename and have the same menus as
  table rows; arrow keys move by tile and by row. Thumbnails are decoded on
  background threads, only for tiles on screen (scrolling past thousands of photos
  queues nothing), and cached (up to 600) until the file changes.
- JPEG thumbnails decode at reduced scale: a 12-megapixel photo takes 18 ms instead
  of 37 ms (new benchmark and a 100 ms performance budget).
- Custom toolbar: Layout > Customize toolbar chooses which command buttons the
  toolbar shows and in what order.
- Installers: a Windows setup program (per-user by default, no administrator
  prompt; Start menu entry and uninstaller) and Debian packages for x86-64 and
  ARM64 (menu entry, icon, `fast-explorer` command). Releases smoke-test both by
  installing, checking and uninstalling them. The window now reports the
  `fast-explorer` app id, so Linux desktops show its menu icon for it; settings
  stay where they were.
- Zip archives open like folders (Enter or double-click), read-only. Only the zip's
  table of contents is read, so a 20,000-file archive opens in about 15 ms (new
  benchmark and a 150 ms performance budget); folder sizes inside show at once.
  Copy files and folders out with F5, paste or drag (decompressed in parallel, with
  the usual conflict handling); opening a file extracts it to a private temp folder
  that is removed when the app closes. Moving, renaming, deleting or adding items
  inside an archive is refused with a message, and names that would escape the
  destination folder (`../`) are never extracted.
- Previews and thumbnails work inside zip archives: images, PDFs and text are read
  straight from the archive into memory. The archive read last stays open (until it
  changes on disk), so a grid of photo tiles reads its table of contents once; a
  12-megapixel photo's thumbnail takes 14 ms inside a 20,000-file zip, as on disk
  (new benchmark and performance budget).
- Thumbnails and image previews read each file in one go rather than in small
  pieces: a 12-megapixel photo's thumbnail now takes 14 ms instead of 18 ms.

### Fixed

- An empty search query no longer lists every file (with Everything) or nothing
  (built-in): it simply does not search.
- The preview pane no longer shrinks to one line when nothing is selected.
- Images whose extension does not match their content (e.g. a PNG named `.jpg`)
  now preview: the format is recognised from the file itself.
- The preview pane at the bottom no longer creeps up to the top of the window while
  showing a file: it grew by a few pixels on every repaint.
- The toolbar's theme selector had no accessible name (screen readers announced an
  unnamed combo box); it is now labelled "Theme".

### Changed

- Shortcuts are matched most-modifiers-first, so a Shift or Ctrl+Shift combination
  can never be shadowed by the same key without Shift, whatever the user binds.

- The sort performance budget allows 250 ms on CI (still 150 ms locally): GitHub's
  shared Windows runners measured identical code at 63-158 ms, which could block a
  release on runner noise alone.

- Slow folders (network shares, huge folders on spinning disks) fill in while they
  load: entries read so far appear every 150 ms, sorted, and can be selected right
  away. Folders read within 150 ms still appear all at once, so opening a local
  20,000-file folder is unchanged (16 ms). Refreshes keep the current listing until
  the new one is complete, so it never shrinks and regrows.
- The sidebar's folder tree reads expanded folders in the background (with a
  spinner) instead of on the UI thread, so expanding a slow network folder no
  longer freezes the window. It also reads only entry types, skipping the
  per-file `stat` call a full listing makes on Linux.

## [0.3.0] - 2026-11-24

### Added

- Live refresh: listers and the folder tree update when files change outside the
  app. Bursts of changes are coalesced (refresh after 250 ms of quiet, or at least
  once a second while a folder keeps changing); selection and cursor are kept.
- Drag and drop: drag files onto the other lister, a folder row, or a folder in the
  sidebar tree or favorites. Ctrl copies, Shift moves; otherwise items move within a
  drive and copy across drives. Files dropped from other programs are copied in.
- Preview pane (Alt+P or the toolbar): images (PNG, JPEG, GIF, BMP, WebP, ICO,
  scaled to fit), the first 64 KB of text files, and summaries of folders and binary
  files. A single background worker always skips to the newest file.
- File clipboard: Ctrl+C / Ctrl+X / Ctrl+V copy, cut and paste files through the
  system clipboard in the format other file managers use, so files move between
  Fast Explorer and Explorer (or a Linux file manager) both ways. Pasting what was
  cut in Fast Explorer moves it; anything else is copied.
- Rename in place: F2 edits the name in its row with the name (without extension)
  pre-selected; Enter or clicking elsewhere confirms, Escape cancels. Replaces the
  rename dialog.
- Symbolic links are shown as links: italic names, an arrow on the icon, and the type
  "Link", "Folder link" or, in red, "Broken link".
- Free space on the drive in each lister's status line.
- The window title shows the active folder.
- Escape clears the quick filter.
- Right-clicking empty space offers New folder, Paste, Select all and Refresh.
- Column widths are remembered between sessions (the splitter already was).
- Configurable columns: right-click a column header to show or hide columns or move
  them left or right; new Created and Attributes columns (Windows attribute letters,
  Unix permissions), both sortable. The layout is saved and shared by both listers.
- Drag tabs to reorder them, or onto the other lister's tab strip to move them there.
- Settings window (Ctrl+, or the toolbar): theme, default conflict policy, whether to
  confirm moving items to the trash (permanent deletes always ask), a start folder
  that replaces session restore, and text size independent of zoom.

### Changed

- File names use the theme's strong text colour, easier to read than egui's grey.
- Dates are formatted the first time a row is shown instead of for every entry at
  load: opening a 20,000-file folder is 14% faster than in 0.2.0 despite the new
  Created column (listing alone: 24% faster).

### Fixed

- The clipboard never worked: "Copy path" (Ctrl+Shift+C) did nothing, and text could
  not be copied or pasted in the path bar, filter or dialogs. eframe's `clipboard`
  feature had been left off along with its other defaults.
- Shift+Delete (delete permanently) never worked on Windows: the window layer
  treated it as "cut". The app now receives these keys itself.
- The key that ends text editing (Escape, Enter) no longer also triggers a lister
  shortcut in the same frame; e.g. Enter in the path bar no longer opens an item too.

## [0.2.0] - 2026-11-24

### Fixed

- Copying a symbolic link now recreates the link instead of copying what it points
  to; links to folders no longer fail mid-copy. On Windows without Developer Mode,
  a clear error explains why the link could not be created.
- Deleting a link to a folder on Windows removes only the link.
- A move that skips any file while merging into an existing folder now keeps the
  source folder, instead of deleting it with the skipped files inside.
- On Linux under Wayland (e.g. GNOME), the window had no title bar and could not be
  moved, resized or closed with the mouse; the app now draws its own decorations.
- Tabs restored from the last session whose folder no longer exists open the nearest
  existing parent folder instead of an error.

### Added

- Per-conflict prompt for copy and move: overwrite (or merge folders), skip or keep
  both, with "apply to all remaining conflicts". "Ask for each" is the new default
  policy; a policy saved by an earlier version is kept.
- Undo (Ctrl+Z, also a toolbar button) for moves and renames, remembering the last
  50. Undo never overwrites an item that has since taken the original's place.
- Progress bars show files processed, e.g. "Copying 3 item(s): 120 of 1000".
- Tests confirming paths longer than 260 characters work for listing, copy, folder
  sizes and delete on Windows.

- Criterion benchmark suite (`cargo bench`): directory listing, opening a folder,
  sorting 100k entries by each column, natural compare, quick filter, folder sizes
  and copying files. Baseline `v0.1.0` recorded.
- Performance budget tests (`cargo test --release --test performance -- --ignored --test-threads=1 --nocapture`)
  that fail when user-facing operations exceed fixed time limits.
- GitHub Actions pipeline: CI (formatting, clippy, tests, docs and performance budgets
  on Windows x86-64, Linux x86-64 and Linux ARM64), benchmark reports, and tagged
  releases with packaged binaries for all three platforms.

### Changed

- Split the crate into a library (`src/lib.rs`) and a thin binary so benchmarks and
  integration tests exercise the application's own code.
- Documentation examples for `format_size` and `natural_cmp` now run as doctests.
- "Get sizes" reads file sizes from the directory scan instead of a separate lookup
  per file: about 25x faster (10,000 files: 26 ms to 1.06 ms).

## [0.1.0] - 2026-11-23

### Added

- Dual-pane lister layout with a resizable splitter and single-pane mode.
- Tabs per lister with back/forward history.
- Breadcrumb path bar with click-to-edit path entry.
- Quick filter and find-as-you-type navigation.
- Sidebar with favorites and a lazily loaded folder tree that follows the current folder.
- Natural, folders-first sorting by name, size, type or modification date.
- Background copy, move, trash and permanent delete with progress and cancellation.
- Conflict policies for copy/move: keep both, overwrite, or skip.
- Rename and new-folder dialogs; parallel folder size calculation.
- Dark, Light, Dark Blue and Gray themes; Ctrl+scroll zoom.
- Session persistence (tabs, theme, zoom, favorites, layout).
- Embedded application icon for the Windows executable and window icon on all platforms.
