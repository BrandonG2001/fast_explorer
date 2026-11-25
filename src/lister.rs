//! Drawing one lister pane: tab strip, navigation and path bar, quick filter,
//! the file table (or thumbnail grid) and a status line.

use std::path::{Path, PathBuf};

use egui::{
    Align, Color32, Key, Layout, Rect, Response, RichText, Sense, Stroke, TextEdit, Ui, UiBuilder,
    Vec2, pos2, vec2,
};
use egui_extras::{Column, TableBuilder};

use crate::archive;
use crate::command::{Command, Keymap};
use crate::dnd::{self, DraggedItems, DraggedTab, DropRequest, DropState, TabMove};
use crate::entry::{FileEntry, LinkKind};
use crate::format::{format_size, path_label};
use crate::pane::{InlineRename, LoadState, Pane, SelectMode, Tab};
use crate::preview::has_thumbnail;
use crate::sort::{SortColumn, move_column, toggle_column};
use crate::thumbnails::{THUMBNAIL_SIDE, Thumbnails};

/// Space around a thumbnail inside its tile, in points.
const TILE_PADDING: f32 = 6.0;

/// What happened in a lister this frame that the app must handle.
#[derive(Debug)]
pub struct ListerOutput {
    /// The user clicked inside this lister, making it the active one.
    pub activated: bool,
    /// A command chosen via double-click, context menu or button.
    pub command: Option<Command>,
    /// An error to show in the status bar (e.g. an invalid typed path).
    pub error: Option<String>,
    /// Items dragged inside the app and dropped into this lister or one of its folders.
    pub drop: Option<DropRequest>,
    /// The area the lister occupies, to route files dropped from other programs.
    pub rect: egui::Rect,
    /// An in-place rename the user confirmed: (original name, new name).
    pub rename: Option<(std::ffi::OsString, String)>,
    /// A new column layout chosen from the header menu.
    pub columns: Option<Vec<SortColumn>>,
    /// A tab dropped onto this lister's tab strip.
    pub tab_move: Option<TabMove>,
    /// Tiles per row when showing thumbnails (for Up/Down to move by a row).
    pub grid_columns: Option<usize>,
}

/// Colours, flags and layout the lister needs from the app.
///
/// `<'a>` is a lifetime: the style borrows the column list from the settings for
/// as long as the lister is being drawn, without copying it.
#[derive(Debug, Clone, Copy)]
pub struct ListerStyle<'a> {
    /// Whether this lister has keyboard focus.
    pub is_active: bool,
    /// Colour for folder icons and names.
    pub folder_color: Color32,
    /// Visible columns, in order.
    pub columns: &'a [SortColumn],
    /// Shortcuts shown beside menu entries.
    pub keymap: &'a Keymap,
}

/// The table's sizing rule for each column: Name takes the remaining width.
fn column_spec(column: SortColumn) -> Column {
    match column {
        SortColumn::Name => Column::remainder().at_least(80.0).clip(true),
        SortColumn::Size => Column::initial(72.0).at_least(40.0),
        SortColumn::Kind => Column::initial(64.0).at_least(40.0).clip(true),
        SortColumn::Attributes => Column::initial(64.0).at_least(40.0).clip(true),
        SortColumn::Modified | SortColumn::Created => {
            Column::initial(122.0).at_least(60.0).clip(true)
        }
    }
}

