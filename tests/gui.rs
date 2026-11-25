//! GUI tests: drive the real application headlessly with egui_kittest.
//!
//! The app is found and operated through its accessibility tree (the labels a screen
//! reader would announce), the way a user would, so these tests exercise the actual
//! widgets, keyboard shortcuts and background loading together.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use egui::accesskit::Role;
use egui::{Event, Key, Modifiers};
use egui_kittest::Harness;
use egui_kittest::kittest::{Queryable, by};
use fast_explorer::app::ExplorerApp;
use fast_explorer::command::Command;
use fast_explorer::settings::{FolderView, PreviewPlace, Settings, Split};
use tempfile::TempDir;

mod support;

/// How long to wait for background work (directory loads, file operations).
const WAIT: Duration = Duration::from_secs(10);

/// A folder with one file and one sub-folder.
fn fixture() -> TempDir {
    let temp = tempfile::tempdir().expect("create temp dir");
    fs::write(temp.path().join("a.txt"), b"hello").expect("write file");
    fs::create_dir(temp.path().join("sub")).expect("create folder");
    temp
}

/// Start the app showing `folder` in a single lister.
fn start(folder: &Path) -> Harness<'static, ExplorerApp> {
    let settings = Settings {
        tabs: [vec![folder.to_path_buf()], vec![folder.to_path_buf()]],
        // One lister and no sidebar, so each file name appears exactly once.
        dual_pane: false,
        show_sidebar: false,
        ..Settings::default()
    };
    Harness::builder()
        .with_size(egui::vec2(1200.0, 700.0))
        .build_eframe(move |creation| ExplorerApp::with_settings(creation, settings))
}

/// Step the app until a widget labelled exactly `label` appears.
fn wait_for(harness: &mut Harness<'_, ExplorerApp>, label: &str) {
    let deadline = Instant::now() + WAIT;
    while harness.query_by_label(label).is_none() {
        assert!(Instant::now() < deadline, "'{label}' never appeared");
        harness.step();
        thread::sleep(Duration::from_millis(10));
    }
}

/// Step the app until `condition` holds (e.g. a file operation reached the disk).
fn wait_until(harness: &mut Harness<'_, ExplorerApp>, what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        harness.step();
        thread::sleep(Duration::from_millis(10));
    }
}

/// Type text into whatever has keyboard focus (or the lister, for type-ahead).
fn type_text(harness: &mut Harness<'_, ExplorerApp>, text: &str) {
    harness.event(Event::Text(text.to_owned()));
    harness.run_steps(2);
}

/// Press a key and let the app react.
fn press(harness: &mut Harness<'_, ExplorerApp>, key: Key) {
    harness.key_press(key);
    harness.run_steps(2);
}

#[test]
fn shows_folder_contents() {
    let temp = fixture();
    let mut harness = start(temp.path());
    wait_for(&mut harness, "a.txt");
    assert!(harness.query_by_label("sub").is_some());
}

#[test]
fn quick_filter_narrows_the_listing() {
    let temp = fixture();
    let mut harness = start(temp.path());
    wait_for(&mut harness, "a.txt");

    harness.key_press_modifiers(Modifiers::COMMAND, Key::F);
    harness.run_steps(2);
    type_text(&mut harness, ".txt");

    assert!(harness.query_by_label("a.txt").is_some());
    assert!(
        harness.query_by_label("sub").is_none(),
        "folder should be filtered out"
    );
}

#[test]
fn new_folder_dialog_creates_a_folder() {
    let temp = fixture();
    let mut harness = start(temp.path());
    wait_for(&mut harness, "a.txt");

    press(&mut harness, Key::F7);
    wait_for(&mut harness, "Folder name:");
    // The dialog proposes "New folder"; Enter accepts it.
    press(&mut harness, Key::Enter);

    let created = temp.path().join("New folder");
    wait_until(&mut harness, "folder created", || created.is_dir());
    wait_for(&mut harness, "New folder");
}

#[test]
fn escape_cancels_an_inline_rename() {
    let temp = fixture();
    let mut harness = start(temp.path());
    wait_for(&mut harness, "a.txt");

    type_text(&mut harness, "a"); // find-as-you-type puts the cursor on a.txt
    press(&mut harness, Key::F2);
    type_text(&mut harness, "renamed");
    press(&mut harness, Key::Escape);
    harness.run_steps(5);

    assert!(
        temp.path().join("a.txt").exists(),
        "Escape must keep the old name"
    );
    assert!(!temp.path().join("renamed.txt").exists());
}

