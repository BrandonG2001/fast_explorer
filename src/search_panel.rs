//! The search panel (Ctrl+Shift+F): a query box and a results table under the listers.

use std::path::{Path, PathBuf};

use egui::{Align, Key, Layout, RichText, Sense, TextEdit, Ui};
use egui_extras::{Column, TableBuilder};

use crate::search::{Scope, Search};

/// The panel's state: what was typed and the search it started.
#[derive(Debug, Default)]
pub struct SearchPanel {
    open: bool,
    query: String,
    everywhere: bool,
    search: Option<Search>,
    focus_query: bool,
}

impl SearchPanel {
    /// Whether the panel is showing.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Show or hide the panel; showing it puts the cursor in the query box.
    pub fn toggle(&mut self) {
        self.open = !self.open;
        self.focus_query = self.open;
    }

    /// Draw the panel.
    ///
    /// # Arguments
    ///
    /// * `ui` - Where to draw.
    /// * `folder` - The active lister's folder (searched unless "Everywhere" is on).
    ///
    /// # Returns
    ///
    /// A result the user clicked, to be revealed in the lister.
    pub fn show(&mut self, ui: &mut Ui, folder: &Path) -> Option<PathBuf> {
        if let Some(search) = &mut self.search {
            search.poll();
        }
        ui.horizontal(|ui| {
            let label = ui.label("Search for");
            let response = ui
                .add(
                    TextEdit::singleline(&mut self.query)
                        .hint_text("Words, or wildcards such as *.rs")
                        .desired_width(320.0),
                )
                .labelled_by(label.id);
            if std::mem::take(&mut self.focus_query) {
                response.request_focus();
            }
            let submitted =
                response.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter));
            ui.checkbox(&mut self.everywhere, "Everywhere");
            // An empty query would make Everything list every file; search for nothing.
            let has_query = !self.query.trim().is_empty();
            if (ui.button("Search").clicked() || submitted) && has_query {
                let scope = if self.everywhere {
                    Scope::Everywhere
                } else {
                    Scope::Folder(folder.to_path_buf())
                };
                self.search = Some(Search::start(&self.query, scope, ui.ctx()));
            }
            if let Some(search) = &self.search {
                status(ui, search);
            }
        });
        results_table(ui, self.search.as_ref()?)
    }
}

/// "Searching... / 42 results (Everything)", with a Stop button while running.
fn status(ui: &mut Ui, search: &Search) {
    if search.is_running() {
        ui.spinner();
        if ui.button("Stop").clicked() {
            search.cancel();
        }
    }
    let count = search.results().len();
    let more = if search.is_truncated() { "+" } else { "" };
    ui.weak(format!(
        "{count}{more} results ({})",
        search.engine().label()
    ));
}

/// The results, virtualized like the lister; clicking a row reveals it.
fn results_table(ui: &mut Ui, search: &Search) -> Option<PathBuf> {
    let results = search.results();
    let row_height = ui.text_style_height(&egui::TextStyle::Body) + 4.0;
    let mut clicked = None;
    TableBuilder::new(ui)
        .id_salt("search_results")
        .striped(true)
        .resizable(true)
        .sense(Sense::click())
        .cell_layout(Layout::left_to_right(Align::Center))
        .column(Column::initial(220.0).at_least(80.0).clip(true))
        .column(Column::remainder().at_least(120.0).clip(true))
        .column(Column::initial(72.0).at_least(40.0))
        .column(Column::initial(122.0).at_least(60.0).clip(true))
        .auto_shrink(false)
        .header(row_height, |mut header| {
            for title in ["Name", "Folder", "Size", "Modified"] {
                header.col(|ui| {
                    ui.strong(title);
                });
            }
        })
        .body(|body| {
            body.rows(row_height, results.len(), |mut row| {
                let hit = &results[row.index()];
                for text in [
                    hit.name(),
                    hit.folder(),
                    hit.size_text(),
                    hit.modified_text(),
                ] {
                    row.col(|ui| {
                        let text = RichText::new(text);
                        let text = if hit.is_dir() { text.strong() } else { text };
                        ui.add(egui::Label::new(text).selectable(false).truncate());
                    });
                }
                if row.response().clicked() {
                    clicked = Some(hit.path().to_path_buf());
                }
            });
        });
    clicked
}