/// Draw a lister pane.
///
/// # Arguments
///
/// * `ui` - Region to draw into.
/// * `pane` - The pane's state.
/// * `pane_index` - 0 or 1; keeps widget ids unique between the two listers.
/// * `style` - Active flag and theme colours.
/// * `thumbnails` - The thumbnail cache, when this lister shows thumbnails instead of
///   the detail table.
///
/// # Returns
///
/// Events for the app to process.
pub fn show_lister(
    ui: &mut Ui,
    pane: &mut Pane,
    pane_index: usize,
    style: ListerStyle,
    thumbnails: Option<&mut Thumbnails>,
) -> ListerOutput {
    let mut output = ListerOutput {
        activated: ui.rect_contains_pointer(ui.max_rect())
            && ui.input(|input| input.pointer.any_pressed()),
        command: None,
        error: None,
        drop: None,
        rect: ui.max_rect(),
        rename: None,
        columns: None,
        tab_move: None,
        grid_columns: None,
    };
    // Registered before the content, so rows and buttons drawn later sit on top of it:
    // it only receives clicks on empty space, and accepts drops into this folder.
    let background = ui.interact(
        ui.max_rect(),
        ui.scope_id().with(("lister_background", pane_index)),
        Sense::click(),
    );
    background.context_menu(|ui| {
        for command in [
            Command::NewFolder,
            Command::ClipboardPaste,
            Command::SelectAll,
            Command::Refresh,
        ] {
            if menu_button(ui, style.keymap, command) {
                output.command = Some(command);
            }
        }
    });
    let stroke = if style.is_active {
        Stroke::new(2.0, ui.visuals().selection.bg_fill)
    } else {
        Stroke::new(1.0, ui.visuals().widgets.noninteractive.bg_stroke.color)
    };
    egui::Frame::group(ui.style())
        .stroke(stroke)
        .inner_margin(4.0)
        .show(ui, |ui| {
            // `push_id` scopes every widget id below, so both listers can share code.
            ui.push_id(pane_index, |ui| {
                tab_strip(ui, pane, pane_index, &mut output);
                nav_bar(ui, pane, &mut output);
                filter_bar(ui, pane);
                // Lay out the status line from the bottom first, then give the table
                // whatever height remains above it.
                ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                    status_line(ui, pane.tab());
                    ui.with_layout(Layout::top_down(Align::Min), |ui| match thumbnails {
                        Some(thumbnails) => {
                            thumbnail_grid(ui, pane.tab_mut(), style, thumbnails, &mut output);
                        }
                        None => {
                            // Scroll sideways when the columns are wider than the lister.
                            egui::ScrollArea::horizontal()
                                .id_salt("table_columns")
                                .auto_shrink(false)
                                .show(ui, |ui| {
                                    file_table(ui, pane.tab_mut(), style, &mut output);
                                });
                        }
                    });
                });
            });
        });
    // The whole lister accepts drops into its current folder, unless a folder row
    // inside it already took the drop.
    if output.drop.is_none()
        && let DropState::Dropped(request) = dnd::drop_target(&background, pane.tab().path(), true)
    {
        output.drop = Some(request);
    }
    output
}

/// Tabs: click to activate, middle-click or context menu to close, "+" for a new tab.
fn tab_strip(ui: &mut Ui, pane: &mut Pane, pane_index: usize, output: &mut ListerOutput) {
    ui.horizontal_wrapped(|ui| {
        // Record clicks while iterating (which borrows `pane`), then apply them after.
        let (mut activate, mut close) = (None, None);
        for (index, tab) in pane.tabs().iter().enumerate() {
            let button = egui::Button::selectable(index == pane.active_index(), tab.title())
                .sense(Sense::click_and_drag());
            let response = ui
                .add(button)
                .on_hover_text(tab.path().display().to_string());
            response.dnd_set_drag_payload(DraggedTab {
                pane: pane_index,
                index,
            });
            if let Some(tab_move) = tab_drop_target(&response, pane_index, index) {
                output.tab_move = Some(tab_move);
            }
            if response.clicked() {
                activate = Some(index);
            }
            if response.middle_clicked() {
                close = Some(index);
            }
            response.context_menu(|ui| {
                if ui.button("Close tab").clicked() {
                    close = Some(index);
                    ui.close();
                }
            });
        }
        if let Some(index) = activate {
            pane.set_active(index);
        }
        if let Some(index) = close {
            pane.close_tab(index);
        }
        let plus = ui.small_button("+").on_hover_text("New tab (Ctrl+T)");
        if plus.clicked() {
            output.command = Some(Command::NewTab);
        }
        // Dropping on "+" puts the tab at the end of this strip.
        if let Some(tab_move) = tab_drop_target(&plus, pane_index, pane.tabs().len()) {
            output.tab_move = Some(tab_move);
        }
    });
}

/// Treat `response` (a tab, or the "+" button) as a place to drop a dragged tab:
/// draw an insertion line on its left edge while hovered, return the move on release.
///
/// # Arguments
///
/// * `response` - The tab strip widget under the pointer.
/// * `pane` - The lister this strip belongs to.
/// * `index` - The position a dropped tab takes (it goes before this widget).
fn tab_drop_target(response: &egui::Response, pane: usize, index: usize) -> Option<TabMove> {
    let dragged = *response.dnd_hover_payload::<DraggedTab>()?;
    // Dropping a tab on itself, or just after itself, would not move it.
    if dragged.pane == pane && (dragged.index == index || dragged.index + 1 == index) {
        return None;
    }
    let color = response.ctx.global_style().visuals.selection.bg_fill;
    let rect = response.rect;
    response.ctx.layer_painter(response.layer_id).vline(
        rect.left() - 2.0,
        rect.y_range(),
        Stroke::new(3.0, color),
    );
    let from = *response.dnd_release_payload::<DraggedTab>()?;
    Some(TabMove {
        from,
        to_pane: pane,
        to_index: index,
    })
}