#[test]
fn enter_confirms_an_inline_rename_keeping_the_extension() {
    let temp = fixture();
    let mut harness = start(temp.path());
    wait_for(&mut harness, "a.txt");

    type_text(&mut harness, "a");
    press(&mut harness, Key::F2);
    // The name without its extension is pre-selected, so typing replaces just "a".
    type_text(&mut harness, "renamed");
    press(&mut harness, Key::Enter);

    let renamed = temp.path().join("renamed.txt");
    wait_until(&mut harness, "file renamed", || renamed.exists());
    assert!(!temp.path().join("a.txt").exists());
}

#[test]
fn search_finds_nested_files_and_reveals_them() {
    let temp = fixture();
    fs::write(temp.path().join("sub").join("needle.txt"), b"x").expect("write nested file");
    let mut harness = start(temp.path());
    wait_for(&mut harness, "a.txt");

    harness.key_press_modifiers(Modifiers::COMMAND | Modifiers::SHIFT, Key::F);
    harness.run_steps(2);
    harness
        .get(by().label("Search for").role(Role::TextInput))
        .focus();
    type_text(&mut harness, "needle");
    press(&mut harness, Key::Enter);
    let deadline = Instant::now() + WAIT;
    // Everything indexes a brand-new file within moments; the built-in walk sees it at
    // once. Re-run the same query until the result shows up.
    while harness.query_by_label("needle.txt").is_none() {
        assert!(Instant::now() < deadline, "search never found needle.txt");
        harness.run_steps(5);
        thread::sleep(Duration::from_millis(100));
        if harness.query_by_label("needle.txt").is_none() {
            harness.get_by_label("Search").click();
            harness.run_steps(2);
        }
    }

    // Clicking the result reveals it: the active lister moves into "sub".
    harness.get_by_label("needle.txt").click();
    let revealed = temp.path().join("sub");
    let deadline = Instant::now() + WAIT;
    while harness.state().active_folder() != revealed {
        assert!(
            Instant::now() < deadline,
            "the lister never moved to the result's folder"
        );
        harness.step();
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn batch_rename_replaces_text_in_selected_names() {
    let temp = fixture();
    fs::write(temp.path().join("b.txt"), b"x").expect("write second file");
    let mut harness = start(temp.path());
    wait_for(&mut harness, "b.txt");

    harness.key_press_modifiers(Modifiers::COMMAND, Key::A);
    harness.run_steps(2);
    harness.key_press_modifiers(Modifiers::COMMAND | Modifiers::SHIFT, Key::R);
    harness.run_steps(2);
    wait_for(&mut harness, "Rename 3 item(s)");

    harness
        .get(by().label("Find").role(Role::TextInput))
        .focus();
    type_text(&mut harness, ".txt");
    harness
        .get(by().label("Replace with").role(Role::TextInput))
        .focus();
    type_text(&mut harness, ".md");
    harness.get_by_label("OK").click();

    let renamed = temp.path().join("a.md");
    wait_until(&mut harness, "files renamed", || renamed.exists());
    assert!(temp.path().join("b.md").exists());
    assert!(
        temp.path().join("sub").is_dir(),
        "names without a match are untouched"
    );
}

#[test]
fn layout_menu_stacks_listers_and_saves_layouts() {
    let temp = fixture();
    let mut harness = start(temp.path());
    wait_for(&mut harness, "a.txt");

    harness.get_by_label("Layout").click();
    harness.run_steps(2);
    harness.get_by_label("Stack listers").click();
    harness.run_steps(2);
    assert_eq!(harness.state().settings().split, Split::Stacked);

    // Clicking an item closes the menu; reopen it to save the layout.
    harness.get_by_label("Layout").click();
    harness.run_steps(2);
    harness.get_by_label("Save current layout...").click();
    wait_for(&mut harness, "Save layout");
    type_text(&mut harness, "Review");
    press(&mut harness, Key::Enter);
    let layouts = &harness.state().settings().layouts;
    assert_eq!(layouts.len(), 1);
    assert_eq!(layouts[0].name, "Review");
    assert_eq!(layouts[0].split, Split::Stacked);
}

#[test]
fn settings_window_opens_with_ctrl_comma() {
    let temp = fixture();
    let mut harness = start(temp.path());
    wait_for(&mut harness, "a.txt");

    harness.key_press_modifiers(Modifiers::COMMAND, Key::Comma);
    harness.run_steps(2);
    wait_for(&mut harness, "Start folder");
}

#[test]
fn shortcuts_can_be_rebound_in_the_editor() {
    let temp = fixture();
    let mut harness = start(temp.path());
    wait_for(&mut harness, "a.txt");

    press(&mut harness, Key::F1);
    wait_for(&mut harness, "Keyboard shortcuts");
    harness.run_steps(4);
    // Clicking Refresh's keys records new ones; Escape cancels without closing.
    harness.get_by_label("Ctrl+R").click();
    harness.run_steps(2);
    press(&mut harness, Key::Escape);
    wait_for(&mut harness, "Ctrl+R");

    harness.get_by_label("Ctrl+R").click();
    harness.run_steps(2);
    press(&mut harness, Key::F9);
    harness.get_by_label("OK").click();
    harness.run_steps(2);
    let overrides = &harness.state().settings().key_overrides;
    assert_eq!(overrides.len(), 1);
    assert_eq!(overrides[0].command, Command::Refresh);
    // The toolbar shows the new keys.
    wait_for(&mut harness, "F9 Refresh");
}

#[test]
fn toolbar_buttons_can_be_added() {
    let temp = fixture();
    let mut harness = start(temp.path());
    wait_for(&mut harness, "a.txt");

    harness.get_by_label("Layout").click();
    harness.run_steps(2);
    harness.get_by_label("Customize toolbar...").click();
    wait_for(&mut harness, "Show on the toolbar:");
    // A new window spends its first frames measuring its contents; let the layout
    // settle before clicking a checkbox by position.
    harness.run_steps(4);
    harness.get_by_label("Batch rename").click();
    harness.run_steps(2);
    // The window grew by a row, so confirm with Enter rather than chase the OK button.
    press(&mut harness, Key::Enter);
    assert_eq!(
        harness.state().settings().toolbar.last(),
        Some(&Command::BatchRename)
    );
    wait_for(&mut harness, "Ctrl+Shift+R Batch rename");
}

#[test]
fn preview_pane_keeps_its_size_while_showing_a_file() {
    for place in [PreviewPlace::Bottom, PreviewPlace::Right] {
        let temp = fixture();
        let settings = Settings {
            tabs: [
                vec![temp.path().to_path_buf()],
                vec![temp.path().to_path_buf()],
            ],
            dual_pane: false,
            show_sidebar: false,
            show_preview: true,
            preview_place: place,
            ..Settings::default()
        };
        let mut harness = Harness::builder()
            .with_size(egui::vec2(1200.0, 700.0))
            .build_eframe(move |creation| ExplorerApp::with_settings(creation, settings));
        wait_for(&mut harness, "a.txt");
        // Folders sort first, so the cursor starts on "sub"; move it to a.txt, whose
        // text ("hello") is then previewed.
        press(&mut harness, Key::ArrowDown);
        wait_for(&mut harness, "hello");
        harness.run_steps(4);
        let settled = harness.get_by_label("hello").rect();
        // Every repaint used to grow the panel by one item spacing.
        harness.run_steps(60);
        assert_eq!(
            harness.get_by_label("hello").rect(),
            settled,
            "{place:?} panel moved"
        );
    }
}

/// A folder holding `bundle.zip` (with `top.txt` and `inside/deep.txt`) and an
/// empty `out` folder.
fn archive_fixture() -> TempDir {
    let temp = tempfile::tempdir().expect("create temp dir");
    support::write_zip(
        &temp.path().join("bundle.zip"),
        &[("top.txt", b"top"), ("inside/deep.txt", b"deep")],
    );
    fs::create_dir(temp.path().join("out")).expect("create out");
    temp
}

#[test]
fn zip_files_open_like_folders_and_stay_read_only() {
    let temp = archive_fixture();
    let mut harness = start(temp.path());
    wait_for(&mut harness, "bundle.zip");
    type_text(&mut harness, "bun");
    press(&mut harness, Key::Enter);
    wait_for(&mut harness, "top.txt");
    assert_eq!(
        harness.state().active_folder(),
        temp.path().join("bundle.zip")
    );
    // Changing anything inside is refused, and says why.
    press(&mut harness, Key::Delete);
    wait_for(
        &mut harness,
        "Archives are read-only: copy items out to change them",
    );
    assert!(
        harness.query_by_label("Delete").is_none(),
        "no delete dialog"
    );
    // Going up leaves the archive.
    press(&mut harness, Key::Backspace);
    wait_for(&mut harness, "bundle.zip");
    assert_eq!(harness.state().active_folder(), temp.path());
}

#[test]
fn folders_can_be_copied_out_of_a_zip() {
    let temp = archive_fixture();
    let settings = Settings {
        tabs: [
            vec![temp.path().join("bundle.zip")],
            vec![temp.path().join("out")],
        ],
        show_sidebar: false,
        ..Settings::default()
    };
    let mut harness = Harness::builder()
        .with_size(egui::vec2(1200.0, 700.0))
        .build_eframe(move |creation| ExplorerApp::with_settings(creation, settings));
    wait_for(&mut harness, "inside");
    // Folders sort first, so Home puts the cursor on `inside`; F5 copies it to the
    // other lister and Enter confirms the dialog.
    press(&mut harness, Key::Home);
    press(&mut harness, Key::F5);
    harness.run_steps(4);
    press(&mut harness, Key::Enter);
    let copied = temp.path().join("out").join("inside").join("deep.txt");
    wait_until(&mut harness, "the folder to be extracted", || {
        fs::read(&copied).is_ok_and(|contents| contents == b"deep")
    });
}

/// Start in the thumbnails view on a folder holding `a_dir`, `b_dir`, `c_dir` and
/// `photo.png`, in a window narrow enough for two tiles per row:
/// `[a_dir, b_dir]` then `[c_dir, photo.png]`.
fn start_thumbnails() -> (TempDir, Harness<'static, ExplorerApp>) {
    let temp = tempfile::tempdir().expect("create temp dir");
    for name in ["a_dir", "b_dir", "c_dir"] {
        fs::create_dir(temp.path().join(name)).expect("create folder");
    }
    image::RgbaImage::new(64, 32)
        .save(temp.path().join("photo.png"))
        .expect("write png");
    let settings = Settings {
        tabs: [
            vec![temp.path().to_path_buf()],
            vec![temp.path().to_path_buf()],
        ],
        dual_pane: false,
        show_sidebar: false,
        folder_views: BTreeMap::from([(temp.path().to_path_buf(), FolderView::Thumbnails)]),
        ..Settings::default()
    };
    let harness = Harness::builder()
        .with_size(egui::vec2(340.0, 700.0))
        .build_eframe(move |creation| ExplorerApp::with_settings(creation, settings));
    (temp, harness)
}

#[test]
fn thumbnails_view_toggles_with_alt_t() {
    let (temp, mut harness) = start_thumbnails();
    wait_for(&mut harness, "photo.png");
    harness.key_press_modifiers(Modifiers::ALT, Key::T);
    harness.run_steps(2);
    assert!(!harness.state().settings().shows_thumbnails(temp.path()));
    // The detail table is back: it has column headers.
    wait_for(&mut harness, "Size");
}

#[test]
fn subfolders_follow_their_parents_thumbnails_view() {
    let (temp, mut harness) = start_thumbnails();
    wait_for(&mut harness, "photo.png");
    harness.run_steps(4);
    // A subfolder never switched follows its parent: tiles, so no column headers.
    press(&mut harness, Key::Home);
    press(&mut harness, Key::Enter);
    assert_eq!(harness.state().active_folder(), temp.path().join("a_dir"));
    harness.run_steps(4);
    assert!(harness.query_by_label("Size").is_none());
    // Switching it to details leaves the parent showing tiles.
    harness.key_press_modifiers(Modifiers::ALT, Key::T);
    wait_for(&mut harness, "Size");
    press(&mut harness, Key::Backspace);
    wait_for(&mut harness, "photo.png");
    assert!(harness.query_by_label("Size").is_none());
}

#[test]
fn arrow_keys_move_by_row_in_the_thumbnail_grid() {
    let (temp, mut harness) = start_thumbnails();
    wait_for(&mut harness, "photo.png");
    harness.run_steps(4);
    // Down moves a whole row: a_dir -> c_dir (one item down would be b_dir).
    press(&mut harness, Key::Home);
    press(&mut harness, Key::ArrowDown);
    press(&mut harness, Key::Enter);
    assert_eq!(harness.state().active_folder(), temp.path().join("c_dir"));
}

#[test]
fn arrow_keys_move_by_tile_sideways_in_the_thumbnail_grid() {
    // A fresh start: going back up would restore focus to c_dir once the listing
    // reloads, racing the key presses below on slow machines.
    let (temp, mut harness) = start_thumbnails();
    wait_for(&mut harness, "photo.png");
    harness.run_steps(4);
    // Right moves one tile: a_dir -> b_dir.
    press(&mut harness, Key::Home);
    press(&mut harness, Key::ArrowRight);
    press(&mut harness, Key::Enter);
    assert_eq!(harness.state().active_folder(), temp.path().join("b_dir"));
}