/// Back / forward / up buttons and the path bar.
fn nav_bar(ui: &mut Ui, pane: &mut Pane, output: &mut ListerOutput) {
    ui.horizontal(|ui| {
        let tab = pane.tab();
        let buttons = [
            ("<", Command::Back, tab.can_go_back()),
            (">", Command::Forward, tab.can_go_forward()),
            ("^", Command::GoUp, tab.path().parent().is_some()),
        ];
        for (text, command, enabled) in buttons {
            if ui
                .add_enabled(enabled, egui::Button::new(text).small())
                .on_hover_text(command.label())
                .clicked()
            {
                output.command = Some(command);
            }
        }
        path_bar(ui, pane, output);
    });
}

/// Breadcrumb buttons; clicking the empty space after them switches to a text box.
fn path_bar(ui: &mut Ui, pane: &mut Pane, output: &mut ListerOutput) {
    if let Some(text) = pane.path_edit.as_mut() {
        let response = ui.add(TextEdit::singleline(text).desired_width(f32::INFINITY));
        if !response.has_focus() && !response.lost_focus() {
            response.request_focus();
        }
        if response.lost_focus() {
            let submitted = ui.input(|input| input.key_pressed(Key::Enter));
            let target = PathBuf::from(text.trim());
            pane.path_edit = None;
            if submitted {
                if archive::is_browsable(&target) {
                    pane.tab_mut().navigate(target, ui.ctx());
                } else {
                    output.error = Some(format!("Not a folder: {}", target.display()));
                }
            }
        }
        return;
    }

    let mut navigate_to = None;
    egui::ScrollArea::horizontal()
        .id_salt("breadcrumbs")
        .max_width(ui.available_width())
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                // `ancestors()` walks child -> root; collect and reverse for root -> child.
                let crumbs: Vec<&Path> = pane.tab().path().ancestors().collect();
                for (position, crumb) in crumbs.iter().rev().enumerate() {
                    if position > 1 {
                        ui.weak("/");
                    }
                    if ui.small_button(path_label(crumb)).clicked() {
                        navigate_to = Some(crumb.to_path_buf());
                    }
                }
                let blank = ui.allocate_response(
                    vec2(ui.available_width().max(24.0), ui.spacing().interact_size.y),
                    Sense::click(),
                );
                if blank
                    .on_hover_text("Click to type a path (Ctrl+L)")
                    .clicked()
                {
                    output.command = Some(Command::FocusPath);
                }
            });
        });
    if let Some(path) = navigate_to {
        pane.tab_mut().navigate(path, ui.ctx());
    }
}

/// The quick-filter box.
fn filter_bar(ui: &mut Ui, pane: &mut Pane) {
    let focus = std::mem::take(&mut pane.focus_filter);
    let tab = pane.tab_mut();
    let response = ui.add(
        TextEdit::singleline(tab.filter_mut())
            .hint_text("Filter (Ctrl+F)")
            .desired_width(f32::INFINITY),
    );
    if focus {
        response.request_focus();
    }
    if response.changed() {
        tab.rebuild_view();
    }
    if response.lost_focus() && ui.input(|input| input.key_pressed(Key::Escape)) {
        tab.clear_filter();
    }
}

/// Paint a small folder or file glyph at the start of a name cell.
fn paint_icon(ui: &mut Ui, entry: &FileEntry, folder_color: Color32) {
    let size = ui.text_style_height(&egui::TextStyle::Body);
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    paint_glyph(ui, rect, entry, folder_color);
}

/// Paint a folder or file glyph filling the square `rect` (any size).
fn paint_glyph(ui: &Ui, rect: Rect, entry: &FileEntry, folder_color: Color32) {
    let size = rect.width();
    // Line widths grow with the glyph, so large tiles do not get hairlines.
    let line = (size / 16.0).max(1.0);
    let painter = ui.painter();
    if entry.is_dir() {
        let body = rect
            .shrink2(vec2(size * 0.05, size * 0.2))
            .translate(vec2(0.0, size * 0.05));
        let tab = egui::Rect::from_min_size(
            body.min - vec2(0.0, size * 0.12),
            vec2(size * 0.4, size * 0.2),
        );
        painter.rect_filled(tab, 1.0, folder_color);
        painter.rect_filled(body, 2.0, folder_color);
    } else {
        let page = rect.shrink2(vec2(size * 0.2, size * 0.08));
        painter.rect_stroke(
            page,
            1.0,
            Stroke::new(line, ui.visuals().weak_text_color()),
            egui::StrokeKind::Inside,
        );
    }
    if entry.link() != LinkKind::NotLink {
        // A small arrow in the corner marks a shortcut / symbolic link.
        let corner = rect.left_bottom() + vec2(size * 0.05, -size * 0.05);
        let stroke = Stroke::new(line * 1.5, ui.visuals().strong_text_color());
        painter.line_segment([corner, corner + vec2(size * 0.4, -size * 0.4)], stroke);
        painter.line_segment(
            [
                corner + vec2(size * 0.4, -size * 0.4),
                corner + vec2(size * 0.15, -size * 0.4),
            ],
            stroke,
        );
        painter.line_segment(
            [
                corner + vec2(size * 0.4, -size * 0.4),
                corner + vec2(size * 0.4, -size * 0.15),
            ],
            stroke,
        );
    }
}

/// Paint a small triangle marking the sorted column's direction.
fn paint_sort_arrow(ui: &Ui, rect: egui::Rect, descending: bool) {
    let center = egui::pos2(rect.right() - 8.0, rect.center().y);
    let (half, height) = (4.0, if descending { 3.0 } else { -3.0 });
    let points = vec![
        center + vec2(-half, -height),
        center + vec2(half, -height),
        center + vec2(0.0, height),
    ];
    ui.painter().add(egui::Shape::convex_polygon(
        points,
        ui.visuals().text_color(),
        Stroke::NONE,
    ));
}

/// How a plain click selects, from the modifiers held: Shift extends, Ctrl toggles.
fn click_mode(ui: &Ui) -> SelectMode {
    let modifiers = ui.input(|input| input.modifiers);
    if modifiers.shift {
        SelectMode::Range
    } else if modifiers.command {
        SelectMode::Toggle
    } else {
        SelectMode::Replace
    }
}

/// The colour of an entry's name: folders, hidden items and broken links differ.
fn name_color(visuals: &egui::Visuals, entry: &FileEntry, folder_color: Color32) -> Color32 {
    if entry.link() == LinkKind::Broken {
        return visuals.error_fg_color;
    }
    // The "strong" text colour reads better than egui's default grey in dark themes.
    let color = if entry.is_dir() {
        folder_color
    } else {
        visuals.strong_text_color()
    };
    if entry.is_hidden() {
        color.gamma_multiply(0.55)
    } else {
        color
    }
}

/// What the table rows and thumbnail tiles share for handling clicks and drags.
struct Items<'a> {
    entries: &'a [FileEntry],
    /// Indices into `entries`, in display order.
    visible: &'a [usize],
    folder: &'a Path,
    /// How a plain click selects this frame.
    select_mode: SelectMode,
    /// Whether something is being dragged (folders then act as drop targets).
    dragging: bool,
    keymap: &'a Keymap,
}

/// Clicks, drags, drops and the context menu on one row or tile.
///
/// # Arguments
///
/// * `response` - The row's or tile's interaction.
/// * `entry_index` - Which entry it shows.
/// * `items` - The listing it belongs to.
/// * `clicked` - Set to the entry and selection mode when it is clicked.
/// * `output` - Receives the command, drop or other result.
fn item_events(
    response: &Response,
    entry_index: usize,
    items: &Items<'_>,
    clicked: &mut Option<(usize, SelectMode)>,
    output: &mut ListerOutput,
) {
    let entry = &items.entries[entry_index];
    if response.double_clicked() {
        *clicked = Some((entry_index, SelectMode::Replace));
        output.command = Some(Command::Open);
    } else if response.clicked() {
        *clicked = Some((entry_index, items.select_mode));
    } else if response.secondary_clicked() && !entry.is_selected() {
        *clicked = Some((entry_index, SelectMode::Replace));
    }
    if response.drag_started() {
        // Drag the selection if this item is part of it, else just this item.
        let paths = if entry.is_selected() {
            items
                .visible
                .iter()
                .map(|&index| &items.entries[index])
                .filter(|entry| entry.is_selected())
                .map(|entry| items.folder.join(entry.os_name()))
                .collect()
        } else {
            *clicked = Some((entry_index, SelectMode::Replace));
            vec![items.folder.join(entry.os_name())]
        };
        response.dnd_set_drag_payload(DraggedItems::new(paths));
    }
    if items.dragging && entry.is_dir() {
        let target = items.folder.join(entry.os_name());
        if let DropState::Dropped(request) = dnd::drop_target(response, &target, true) {
            output.drop = Some(request);
        }
    }
    response.context_menu(|ui| {
        if let Some(command) = context_menu(ui, items.keymap, entry.is_dir()) {
            output.command = Some(command);
        }
    });
}

/// The vertical scroll offset that brings row `row` (of height `row_height`) into a
/// viewport of `viewport` points, moving as little as possible from `current`.
fn offset_showing_row(row: usize, row_height: f32, viewport: f32, current: f32) -> f32 {
    let top = row as f32 * row_height;
    let bottom = top + row_height;
    if top < current || row_height > viewport {
        top
    } else if bottom > current + viewport {
        bottom - viewport
    } else {
        current
    }
}

/// The thumbnail view: a virtualized grid of tiles (picture or glyph, name below).
fn thumbnail_grid(
    ui: &mut Ui,
    tab: &mut Tab,
    style: ListerStyle,
    thumbnails: &mut Thumbnails,
    output: &mut ListerOutput,
) {
    if let LoadState::Failed(message) = tab.state() {
        ui.colored_label(ui.visuals().error_fg_color, message);
    }
    let side = THUMBNAIL_SIDE as f32;
    let label_height = ui.text_style_height(&egui::TextStyle::Body) + 4.0;
    let tile = vec2(side, side + label_height) + Vec2::splat(2.0 * TILE_PADDING);
    // `as usize` on a float truncates toward zero (like Python's `int()`).
    let columns = ((ui.available_width() / tile.x) as usize).max(1);
    output.grid_columns = Some(columns);

    let id_salt = "thumbnail_grid";
    let mut scroll = egui::ScrollArea::vertical()
        .id_salt(id_salt)
        .auto_shrink(false);
    let cursor_position = tab
        .take_scroll_request()
        .then(|| {
            tab.cursor()
                .and_then(|c| tab.visible().binary_search(&c).ok())
        })
        .flatten();
    if let Some(position) = cursor_position {
        let current = egui::scroll_area::State::load(ui.ctx(), ui.make_persistent_id(id_salt))
            .map_or(0.0, |state| state.clamped_offset().y);
        let row = position / columns;
        scroll = scroll.vertical_scroll_offset(offset_showing_row(
            row,
            tile.y,
            ui.available_height(),
            current,
        ));
    }

    let mut renaming = tab.take_rename();
    let mut rename_finished = false;
    let mut clicked = None;
    let items = Items {
        entries: tab.entries(),
        visible: tab.visible(),
        folder: tab.path(),
        select_mode: click_mode(ui),
        dragging: DraggedItems::is_being_dragged(ui.ctx()),
        keymap: style.keymap,
    };
    let cursor = tab.cursor();
    let rows = items.visible.len().div_ceil(columns);
    ui.scope(|ui| {
        // Tiles carry their own padding; spacing would also break `show_rows`' maths.
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        scroll.show_rows(ui, tile.y, rows, |ui, row_range| {
            for row in row_range {
                ui.horizontal(|ui| {
                    for &entry_index in items.visible.iter().skip(row * columns).take(columns) {
                        let entry = &items.entries[entry_index];
                        let (rect, response) =
                            ui.allocate_exact_size(tile, Sense::click_and_drag());
                        let visuals = ui.visuals();
                        if entry.is_selected() {
                            ui.painter()
                                .rect_filled(rect, 4.0, visuals.selection.bg_fill);
                        } else if response.hovered() {
                            ui.painter().rect_filled(
                                rect,
                                4.0,
                                visuals.widgets.hovered.weak_bg_fill,
                            );
                        }
                        if style.is_active && cursor == Some(entry_index) {
                            let stroke = Stroke::new(1.0, visuals.strong_text_color());
                            ui.painter()
                                .rect_stroke(rect, 4.0, stroke, egui::StrokeKind::Inside);
                        }
                        let picture = Rect::from_min_size(
                            rect.min + Vec2::splat(TILE_PADDING),
                            Vec2::splat(side),
                        );
                        let path = items.folder.join(entry.os_name());
                        let texture = (!entry.is_dir() && has_thumbnail(&path))
                            .then(|| thumbnails.get(&path, entry.modified()))
                            .flatten();
                        match texture {
                            Some(texture) => {
                                // Thumbnails are at most `side` pixels; small images
                                // stay small rather than being blown up.
                                let size = texture.size_vec2().min(Vec2::splat(side));
                                let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                                ui.painter().image(
                                    texture.id(),
                                    Rect::from_center_size(picture.center(), size),
                                    uv,
                                    Color32::WHITE,
                                );
                            }
                            None => {
                                let glyph = picture.shrink(side * 0.2);
                                paint_glyph(ui, glyph, entry, style.folder_color);
                            }
                        }
                        let label = Rect::from_min_size(
                            pos2(picture.min.x, picture.max.y + 2.0),
                            vec2(side, label_height),
                        );
                        match renaming.as_mut() {
                            Some(rename) if rename.original == entry.os_name() => {
                                let mut child = ui.new_child(
                                    UiBuilder::new()
                                        .id_salt(("tile_rename", entry_index))
                                        .max_rect(label),
                                );
                                if let Some(name) = rename_box(&mut child, rename) {
                                    rename_finished = true;
                                    output.rename =
                                        name.map(|name| (rename.original.clone(), name));
                                }
                            }
                            _ => {
                                let color = name_color(ui.visuals(), entry, style.folder_color);
                                ui.put(
                                    label,
                                    egui::Label::new(RichText::new(entry.name()).color(color))
                                        .selectable(false)
                                        .truncate(),
                                );
                            }
                        }
                        item_events(&response, entry_index, &items, &mut clicked, output);
                    }
                });
            }
        });
    });
    // Keep the rename going unless it just finished (confirmed or cancelled).
    if let Some(rename) = renaming.filter(|_| !rename_finished) {
        tab.put_rename(rename);
    }
    if let Some((entry_index, mode)) = clicked {
        tab.select(entry_index, mode);
    }
}

/// The virtualized file table: only rows on screen are laid out each frame.
fn file_table(ui: &mut Ui, tab: &mut Tab, style: ListerStyle, output: &mut ListerOutput) {
    if let LoadState::Failed(message) = tab.state() {
        ui.colored_label(ui.visuals().error_fg_color, message);
    }
    let select_mode = click_mode(ui);
    let row_height = ui.text_style_height(&egui::TextStyle::Body) + 4.0;
    let scroll_to = tab
        .take_scroll_request()
        .then(|| {
            tab.cursor()
                .and_then(|c| tab.visible().binary_search(&c).ok())
        })
        .flatten();
    let cursor = tab.cursor();
    let sort = tab.sort();
    let mut clicked: Option<(usize, SelectMode)> = None;
    let mut new_sort = None;
    let cursor_painter = ui.painter().clone();
    let cursor_stroke = Stroke::new(1.0, ui.visuals().strong_text_color());
    // Cloned so rows can colour names without borrowing `ui` inside the table.
    let visuals = ui.visuals().clone();
    let mut renaming = tab.take_rename();
    let mut rename_finished = false;
    // Joining folder paths for every row is only worth it while something is dragged.
    let dragging = DraggedItems::is_being_dragged(ui.ctx());
    let folder = tab.path().to_path_buf();

    let mut table = TableBuilder::new(ui)
        // Each column layout keeps its own saved widths, so reordering columns never
        // applies one column's width to another.
        .id_salt(("file_table", style.columns))
        .striped(true)
        .resizable(true)
        .sense(Sense::click_and_drag())
        .cell_layout(Layout::left_to_right(Align::Center))
        .auto_shrink(false);
    for &column in style.columns {
        table = table.column(column_spec(column));
    }
    if let Some(row) = scroll_to {
        table = table.scroll_to_row(row, None);
    }

    table
        .header(row_height + 2.0, |mut header| {
            for &column in style.columns {
                header.col(|ui| {
                    let response = ui.add_sized(
                        ui.available_size(),
                        egui::Button::selectable(sort.column == column, column.label()),
                    );
                    response.context_menu(|ui| {
                        if let Some(columns) = column_menu(ui, style.columns, column) {
                            output.columns = Some(columns);
                        }
                    });
                    if sort.column == column {
                        paint_sort_arrow(ui, response.rect, sort.descending);
                    }
                    if response.clicked() {
                        new_sort = Some(sort.toggled(column));
                    }
                });
            }
        })
        .body(|body| {
            let items = Items {
                entries: tab.entries(),
                visible: tab.visible(),
                folder: &folder,
                select_mode,
                dragging,
                keymap: style.keymap,
            };
            body.rows(row_height, items.visible.len(), |mut row| {
                let entry_index = items.visible[row.index()];
                let entry = &items.entries[entry_index];
                row.set_selected(entry.is_selected());
                let text_color = name_color(&visuals, entry, style.folder_color);
                for &column in style.columns {
                    row.col(|ui| match column {
                        SortColumn::Name => {
                            paint_icon(ui, entry, style.folder_color);
                            match renaming.as_mut() {
                                Some(rename) if rename.original == entry.os_name() => {
                                    if let Some(name) = rename_box(ui, rename) {
                                        rename_finished = true;
                                        output.rename =
                                            name.map(|name| (rename.original.clone(), name));
                                    }
                                }
                                _ => name_text(ui, entry, text_color),
                            }
                        }
                        SortColumn::Size => {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                cell_text(ui, entry.size_text(), text_color);
                            });
                        }
                        SortColumn::Kind => cell_text(ui, entry.kind_text(), text_color),
                        SortColumn::Modified => cell_text(ui, entry.modified_text(), text_color),
                        SortColumn::Created => cell_text(ui, entry.created_text(), text_color),
                        SortColumn::Attributes => cell_text(ui, entry.attributes(), text_color),
                    });
                }

                let response = row.response();
                if style.is_active && cursor == Some(entry_index) {
                    cursor_painter.rect_stroke(
                        response.rect,
                        2.0,
                        cursor_stroke,
                        egui::StrokeKind::Inside,
                    );
                }
                item_events(&response, entry_index, &items, &mut clicked, output);
            });
        });

    // Keep the rename going unless it just finished (confirmed or cancelled).
    if let Some(rename) = renaming.filter(|_| !rename_finished) {
        tab.put_rename(rename);
    }
    if let Some((entry_index, mode)) = clicked {
        tab.select(entry_index, mode);
    }
    if let Some(sort) = new_sort {
        tab.set_sort(sort);
    }
}

/// The name cell: italic for links, so they stand out from ordinary entries.
fn name_text(ui: &mut Ui, entry: &FileEntry, color: Color32) {
    let text = RichText::new(entry.name()).color(color);
    let text = if entry.link() == LinkKind::NotLink {
        text
    } else {
        text.italics()
    };
    ui.add(egui::Label::new(text).selectable(false).truncate());
}

/// The in-place rename box. On the first frame it takes focus and selects the name
/// without its extension, as Explorer does, so typing replaces just the name.
///
/// # Returns
///
/// `None` while editing; `Some(Some(name))` when confirmed (Enter or clicking
/// elsewhere); `Some(None)` when cancelled with Escape.
fn rename_box(ui: &mut Ui, rename: &mut InlineRename) -> Option<Option<String>> {
    let id = ui.scope_id().with("inline_rename");
    let output = TextEdit::singleline(&mut rename.text)
        .id(id)
        .desired_width(f32::INFINITY)
        .show(ui);
    if rename.needs_focus {
        rename.needs_focus = false;
        output.response.request_focus();
        let stem = stem_chars(&rename.text);
        let mut state = output.state;
        state
            .cursor
            .set_char_range(Some(egui::text::CCursorRange::two(
                egui::text::CCursor::new(0),
                egui::text::CCursor::new(stem),
            )));
        state.store(ui.ctx(), id);
    }
    if !output.response.lost_focus() {
        return None;
    }
    if ui.input(|input| input.key_pressed(Key::Escape)) {
        return Some(None);
    }
    Some(Some(rename.text.clone()))
}

/// Characters to pre-select when renaming: the name without its extension
/// (all of it for names like ".gitignore" or names without a dot).
fn stem_chars(name: &str) -> usize {
    match name.rfind('.') {
        Some(dot) if dot > 0 => name[..dot].chars().count(),
        _ => name.chars().count(),
    }
}

/// The column header's right-click menu: show or hide columns, move this one.
///
/// # Returns
///
/// The new column layout, if the user changed it.
fn column_menu(
    ui: &mut Ui,
    columns: &[SortColumn],
    clicked: SortColumn,
) -> Option<Vec<SortColumn>> {
    let mut changed = None;
    for column in SortColumn::ALL {
        let mut shown = columns.contains(&column);
        let checkbox = ui.add_enabled(
            column != SortColumn::Name,
            egui::Checkbox::new(&mut shown, column.label()),
        );
        if checkbox.changed() {
            changed = Some(toggle_column(columns, column));
        }
    }
    ui.separator();
    for (label, step) in [("Move left", -1), ("Move right", 1)] {
        if ui.button(format!("{label}: {}", clicked.label())).clicked() {
            changed = Some(move_column(columns, clicked, step));
            ui.close();
        }
    }
    changed
}

/// A menu entry labelled with a command and its shortcut; `true` when clicked.
fn menu_button(ui: &mut Ui, keymap: &Keymap, command: Command) -> bool {
    let shortcut = keymap
        .shortcut(command)
        .map(|shortcut| ui.ctx().format_shortcut(&shortcut))
        .unwrap_or_default();
    let clicked = ui
        .add(egui::Button::new(command.label()).shortcut_text(shortcut))
        .clicked();
    if clicked {
        ui.close();
    }
    clicked
}

/// A single-line, non-interactive, truncated text cell.
fn cell_text(ui: &mut Ui, text: &str, color: Color32) {
    ui.add(
        egui::Label::new(RichText::new(text).color(color))
            .selectable(false)
            .truncate(),
    );
}

/// The right-click menu for rows.
fn context_menu(ui: &mut Ui, keymap: &Keymap, is_dir: bool) -> Option<Command> {
    let mut commands = vec![Command::Open];
    if is_dir {
        commands.push(Command::OpenInOtherPane);
    }
    commands.extend([
        Command::ClipboardCopy,
        Command::ClipboardCut,
        Command::Copy,
        Command::Move,
        Command::Rename,
        Command::BatchRename,
        Command::Trash,
        Command::Delete,
        Command::CopyPath,
    ]);
    if is_dir {
        commands.push(Command::CalcSizes);
    }
    commands
        .into_iter()
        .find(|&command| menu_button(ui, keymap, command))
}

/// "N items | M selected (size)" plus loading state.
fn status_line(ui: &mut Ui, tab: &Tab) {
    let stats = tab.stats();
    ui.horizontal(|ui| {
        if *tab.state() == LoadState::Loading {
            ui.spinner();
        }
        let mut text = format!("{} items", stats.visible);
        if stats.selected > 0 {
            text.push_str(&format!("  |  {} selected", stats.selected));
        }
        // Folder sizes are unknown until "Get sizes", so only show a meaningful total.
        let has_files = stats.selected_dirs < stats.selected;
        if has_files || stats.selected_bytes > 0 {
            text.push_str(&format!(" ({})", format_size(stats.selected_bytes)));
        }
        if let Some(free) = tab.free_space() {
            text.push_str(&format!("  |  {} free", format_size(free)));
        }
        ui.label(text);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrolling_to_a_row_moves_as_little_as_possible() {
        // Rows of 100 points in a 250-point viewport scrolled to 300.
        assert_eq!(
            offset_showing_row(4, 100.0, 250.0, 300.0),
            300.0,
            "already visible"
        );
        assert_eq!(
            offset_showing_row(1, 100.0, 250.0, 300.0),
            100.0,
            "above: align top"
        );
        assert_eq!(
            offset_showing_row(7, 100.0, 250.0, 300.0),
            550.0,
            "below: align bottom"
        );
        assert_eq!(
            offset_showing_row(7, 300.0, 250.0, 0.0),
            2100.0,
            "taller than view"
        );
    }

    #[test]
    fn rename_preselects_the_name_without_extension() {
        assert_eq!(stem_chars("report.final.pdf"), "report.final".len());
        assert_eq!(stem_chars("Makefile"), "Makefile".len());
        assert_eq!(stem_chars(".gitignore"), ".gitignore".len());
        assert_eq!(stem_chars("ünï.txt"), 3, "counts characters, not bytes");
    }
}
