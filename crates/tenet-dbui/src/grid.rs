//! The results grid, painted by hand: only the rows and columns in view are drawn, so a million
//! rows scroll as fast as ten. Above it, a bar: the filter (Ctrl+F), the rows shown, the export,
//! and the editing controls. A click on a column name sorts locally (asc, desc, none; its menu
//! sorts on the server, filters, hides), a drag on its edge resizes, a click on a cell selects
//! it, Ctrl+C copies, a double click (or Enter, F2) edits an editable result.

use std::collections::BTreeSet;

use egui::{Align2, Color32, FontFamily, FontId, Key, Modifiers, Rect, Sense, Stroke, Ui, pos2, vec2};

use tenet_db::export::{self, Format};

use crate::edit::{Editable, Edits};
use crate::icons::{self, Icon};
use crate::menu::{self, Tone};
use crate::session::ResultSet;
use crate::theme;
use crate::view::{self, ColFilter};
use crate::widgets::{icon_button, plain_button, text_clipped};

struct Editing {
    row: usize,
    col: usize,
    text: String,
    focus: bool,
    multiline: bool,
}

#[derive(Default)]
pub struct GridState {
    /// (row of the cells, column)
    pub selected: Option<(usize, usize)>,
    /// Whole rows selected by their number (rows of the cells).
    pub rows: BTreeSet<usize>,
    /// Display position of the last row clicked, for Shift.
    anchor: Option<usize>,
    editing: Option<Editing>,
    /// The column whose header menu is open.
    menu_col: Option<usize>,
    /// The header menu's "contains" text and its distinct values (column, values, more, ticked).
    contains: String,
    distinct: Option<(usize, Vec<(Option<String>, usize)>, bool, BTreeSet<Option<String>>)>,
    focus_filter: bool,
    /// A rectangle of cells chosen by a drag: (display row, display column) at each corner.
    range: Option<((usize, usize), (usize, usize))>,
    /// A drag from the number column: rows chosen, from this display row.
    row_drag: Option<usize>,
}

impl GridState {
    /// Rows chosen: those selected by number, else the selected cell's row.
    pub fn chosen_rows(&self) -> Vec<usize> {
        if !self.rows.is_empty() {
            return self.rows.iter().copied().collect();
        }
        self.selected.map(|(r, _)| vec![r]).unwrap_or_default()
    }
}

/// The rows an action takes: those of the rectangle dragged, else the rows chosen.
fn action_rows(set: &ResultSet, state: &GridState) -> Vec<usize> {
    match state.range {
        Some(((a, _), (b, _))) if state.rows.is_empty() => (a.min(b)..=a.max(b)).filter(|&d| d < set.view.len(&set.cells)).map(|d| set.view.row(d)).collect(),
        _ => state.chosen_rows(),
    }
}

pub enum GridAction {
    /// Sort on the server by this column (from 0), descending or not; None: no ORDER BY.
    ServerSort(Option<(usize, bool)>),
    /// The export window.
    Export,
    /// The SQL of the changes, then apply.
    PreviewEdits,
    ApplyEdits,
    /// A message for the status toast.
    Info(String),
}

/// The id of the text field of a cell being edited: while it has the focus, the window's own
/// shortcuts (Ctrl+Entrée…) stay off.
pub fn edit_id() -> egui::Id {
    egui::Id::unique("grid-cell-edit")
}

/// The colour of a column type, as in the editor.
pub fn type_color(type_name: &str) -> Color32 {
    match type_name {
        "tinyint" | "smallint" | "mediumint" | "int" | "bigint" | "decimal" | "float" | "double" | "year" | "bit" => theme::ORANGE,
        "date" | "time" | "datetime" | "timestamp" => theme::TEAL,
        "json" => theme::YELLOW,
        "enum" | "set" => theme::PURPLE,
        "blob" | "varbinary" | "binary" | "geometry" => theme::FAINT,
        _ => theme::GREEN,
    }
}

fn measure(set: &mut ResultSet, char_w: f32) {
    if set.widths.len() == set.columns.len() {
        return;
    }
    let rows = set.cells.rows().min(200);
    set.widths = set
        .columns
        .iter()
        .enumerate()
        .map(|(c, col)| {
            let mut chars = col.name.chars().count().max(col.type_name.len()) + 3;
            for r in 0..rows {
                chars = chars.max(set.cells.get(r, c).map_or(4, |s| s.chars().take(60).count()));
            }
            (chars as f32 * char_w + 28.0).clamp(64.0, 440.0)
        })
        .collect();
}

/// The text shown in a cell: one line, at most 400 characters; borrowed when already so.
fn one_line(v: &str) -> std::borrow::Cow<'_, str> {
    let long = v.len() > 400;
    if !long && !v.bytes().any(|b| matches!(b, b'\n' | b'\r' | b'\t')) {
        return std::borrow::Cow::Borrowed(v);
    }
    std::borrow::Cow::Owned(v.chars().take(400).map(|ch| if matches!(ch, '\n' | '\r' | '\t') { '␤' } else { ch }).collect())
}

fn value_color(col: &tenet_db::db::ColumnInfo) -> Color32 {
    match col.type_name {
        _ if col.numeric => theme::ORANGE,
        _ if col.binary => theme::FAINT,
        "date" | "time" | "datetime" | "timestamp" => theme::TEAL,
        "json" => theme::YELLOW,
        "enum" | "set" => theme::PURPLE,
        _ => theme::TEXT,
    }
}

/// Why the result cannot be edited, or None when it can (with the connection's own refusal).
fn read_only_reason(set: &ResultSet, refusal: Option<&str>) -> Option<String> {
    match &set.editable {
        Editable::Yes(_) => refusal.map(|r| format!("Lecture seule : {r}")),
        Editable::No(why) => Some(format!("Lecture seule : {why}")),
        Editable::Checking => Some("Recherche de la clé de la table…".into()),
        Editable::Unknown => Some("Lecture seule : résultat non modifiable".into()),
    }
}

/// A table name for the INSERTs of an export: the result's table, else `export`.
pub fn insert_table(set: &ResultSet) -> String {
    match &set.editable {
        Editable::Yes(t) => t.table.clone(),
        _ => set.columns.iter().find(|c| !c.table.is_empty()).map_or("export".into(), |c| c.table.clone()),
    }
}

/// The formats of a copy, by their key in the settings.
pub const COPY_FORMATS: [(&str, &str, Format); 5] = [("tsv", "TSV", Format::Tsv), ("csv", "CSV", Format::Csv), ("insert", "INSERT", Format::SqlInsert), ("markdown", "Markdown", Format::Markdown), ("json", "JSON", Format::Json)];

pub fn copy_format(key: &str) -> Format {
    COPY_FORMATS.iter().find(|f| f.0 == key).map_or(Format::Tsv, |f| f.2)
}

fn format_name(f: Format) -> &'static str {
    COPY_FORMATS.iter().find(|x| x.2 == f).map_or("TSV", |x| x.1)
}

/// What a copy takes: the rectangle of cells dragged, else the rows chosen (in the order shown),
/// else the selected cell's row; columns shown. The flag: whole rows (a header for TSV).
fn copy_scope(set: &ResultSet, state: &GridState) -> (Vec<usize>, Vec<usize>, bool) {
    let vis = set.view.visible_columns(set.columns.len());
    if let Some(((r0, c0), (r1, c1))) = state.range {
        let rows = (r0.min(r1)..=r0.max(r1)).filter(|&d| d < set.view.len(&set.cells)).map(|d| set.view.row(d)).collect();
        let cols = (c0.min(c1)..=c0.max(c1)).filter_map(|dc| vis.get(dc).copied()).collect();
        return (rows, cols, false);
    }
    if !state.rows.is_empty() {
        let rows = if state.rows.len() == set.cells.rows() { set.view.rows(&set.cells) } else { set.view.rows(&set.cells).into_iter().filter(|r| state.rows.contains(r)).collect() };
        return (rows, vis, true);
    }
    match state.selected {
        Some((r, _)) => (vec![r], vis, true),
        None => (set.view.rows(&set.cells), vis, true),
    }
}

/// Copies in `format` what the selection holds; returns the toast's text.
fn copy_as(ctx: &egui::Context, set: &ResultSet, state: &GridState, format: Format) -> String {
    let (text, toast) = copy_text(set, state, format);
    ctx.copy_text(text);
    toast
}

/// The text of a copy, and the toast that tells it.
fn copy_text(set: &ResultSet, state: &GridState, format: Format) -> (String, String) {
    let (rows, cols, whole) = copy_scope(set, state);
    let v = export::View::new(&set.columns, &set.cells).with_rows(&rows).with_cols(&cols);
    let opts = export::Options { table: insert_table(set), separator: ',', header: whole || format != Format::Tsv, ..Default::default() };
    let text = export::to_string(&v, format, &opts).unwrap_or_default();
    let n = rows.len();
    let what = if whole { format!("{n} ligne{}", if n > 1 { "s" } else { "" }) } else { format!("{n} × {} cellules", cols.len()) };
    (text, format!("{what} copiée{} en {}", if n > 1 || !whole { "s" } else { "" }, format_name(format)))
}

/// The bar above the grid: filter, count, export, editing.
fn bar(ui: &mut Ui, set: &mut ResultSet, state: &mut GridState, salt: u64, refusal: Option<&str>, action: &mut Option<GridAction>) {
    let rows = set.cells.rows();
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.add_space(8.0);
        let (r, _) = ui.allocate_exact_size(vec2(16.0, 28.0), Sense::hover());
        icons::paint(ui.painter(), Icon::Funnel, icons::square(r.center(), 14.0), if set.view.filtering() { theme::ACCENT } else { theme::FAINT });
        let id = egui::Id::unique(("grid-filter", salt));
        let edit = ui.add(egui::TextEdit::singleline(&mut set.view.text).id(id).hint_text("Filtrer les lignes (Ctrl-F)").desired_width(220.0));
        if std::mem::take(&mut state.focus_filter) {
            edit.request_focus();
        }
        if edit.changed() {
            set.view.changed();
        }
        if edit.has_focus() && ui.input(|i| i.key_pressed(Key::Escape)) {
            set.view.text.clear();
            set.view.changed();
        }
        // Filters per column, as chips with a cross.
        let mut remove = None;
        for (c, f) in &set.view.filters {
            let name = set.columns.get(*c).map_or("?", |c| c.name.as_str());
            let label = format!("{name} {}", f.describe());
            let font = FontId::proportional(12.0);
            let g = ui.painter().layout_no_wrap(label, font, theme::TEXT);
            let (rect, resp) = ui.allocate_exact_size(vec2(g.size().x + 34.0, 24.0), Sense::click());
            let p = ui.painter();
            p.rect(rect, 12.0, theme::ACCENT.gamma_multiply(if resp.hovered() { 0.22 } else { 0.14 }), Stroke::new(1.0, theme::ACCENT.gamma_multiply(0.45)), egui::StrokeKind::Inside);
            p.galley(pos2(rect.min.x + 10.0, rect.center().y - g.size().y / 2.0), g, theme::TEXT);
            icons::paint(p, Icon::Cross, icons::square(pos2(rect.max.x - 13.0, rect.center().y), 10.0), theme::TEXT_DIM);
            if resp.on_hover_text("Retirer ce filtre").clicked() {
                remove = Some(*c);
            }
        }
        if let Some(c) = remove {
            set.view.set_filter(c, None);
        }
        let shown = set.view.len(&set.cells);
        let count = if set.view.filtering() {
            format!("{} / {} lignes", tenet_db::sql::complete::group_digits(shown as u64), tenet_db::sql::complete::group_digits(rows as u64))
        } else {
            format!("{} ligne{}", tenet_db::sql::complete::group_digits(rows as u64), if rows > 1 { "s" } else { "" })
        };
        ui.label(egui::RichText::new(count).size(12.0).color(if set.view.filtering() { theme::ACCENT } else { theme::TEXT_DIM }));
        if let Some((c, desc)) = set.view.sort {
            let name = set.columns.get(c).map_or("?", |c| c.name.as_str());
            if ui.add(egui::Label::new(egui::RichText::new(format!("tri local : {name} {}", if desc { "décroissant" } else { "croissant" })).size(12.0).color(theme::ACCENT)).sense(Sense::click())).on_hover_text("Clic : retirer le tri local").clicked() {
                set.view.sort = None;
                set.view.changed();
            }
        }
        if !set.view.hidden.is_empty() && ui.add(egui::Label::new(egui::RichText::new(format!("{} colonne(s) masquée(s)", set.view.hidden.len())).size(12.0).color(theme::YELLOW)).sense(Sense::click())).on_hover_text("Clic : tout afficher").clicked() {
            set.view.hidden.clear();
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.add_space(6.0);
            if icon_button(ui, Icon::Download, "Exporter les résultats (CSV, JSON, INSERT, Markdown, Excel)", set.done && !set.columns.is_empty(), None).clicked() {
                *action = Some(GridAction::Export);
            }
            let reason = read_only_reason(set, refusal);
            let pending = set.edits.as_ref().is_some_and(|e| !e.is_empty(rows));
            match reason {
                None => {
                    if pending {
                        let n = set.edits.as_ref().map_or(0, |e| e.count(rows));
                        if crate::widgets::accent_button(ui, Icon::Check, "Appliquer", true).on_hover_text("Exécute les modifications dans une transaction (tout ou rien)").clicked() {
                            *action = Some(GridAction::ApplyEdits);
                        }
                        if plain_button(ui, Icon::FileText, "Aperçu SQL", true).clicked() {
                            *action = Some(GridAction::PreviewEdits);
                        }
                        if plain_button(ui, Icon::Cross, "Annuler les modifications", true).clicked() {
                            discard(set);
                        }
                        ui.label(egui::RichText::new(format!("{n} modification{}", if n > 1 { "s" } else { "" })).size(12.0).color(theme::YELLOW));
                    }
                    let any_rows = !action_rows(set, state).is_empty();
                    if icon_button(ui, Icon::Trash, "Supprimer les lignes sélectionnées (Suppr)", any_rows, Some(theme::ERROR)).clicked() {
                        delete_rows(set, state);
                    }
                    if icon_button(ui, Icon::Plus, "Ajouter une ligne", true, Some(theme::GREEN)).clicked() {
                        add_row(set, state);
                    }
                    ui.label(egui::RichText::new("modifiable").size(11.5).color(theme::GREEN)).on_hover_text("Double clic, Entrée ou F2 : modifier la cellule ; Ctrl-Suppr : NULL");
                }
                Some(why) if set.query.is_some() || matches!(set.editable, Editable::No(_)) => {
                    let (r, resp) = ui.allocate_exact_size(vec2(18.0, 28.0), Sense::hover());
                    icons::paint(ui.painter(), Icon::Lock, icons::square(r.center(), 13.0), theme::FAINT);
                    resp.on_hover_text(&why);
                    ui.label(egui::RichText::new("lecture seule").size(11.5).color(theme::FAINT)).on_hover_text(why);
                }
                Some(_) => {}
            }
        });
    });
}

fn edits_mut(set: &mut ResultSet) -> &mut Edits {
    let rows = set.cells.rows();
    set.edits.get_or_insert_with(|| Edits::new(rows))
}

/// Gives up the changes: new rows removed.
pub fn discard(set: &mut ResultSet) {
    if let Some(e) = set.edits.take() {
        set.cells.truncate_rows(e.base_rows);
        set.view.changed();
    }
}

fn add_row(set: &mut ResultSet, state: &mut GridState) {
    edits_mut(set);
    for _ in 0..set.columns.len() {
        set.cells.push_null();
    }
    let r = set.cells.rows() - 1;
    set.view.changed();
    state.selected = Some((r, set.view.visible_columns(set.columns.len()).first().copied().unwrap_or(0)));
    state.rows.clear();
}

fn delete_rows(set: &mut ResultSet, state: &mut GridState) {
    let rows = action_rows(set, state);
    let e = edits_mut(set);
    // A second time: kept after all.
    if rows.iter().all(|r| e.deleted.contains(r)) {
        for r in rows {
            e.deleted.remove(&r);
        }
    } else {
        e.deleted.extend(rows);
    }
}

fn editable_cell(set: &ResultSet, refusal: Option<&str>, row: usize, col: usize) -> bool {
    refusal.is_none()
        && match &set.editable {
            Editable::Yes(t) => t.editable.get(col).copied().unwrap_or(false) && !set.cells.is_cut(row, col) && !set.edits.as_ref().is_some_and(|e| e.deleted.contains(&row)),
            _ => false,
        }
}

fn set_value(set: &mut ResultSet, row: usize, col: usize, v: Option<String>) {
    let e = set.edits.get_or_insert_with(|| Edits::new(set.cells.rows()));
    e.set(&set.cells, row, col, v);
}

/// Painted by hand: only the rows and columns in view cost anything, and one interaction covers
/// the whole body (the cell is found from the pointer), so a frame stays well under a millisecond
/// or two whatever the size of the result. `refusal`: why this connection may not be written.
pub fn show(ui: &mut Ui, set: &mut ResultSet, state: &mut GridState, font_size: f32, salt: u64, refusal: Option<&str>, copy_key: &mut String) -> Option<GridAction> {
    let mut action = None;
    let grid_area = ui.available_rect_before_wrap();
    let pointer_in = ui.rect_contains_pointer(grid_area);
    let nothing_focused = ui.memory(|m| m.focused().is_none());
    // Ctrl+F: the filter, when the grid is pointed at or has a selection.
    if (pointer_in || state.selected.is_some()) && ui.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::F)) {
        state.focus_filter = true;
    }
    set.view.refresh(&set.columns, &set.cells);
    bar(ui, set, state, salt, refusal, &mut action);
    set.view.refresh(&set.columns, &set.cells);
    ui.add_space(2.0);

    let mono = FontId::new(font_size * 0.93, FontFamily::Monospace);
    let char_w = ui.fonts_mut(|f| f.glyph_width(&mono, '0'));
    measure(set, char_w);
    let rows = set.view.len(&set.cells);
    let all_cols = set.columns.len();
    let vis = set.view.visible_columns(all_cols);
    let ncols = vis.len();
    let row_h = (font_size * 1.8).round();
    let header_h = (font_size * 2.9).round();
    let first_row = set.query.as_ref().map_or(0, |q| q.offset as usize);
    let num_w = (((first_row + set.cells.rows()).max(1).ilog10() + 1) as f32 * char_w + 22.0).round();
    let server_sort = set.query.as_ref().and_then(|q| q.sort);
    let sortable = set.query.is_some();
    let editable = read_only_reason(set, refusal).is_none();
    let base_rows = set.edits.as_ref().map(|e| e.base_rows);

    // Keys, when no text field has the focus.
    if nothing_focused && state.editing.is_none() {
        let (copy, copy_insert, all, enter, null, del) = ui.input_mut(|i| {
            // Ctrl+C reaches egui as a Copy event, not as a key.
            let before = i.events.len();
            i.events.retain(|e| !matches!(e, egui::Event::Copy));
            let copy = i.events.len() != before || i.consume_key(Modifiers::CTRL, Key::C);
            (
                copy,
                i.consume_key(Modifiers::CTRL | Modifiers::SHIFT, Key::C),
                (pointer_in || state.selected.is_some() || !state.rows.is_empty()) && i.consume_key(Modifiers::CTRL, Key::A),
                i.consume_key(Modifiers::NONE, Key::Enter) || i.consume_key(Modifiers::NONE, Key::F2),
                i.consume_key(Modifiers::CTRL, Key::Delete),
                (editable || sortable) && i.consume_key(Modifiers::NONE, Key::Delete),
            )
        });
        if all {
            state.rows = (0..set.cells.rows()).collect();
            state.range = None;
            state.selected = None;
        }
        // Ctrl+C: one cell as it is; rows or a rectangle in the format chosen (TSV by default).
        // Ctrl+Maj+C: as INSERTs.
        if copy || copy_insert {
            let single = state.range.is_none_or(|(a, b)| a == b) && state.rows.is_empty();
            if copy && single && let Some((r, c)) = state.selected.filter(|&(r, _)| r < set.cells.rows()) {
                let v = set.edits.as_ref().map_or(set.cells.get(r, c), |e| e.value(&set.cells, r, c));
                ui.ctx().copy_text(v.unwrap_or("NULL").to_string());
                action = Some(GridAction::Info("Valeur copiée".into()));
            } else if state.selected.is_some() || !state.rows.is_empty() || state.range.is_some() {
                let f = if copy_insert { Format::SqlInsert } else { copy_format(copy_key) };
                action = Some(GridAction::Info(copy_as(ui.ctx(), set, state, f)));
            }
        }
        if let Some((r, c)) = state.selected {
            if enter && editable_cell(set, refusal, r, c) {
                start_edit(set, state, r, c);
            }
            if null && editable_cell(set, refusal, r, c) {
                set_value(set, r, c, None);
            }
        }
        if del && !action_rows(set, state).is_empty() {
            match read_only_reason(set, refusal) {
                None => delete_rows(set, state),
                Some(why) => action = Some(GridAction::Info(why)),
            }
        }
    }

    // Left edge of each shown column, in content coordinates (after the number column).
    let mut xs = Vec::with_capacity(ncols + 1);
    let mut x = 0.0;
    for &c in &vis {
        xs.push(x);
        x += set.widths[c].round();
    }
    xs.push(x);
    let content_w = x;

    let area = ui.available_rect_before_wrap();
    let header = Rect::from_min_size(area.min, vec2(area.width(), header_h));
    ui.allocate_rect(header, Sense::hover());
    let header_font = FontId::new(font_size * 0.9, FontFamily::Name(crate::fonts::UI_SEMIBOLD.into()));
    let type_font = FontId::new(font_size * 0.7, FontFamily::Monospace);
    let num_font = FontId::new(font_size * 0.8, FontFamily::Monospace);
    let null_font = FontId::new(font_size * 0.78, FontFamily::Monospace);
    let line = Stroke::new(1.0, theme::mix(theme::BG, theme::BORDER, 0.5));

    let mut scroll_x = 0.0;
    let mut body_clip = Rect::NOTHING;
    // (display row, display column), column usize::MAX for the number column.
    let mut hover_cell: Option<(usize, usize)> = None;
    let mut clicked_cell: Option<(usize, usize)> = None;
    let mut body_resp: Option<egui::Response> = None;
    let mut commit: Option<(usize, usize, Option<String>)> = None;
    let mut stop_edit = false;
    let edits = set.edits.as_ref();
    let cells = &set.cells;
    let columns = &set.columns;
    let lv = &set.view;
    let value = |r: usize, c: usize| -> Option<&str> {
        match edits {
            Some(e) => e.value(cells, r, c),
            None => cells.get(r, c),
        }
    };
    egui::ScrollArea::both().id_salt(("grid-scroll", salt)).auto_shrink([false, false]).show_viewport(ui, |ui, view| {
        let size = vec2(num_w + content_w, rows as f32 * row_h);
        let (full, resp) = ui.allocate_exact_size(size.max(view.size()), Sense::click_and_drag());
        let origin = full.min;
        scroll_x = view.min.x;
        body_clip = ui.clip_rect();
        let painter = ui.painter();
        let r0 = (view.min.y / row_h).floor().max(0.0) as usize;
        let r1 = (((view.max.y / row_h).ceil()) as usize).min(rows);
        // Columns in view, past the pinned number column.
        let vx0 = view.min.x;
        let vx1 = view.max.x - num_w;
        let c0 = xs.partition_point(|&x| x <= vx0).saturating_sub(1).min(ncols);
        let c1 = xs.partition_point(|&x| x < vx1).min(ncols);
        let pointer = resp.hover_pos();
        for d in r0..r1 {
            let r = lv.row(d);
            let y = origin.y + d as f32 * row_h;
            let row_selected = state.rows.contains(&r);
            let deleted = edits.is_some_and(|e| e.deleted.contains(&r));
            let new = base_rows.is_some_and(|b| r >= b);
            let stripe = if d % 2 == 1 { theme::mix(theme::BG, theme::RAISED, 0.35) } else { theme::BG };
            let fill = if row_selected {
                theme::mix(theme::BG, theme::SELECTION, 0.6)
            } else if deleted {
                theme::mix(stripe, theme::ERROR, 0.12)
            } else if new {
                theme::mix(stripe, theme::GREEN, 0.08)
            } else {
                stripe
            };
            // The row's background in one rectangle, then the selected cell.
            let row_rect = Rect::from_min_max(pos2(origin.x + num_w, y), pos2(origin.x + num_w + content_w, y + row_h));
            painter.rect_filled(row_rect, 0.0, fill);
            for dc in c0..c1 {
                let c = vis[dc];
                let col = &columns[c];
                let rect = Rect::from_min_max(pos2(origin.x + num_w + xs[dc], y), pos2(origin.x + num_w + xs[dc + 1], y + row_h));
                let changed = edits.is_some_and(|e| e.changes.contains_key(&(r, c)));
                if changed {
                    painter.rect_filled(rect, 0.0, theme::mix(fill, theme::YELLOW, 0.2));
                }
                if let Some(((a0, b0), (a1, b1))) = state.range
                    && (a0.min(a1)..=a0.max(a1)).contains(&d)
                    && (b0.min(b1)..=b0.max(b1)).contains(&dc)
                {
                    painter.rect_filled(rect, 0.0, theme::mix(fill, theme::SELECTION, 0.85));
                }
                if state.selected == Some((r, c)) {
                    painter.rect_filled(rect, 0.0, theme::SELECTION);
                    painter.rect_stroke(rect.shrink(0.5), 2.0, Stroke::new(1.5, theme::ACCENT), egui::StrokeKind::Inside);
                }
                if state.editing.as_ref().is_some_and(|e| e.row == r && e.col == c) {
                    continue;
                }
                let clip = rect.shrink2(vec2(6.0, 0.0)).intersect(body_clip);
                match value(r, c) {
                    None if new && !changed => {
                        text_clipped(painter, clip, pos2(rect.min.x + 10.0, rect.center().y), Align2::LEFT_CENTER, "DEFAULT", null_font.clone(), theme::FAINT);
                    }
                    None => {
                        text_clipped(painter, clip, pos2(rect.min.x + 10.0, rect.center().y), Align2::LEFT_CENTER, "NULL", null_font.clone(), theme::mix(theme::PURPLE, theme::BG, 0.45));
                    }
                    Some(v) => {
                        let shown = one_line(v);
                        let color = if deleted { theme::FAINT } else { value_color(col) };
                        if col.numeric {
                            text_clipped(painter, clip, pos2(rect.max.x - 10.0, rect.center().y), Align2::RIGHT_CENTER, shown, mono.clone(), color);
                        } else {
                            text_clipped(painter, clip, pos2(rect.min.x + 10.0, rect.center().y), Align2::LEFT_CENTER, shown, mono.clone(), color);
                        }
                    }
                }
            }
            if deleted {
                painter.line_segment([pos2(row_rect.min.x, row_rect.center().y), pos2(row_rect.max.x, row_rect.center().y)], Stroke::new(1.0, theme::ERROR.gamma_multiply(0.6)));
            }
        }
        // Column separators: one line each over the visible rows.
        let y0 = origin.y + r0 as f32 * row_h;
        let y1 = origin.y + r1 as f32 * row_h;
        for dc in c0..c1 {
            let x = origin.x + num_w + xs[dc + 1] - 0.5;
            painter.line_segment([pos2(x, y0), pos2(x, y1)], line);
        }
        // The number column, pinned on the left.
        let nx = origin.x + view.min.x;
        for d in r0..r1 {
            let r = lv.row(d);
            let y = origin.y + d as f32 * row_h;
            let rect = Rect::from_min_size(pos2(nx, y), vec2(num_w, row_h));
            let row_selected = state.rows.contains(&r);
            let stripe = if d % 2 == 1 { theme::mix(theme::BG, theme::RAISED, 0.35) } else { theme::BG };
            painter.rect_filled(rect, 0.0, if row_selected { theme::SELECTION } else { theme::mix(stripe, theme::PANEL, 0.6) });
            let new = base_rows.is_some_and(|b| r >= b);
            let label = if new { "+".to_string() } else { (first_row + r + 1).to_string() };
            painter.text(pos2(rect.max.x - 10.0, rect.center().y), Align2::RIGHT_CENTER, label, num_font.clone(), if row_selected { theme::ACCENT } else if new { theme::GREEN } else { theme::FAINT });
        }
        // The cell being edited: a text field over it.
        if let Some(ed) = state.editing.as_mut()
            && let Some(d) = lv.display_of(ed.row)
            && let Some(dc) = vis.iter().position(|&c| c == ed.col)
        {
            let y = origin.y + d as f32 * row_h;
            let h = if ed.multiline { row_h * 5.0 } else { row_h };
            let rect = Rect::from_min_size(pos2(origin.x + num_w + xs[dc], y), vec2((xs[dc + 1] - xs[dc]).max(220.0), h));
            let te = if ed.multiline { egui::TextEdit::multiline(&mut ed.text) } else { egui::TextEdit::singleline(&mut ed.text) };
            let out = ui.put(rect, te.id(edit_id()).font(mono.clone()).margin(egui::Margin::symmetric(8, 4)).background_color(theme::INPUT));
            if std::mem::take(&mut ed.focus) {
                out.request_focus();
            }
            let (esc, enter, ctrl_enter) = ui.input(|i| (i.key_pressed(Key::Escape), i.key_pressed(Key::Enter), i.modifiers.ctrl && i.key_pressed(Key::Enter)));
            if esc {
                stop_edit = true;
            } else if out.lost_focus() || (ed.multiline && ctrl_enter) || (!ed.multiline && enter && out.has_focus()) {
                commit = Some((ed.row, ed.col, Some(ed.text.clone())));
            }
        }
        // Which cell is under the pointer: row and column from the coordinates.
        if let Some(p) = pointer {
            let local = p - origin;
            let d = (local.y / row_h).floor() as usize;
            if d < rows {
                if p.x < nx + num_w {
                    hover_cell = Some((d, usize::MAX));
                } else {
                    let cx = local.x - num_w;
                    let dc = xs.partition_point(|&x| x <= cx).saturating_sub(1);
                    if dc < ncols {
                        hover_cell = Some((d, dc));
                    }
                }
            }
        }
        if resp.clicked() {
            clicked_cell = hover_cell;
        }
        // A drag: a rectangle of cells, or rows from the number column.
        let cell_at = |p: egui::Pos2| -> Option<(usize, usize)> {
            let local = p - origin;
            let d = ((local.y / row_h).floor().max(0.0) as usize).min(rows.saturating_sub(1));
            if rows == 0 {
                return None;
            }
            if p.x < nx + num_w {
                return Some((d, usize::MAX));
            }
            let dc = xs.partition_point(|&x| x <= local.x - num_w).saturating_sub(1).min(ncols.saturating_sub(1));
            (ncols > 0).then_some((d, dc))
        };
        if resp.drag_started()
            && let Some(start) = ui.input(|i| i.pointer.press_origin()).and_then(cell_at)
        {
            if start.1 == usize::MAX {
                state.row_drag = Some(start.0);
                state.range = None;
            } else {
                state.range = Some((start, start));
                state.row_drag = None;
                state.rows.clear();
            }
        }
        if resp.dragged()
            && let Some(now) = resp.interact_pointer_pos().and_then(cell_at)
        {
            if let Some(from) = state.row_drag {
                let (lo, hi) = (from.min(now.0), from.max(now.0));
                state.rows = (lo..=hi).map(|k| lv.row(k)).collect();
                state.selected = None;
            } else if let Some((a, _)) = state.range
                && now.1 != usize::MAX
            {
                state.range = Some((a, now));
                state.selected = Some((lv.row(now.0), vis[now.1]));
            }
        }
        if resp.drag_stopped() {
            state.row_drag = None;
        }
        body_resp = Some(resp);
    });
    if let Some((r, c, v)) = commit {
        // An edit of an unchanged cell to the same text is no change.
        let before = set.edits.as_ref().map_or(set.cells.get(r, c), |e| e.value(&set.cells, r, c)).map(str::to_string);
        if v != before {
            set_value(set, r, c, v);
        }
        state.editing = None;
    }
    if stop_edit {
        state.editing = None;
    }

    // Clicks: a number selects the row (Ctrl adds, Shift extends), a cell selects the cell.
    if let Some((d, dc)) = clicked_cell {
        state.range = None;
        let r = set.view.row(d);
        if dc == usize::MAX {
            let m = ui.input(|i| i.modifiers);
            if m.shift && let Some(a) = state.anchor {
                let (lo, hi) = (a.min(d), a.max(d));
                state.rows.extend((lo..=hi).map(|k| set.view.row(k)));
            } else if m.command {
                if !state.rows.remove(&r) {
                    state.rows.insert(r);
                }
                state.anchor = Some(d);
            } else {
                state.rows = [r].into();
                state.anchor = Some(d);
            }
            state.selected = None;
        } else {
            state.selected = Some((r, vis[dc]));
            state.rows.clear();
            state.anchor = Some(d);
        }
    }
    if let Some(resp) = body_resp {
        let hover = hover_cell.filter(|(_, c)| *c != usize::MAX).map(|(d, dc)| (set.view.row(d), vis[dc]));
        if resp.secondary_clicked()
            && let Some((r, c)) = hover
        {
            if !state.rows.contains(&r) {
                state.rows.clear();
            }
            // A click inside the rectangle keeps it.
            let inside = hover_cell.zip(state.range).is_some_and(|((d, dc), ((a0, b0), (a1, b1)))| (a0.min(a1)..=a0.max(a1)).contains(&d) && (b0.min(b1)..=b0.max(b1)).contains(&dc));
            if !inside {
                state.range = None;
            }
            state.selected = Some((r, c));
        }
        // On a number: its row, unless it is among those chosen.
        if resp.secondary_clicked()
            && let Some((d, usize::MAX)) = hover_cell
        {
            let r = set.view.row(d);
            if !state.rows.contains(&r) {
                state.rows = [r].into();
                state.anchor = Some(d);
            }
            state.range = None;
            state.selected = None;
        }
        if resp.double_clicked()
            && let Some((r, c)) = hover
        {
            if editable_cell(set, refusal, r, c) {
                start_edit(set, state, r, c);
            } else {
                let v = set.edits.as_ref().map_or(set.cells.get(r, c), |e| e.value(&set.cells, r, c));
                resp.ctx.copy_text(v.unwrap_or("NULL").to_string());
                if let Some(why) = read_only_reason(set, refusal).filter(|_| set.query.is_some()) {
                    action = Some(GridAction::Info(format!("Valeur copiée. {why}")));
                }
            }
        }
        cell_menu(&resp, set, state, refusal, &mut action, copy_key);
        // Long values in full, on hover.
        if let Some((r, c)) = hover
            && state.editing.is_none()
            && let Some(v) = set.edits.as_ref().map_or(set.cells.get(r, c), |e| e.value(&set.cells, r, c)).filter(|v| v.len() > 40 && (v.chars().count() > 40 || v.contains('\n')) || v.contains('\n'))
        {
            resp.on_hover_ui_at_pointer(|ui| {
                ui.set_max_width(640.0);
                let shown: String = v.chars().take(4000).collect();
                ui.label(egui::RichText::new(shown).font(FontId::new(font_size * 0.9, FontFamily::Monospace)));
            });
        }
    }

    // The header, scrolled with the body horizontally.
    let painter = ui.painter().with_clip_rect(header.intersect(ui.clip_rect()));
    painter.rect_filled(header, 0.0, theme::PANEL);
    painter.line_segment([header.left_bottom(), header.right_bottom()], Stroke::new(1.0, theme::BORDER));
    let hx = header.min.x + num_w - scroll_x;
    let head_resp = ui.interact(header, egui::Id::unique(("grid-header", salt)), Sense::click_and_drag());
    let pointer = ui.ctx().pointer_hover_pos().filter(|p| header.contains(*p));
    // Column resizing: a drag near a column's right edge.
    let resize_id = egui::Id::unique(("grid-resize", salt));
    let mut resizing: Option<usize> = ui.data(|d| d.get_temp(resize_id));
    let edge_at = |p: egui::Pos2| (0..ncols).find(|&dc| (p.x - (hx + xs[dc + 1])).abs() <= 5.0 && p.x > header.min.x + num_w);
    let near_edge = pointer.and_then(edge_at);
    if head_resp.drag_started() {
        // Là où le bouton a été enfoncé : egui ne déclare le glissement qu'après quelques
        // pixels, quand le pointeur a déjà quitté le bord.
        let origin = ui.input(|i| i.pointer.press_origin()).filter(|p| header.contains(*p));
        resizing = origin.and_then(edge_at).or(near_edge);
        if let (Some(dc), Some(o), Some(p)) = (resizing, origin, pointer) {
            // Le déplacement déjà fait avant que le glissement soit reconnu.
            let c = vis[dc];
            set.widths[c] = (set.widths[c] + (p.x - o.x) - head_resp.drag_delta().x).max(40.0);
        }
    }
    if let Some(dc) = resizing.filter(|&dc| dc < ncols) {
        if head_resp.dragged() {
            let dx = head_resp.drag_delta().x;
            let c = vis[dc];
            set.widths[c] = (set.widths[c] + dx).max(40.0);
        }
        if head_resp.drag_stopped() || !head_resp.dragged() && !head_resp.drag_started() {
            resizing = None;
        }
    }
    ui.data_mut(|d| match resizing {
        Some(c) => {
            d.insert_temp(resize_id, c);
        }
        None => d.remove::<usize>(resize_id),
    });
    if near_edge.is_some() || resizing.is_some() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
    }
    let hovered_col = pointer.filter(|_| near_edge.is_none() && resizing.is_none()).and_then(|p| {
        let cx = p.x - hx;
        let dc = xs.partition_point(|&x| x <= cx).saturating_sub(1);
        (cx >= 0.0 && dc < ncols).then_some(dc)
    });
    let c0 = xs.partition_point(|&x| x <= scroll_x).saturating_sub(1).min(ncols);
    let c1 = xs.partition_point(|&x| x < scroll_x + header.width()).min(ncols);
    for dc in c0..c1 {
        let c = vis[dc];
        let col = &set.columns[c];
        let rect = Rect::from_min_max(pos2(hx + xs[dc], header.min.y), pos2(hx + xs[dc + 1], header.max.y));
        let tint = type_color(col.type_name);
        if hovered_col == Some(dc) {
            painter.rect_filled(rect, 0.0, theme::HOVER);
        }
        painter.rect_filled(Rect::from_min_size(rect.min, vec2(rect.width(), 2.0)), 0.0, theme::mix(theme::PANEL, tint, 0.55));
        let name_color = if col.primary { theme::YELLOW } else { theme::TEXT };
        let mut x = rect.min.x + 10.0;
        if col.primary {
            icons::paint(&painter, Icon::Key, icons::square(pos2(x + 6.0, rect.center().y - 6.0), 12.0), theme::YELLOW);
            x += 17.0;
        }
        let mut right = rect.max.x - 4.0;
        // Sort: local in the accent, on the server in purple; a filter: a funnel.
        let local = set.view.sort.filter(|(sc, _)| *sc == c);
        let server = server_sort.filter(|(sc, _)| *sc == c);
        if let Some((_, desc)) = local.or(server) {
            let color = if local.is_some() { theme::ACCENT } else { theme::PURPLE };
            let r = icons::square(pos2(right - 10.0, rect.center().y), 13.0);
            painter.rect_filled(r.expand(3.0), 4.0, theme::mix(theme::PANEL, color, 0.2));
            icons::paint(&painter, if desc { Icon::ChevronDown } else { Icon::ChevronUp }, r, color);
            right -= 24.0;
        }
        if set.view.filter_of(c).is_some() {
            icons::paint(&painter, Icon::Funnel, icons::square(pos2(right - 8.0, rect.center().y), 12.0), theme::ACCENT);
            right -= 20.0;
        }
        let clip = Rect::from_min_max(pos2(rect.min.x + 4.0, rect.min.y), pos2(right, rect.max.y)).intersect(painter.clip_rect());
        text_clipped(&painter, clip, pos2(x, rect.center().y - 6.0), Align2::LEFT_CENTER, &col.name, header_font.clone(), name_color);
        text_clipped(&painter, clip, pos2(rect.min.x + 10.0, rect.center().y + 9.0), Align2::LEFT_CENTER, col.type_name, type_font.clone(), theme::mix(tint, theme::PANEL, 0.25));
        painter.line_segment([rect.right_top() + vec2(-0.5, 8.0), rect.right_bottom() + vec2(-0.5, -8.0)], Stroke::new(1.0, theme::BORDER));
    }
    // The corner over the number column.
    painter.rect_filled(Rect::from_min_size(header.min, vec2(num_w, header_h)), 0.0, theme::PANEL);
    if let Some(dc) = hovered_col {
        let c = vis[dc];
        let col = &set.columns[c];
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        if head_resp.clicked() {
            // Ascending, descending, none.
            set.view.sort = match set.view.sort {
                Some((sc, false)) if sc == c => Some((c, true)),
                Some((sc, true)) if sc == c => None,
                _ => Some((c, false)),
            };
            set.view.changed();
        }
        if head_resp.secondary_clicked() {
            state.menu_col = Some(c);
            state.contains.clear();
            state.distinct = None;
        }
        let tip = format!("{}{} · {}\nClic : trier ici (sans réexécuter) · clic droit : trier côté serveur, filtrer, masquer", col.name, if col.table.is_empty() { String::new() } else { format!(" ({})", col.table) }, col.type_name);
        head_resp.clone().on_hover_text_at_pointer(tip);
    }
    header_menu(&head_resp, set, state, sortable, &mut action);
    action
}

fn start_edit(set: &ResultSet, state: &mut GridState, r: usize, c: usize) {
    let v = set.edits.as_ref().map_or(set.cells.get(r, c), |e| e.value(&set.cells, r, c)).unwrap_or("").to_string();
    let multiline = v.contains('\n') || v.chars().count() > 200;
    state.editing = Some(Editing { row: r, col: c, text: v, focus: true, multiline });
    state.selected = Some((r, c));
}

/// The menu of a cell: copies, exports, edits.
fn cell_menu(resp: &egui::Response, set: &mut ResultSet, state: &mut GridState, refusal: Option<&str>, action: &mut Option<GridAction>, copy_key: &mut String) {
    let Some((r, c)) = state.selected.or_else(|| state.rows.iter().next().map(|&r| (r, 0))) else { return };
    let can_edit = editable_cell(set, refusal, r, c);
    let row_edit = read_only_reason(set, refusal).is_none();
    resp.context_menu(|ui| {
        menu::width(ui, 280.0);
        let value = set.edits.as_ref().map_or(set.cells.get(r, c), |e| e.value(&set.cells, r, c)).map(str::to_string);
        let (rows, cols, whole) = copy_scope(set, state);
        // What Ctrl+C takes: the cell alone, or the rows or rectangle chosen.
        let single = state.rows.is_empty() && state.range.is_none_or(|(a, b)| a == b);
        if menu::item(ui, Icon::Copy, Tone::Plain, "Copier la valeur", if single { "Ctrl-C" } else { "" }) {
            ui.ctx().copy_text(value.clone().unwrap_or_else(|| "NULL".into()));
        }
        let what = if whole { format!("{} ligne{}", rows.len(), if rows.len() > 1 { "s" } else { "" }) } else { format!("{} × {} cellules", rows.len(), cols.len()) };
        menu::sub(ui, Icon::Copy, Tone::Plain, &format!("Copier en… ({what})"), 240.0, |ui| {
            for (key, label, f) in COPY_FORMATS {
                let keys = if key == copy_key.as_str() && !single { "Ctrl-C" } else if f == Format::SqlInsert { "Ctrl-Maj-C" } else { "" };
                if menu::item(ui, Icon::Copy, Tone::Plain, label, keys) {
                    *action = Some(GridAction::Info(copy_as(ui.ctx(), set, state, f)));
                }
            }
            menu::sep(ui);
            if menu::item(ui, Icon::Column, Tone::Plain, "Nom de la colonne", "") {
                ui.ctx().copy_text(set.columns[c].name.clone());
            }
            menu::sep(ui);
            menu::note(ui, "Format de Ctrl-C pour plusieurs cellules :");
            ui.horizontal_wrapped(|ui| {
                ui.add_space(8.0);
                for (key, label, _) in COPY_FORMATS {
                    if ui.selectable_label(copy_key.as_str() == key, label).clicked() {
                        *copy_key = key.to_string();
                    }
                }
            });
        });
        if menu::item(ui, Icon::Download, Tone::Transfer, "Exporter…", "") {
            *action = Some(GridAction::Export);
        }
        menu::sep(ui);
        if menu::item(ui, Icon::Funnel, Tone::See, "Filtrer sur cette valeur", "") {
            set.view.set_filter(c, Some(ColFilter::Equals(value.clone())));
        }
        if can_edit {
            menu::sep(ui);
            if menu::item(ui, Icon::Edit, Tone::Edit, "Modifier la cellule", "F2") {
                start_edit(set, state, r, c);
            }
            if menu::item(ui, Icon::Null, Tone::Edit, "Mettre à NULL", "Ctrl-Suppr") {
                set_value(set, r, c, None);
            }
            if set.edits.as_ref().is_some_and(|e| e.changes.contains_key(&(r, c)) && !e.is_new(r))
                && menu::item(ui, Icon::Undo, Tone::Edit, "Rétablir la valeur d'origine", "")
                && let Some(e) = set.edits.as_mut()
            {
                e.changes.remove(&(r, c));
            }
        }
        if row_edit {
            menu::sep(ui);
            if menu::item(ui, Icon::Plus, Tone::Add, "Ajouter une ligne", "") {
                add_row(set, state);
            }
            let rows = action_rows(set, state);
            let deleted = set.edits.as_ref().is_some_and(|e| rows.iter().all(|r| e.deleted.contains(r)));
            let what = if rows.len() > 1 { format!("les {} lignes", rows.len()) } else { "la ligne".into() };
            let clicked = if deleted {
                menu::item(ui, Icon::Undo, Tone::Edit, &format!("Ne plus supprimer {what}"), "Suppr")
            } else {
                menu::item(ui, Icon::Trash, Tone::Danger, &format!("Supprimer {what}"), "Suppr")
            };
            if clicked {
                delete_rows(set, state);
            }
        } else if let Some(why) = read_only_reason(set, refusal).filter(|_| set.query.is_some()) {
            menu::sep(ui);
            menu::note(ui, &why);
        }
    });
}

/// The menu of a column name: local and server sort, filters, hiding.
fn header_menu(resp: &egui::Response, set: &mut ResultSet, state: &mut GridState, sortable: bool, action: &mut Option<GridAction>) {
    let Some(c) = state.menu_col.filter(|&c| c < set.columns.len()) else { return };
    resp.context_menu(|ui| {
        menu::width(ui, 270.0);
        let sort = |s: Option<(usize, bool)>, set: &mut ResultSet| {
            set.view.sort = s;
            set.view.changed();
        };
        if menu::item(ui, Icon::SortAsc, Tone::See, "Trier, croissant", "") {
            sort(Some((c, false)), set);
        }
        if menu::item(ui, Icon::SortDesc, Tone::See, "Trier, décroissant", "") {
            sort(Some((c, true)), set);
        }
        if set.view.sort.is_some() && menu::item(ui, Icon::Cross, Tone::Plain, "Retirer le tri", "") {
            sort(None, set);
        }
        if sortable {
            menu::sub(ui, Icon::Database, Tone::See, "Trier sur le serveur (ORDER BY)", 210.0, |ui| {
                if menu::item(ui, Icon::SortAsc, Tone::See, "Croissant (ASC)", "") {
                    *action = Some(GridAction::ServerSort(Some((c, false))));
                }
                if menu::item(ui, Icon::SortDesc, Tone::See, "Décroissant (DESC)", "") {
                    *action = Some(GridAction::ServerSort(Some((c, true))));
                }
                if set.query.as_ref().is_some_and(|q| q.sort.is_some()) && menu::item(ui, Icon::Cross, Tone::Plain, "Sans ORDER BY", "") {
                    *action = Some(GridAction::ServerSort(None));
                }
            });
        }
        menu::sep(ui);
        menu::note(ui, "Filtrer");
        if let Some((r, sc)) = state.selected.filter(|(_, sc)| *sc == c) {
            let v = set.cells.get(r, sc).map(str::to_string);
            let label = format!("Égal à {}", v.as_deref().map_or("NULL".to_string(), |s| format!("« {} »", s.chars().take(30).collect::<String>())));
            if menu::item(ui, Icon::Funnel, Tone::See, &label, "") {
                set.view.set_filter(c, Some(ColFilter::Equals(v)));
            }
        }
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            let edit = ui.add(egui::TextEdit::singleline(&mut state.contains).hint_text("contient…").margin(egui::Margin::symmetric(8, 6)).desired_width(150.0));
            let go = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            if (ui.button("Filtrer").clicked() || go) && !state.contains.is_empty() {
                set.view.set_filter(c, Some(ColFilter::Contains(state.contains.clone())));
                ui.close();
            }
        });
        if menu::item(ui, Icon::Null, Tone::See, "Vide ou NULL", "") {
            set.view.set_filter(c, Some(ColFilter::Empty));
        }
        if menu::item(ui, Icon::Check, Tone::See, "Non NULL", "") {
            set.view.set_filter(c, Some(ColFilter::NotNull));
        }
        menu::sub(ui, Icon::List, Tone::See, "Choisir des valeurs…", 300.0, |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            if state.distinct.as_ref().is_none_or(|d| d.0 != c) {
                let (values, more) = view::distinct(&set.cells, c, 500);
                let ticked = match set.view.filter_of(c) {
                    Some(ColFilter::In(s)) => s.clone(),
                    _ => values.iter().map(|(v, _)| v.clone()).collect(),
                };
                state.distinct = Some((c, values, more, ticked));
            }
            let Some((_, values, more, ticked)) = state.distinct.as_mut() else { return };
            ui.horizontal(|ui| {
                if ui.small_button("Tout").clicked() {
                    *ticked = values.iter().map(|(v, _)| v.clone()).collect();
                }
                if ui.small_button("Rien").clicked() {
                    ticked.clear();
                }
            });
            egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                for (v, n) in values.iter() {
                    let mut on = ticked.contains(v);
                    let label = match v {
                        None => "NULL".to_string(),
                        Some(s) if s.is_empty() => "(vide)".to_string(),
                        Some(s) => s.chars().take(60).collect(),
                    };
                    if crate::widgets::checkbox(ui, &mut on, format!("{label}  ({n})")).changed() {
                        if on {
                            ticked.insert(v.clone());
                        } else {
                            ticked.remove(v);
                        }
                    }
                }
            });
            if *more {
                ui.label(egui::RichText::new("500 valeurs les plus fréquentes").size(11.5).color(theme::FAINT));
            }
            if ui.button("Appliquer").clicked() {
                let all = !*more && ticked.len() == values.len();
                let f = if all { None } else { Some(ColFilter::In(ticked.clone())) };
                set.view.set_filter(c, f);
                ui.close();
            }
        });
        if set.view.filter_of(c).is_some() && menu::item(ui, Icon::Cross, Tone::Plain, "Retirer le filtre", "") {
            set.view.set_filter(c, None);
        }
        menu::sep(ui);
        if set.view.visible_columns(set.columns.len()).len() > 1 && menu::item(ui, Icon::EyeOff, Tone::Plain, "Masquer la colonne", "") {
            set.view.hidden.insert(c);
            set.view.changed();
        }
        if !set.view.hidden.is_empty() && menu::item(ui, Icon::View, Tone::See, &format!("Afficher les colonnes masquées ({})", set.view.hidden.len()), "") {
            set.view.hidden.clear();
            set.view.changed();
        }
        if menu::item(ui, Icon::Copy, Tone::Plain, "Copier le nom", "") {
            ui.ctx().copy_text(set.columns[c].name.clone());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{PagedQuery, ResultSet};
    use tenet_db::db::{Cells, ColumnInfo};

    fn set() -> ResultSet {
        let col = |n: &str| ColumnInfo { name: n.into(), table: "t".into(), type_name: "int", numeric: true, ..Default::default() };
        let mut cells = Cells::new(2);
        for i in 0..5 {
            cells.push_text(&(5 - i).to_string());
            cells.push_text("x");
        }
        let paged = tenet_db::sql::paging::parse("SELECT a, b FROM t").unwrap();
        ResultSet::new(vec![col("a"), col("b")], cells, Some(PagedQuery { paged, sort: None, offset: 0, count: 500 }))
    }

    fn frames(set: &mut ResultSet, state: &mut GridState, target: impl Fn(egui::Pos2, &ResultSet) -> egui::Pos2, double: bool) {
        let ctx = egui::Context::default();
        let mut pos = egui::Pos2::ZERO;
        for frame in 0..8 {
            let click = |pressed: bool| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
            let events = match frame {
                1 => vec![egui::Event::PointerMoved(pos)],
                2 => vec![click(true)],
                3 => vec![click(false)],
                4 if double => vec![click(true)],
                5 if double => vec![click(false)],
                _ => vec![],
            };
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0))), events, ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let top = ui.cursor().min;
                    show(ui, set, state, 14.0, 0, None, &mut String::from("tsv"));
                    pos = target(top, set);
                });
            });
            out.textures_delta.clear();
        }
    }

    /// Delete takes every row of the rectangle dragged, in the order shown; again, it keeps them.
    #[test]
    fn delete_takes_the_dragged_rows() {
        let mut set = set();
        set.editable = Editable::Yes(crate::edit::Target { schema: "s".into(), table: "t".into(), key: vec![0], key_name: "PRIMARY".into(), editable: vec![true, true] });
        set.view.sort = Some((0, false));
        let mut state = GridState { range: Some(((1, 0), (2, 1))), selected: Some((2, 1)), ..Default::default() };
        let ctx = egui::Context::default();
        let press = |set: &mut ResultSet, state: &mut GridState| {
            let key = egui::Event::Key { key: Key::Delete, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0))), events: vec![key], ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| {
                show(ui, set, state, 14.0, 0, None, &mut String::from("tsv"));
            });
            out.textures_delta.clear();
        };
        press(&mut set, &mut state);
        // Sorted ascending, the rows shown second and third are the cells' 3 and 2.
        assert_eq!(set.edits.as_ref().unwrap().deleted, [2, 3].into());
        press(&mut set, &mut state);
        assert!(set.edits.as_ref().unwrap().deleted.is_empty());
    }

    /// The bar above the grid, in points.
    const BAR: f32 = 30.0;

    /// A click on the first header cell sorts locally, without asking the server.
    #[test]
    fn header_click_sorts_locally() {
        let mut set = set();
        let mut state = GridState::default();
        frames(&mut set, &mut state, |top, set| egui::pos2(top.x + 60.0 + set.widths.first().copied().unwrap_or(60.0) / 2.0, top.y + BAR + 15.0), false);
        assert_eq!(set.view.sort, Some((0, false)));
        assert_eq!(set.view.row(0), 4, "the smallest value first");
    }

    /// A click on a body cell selects it.
    #[test]
    fn cell_click_selects() {
        let mut set = set();
        let mut state = GridState::default();
        frames(&mut set, &mut state, |top, set| egui::pos2(top.x + set.widths[0] + 60.0, top.y + BAR + (14.0f32 * 2.9).round() + (14.0f32 * 1.8).round() * 2.5), false);
        assert_eq!(state.selected.map(|(r, _)| r), Some(2));
    }

    /// A double click on a cell of an editable result opens its editor.
    #[test]
    fn double_click_edits() {
        let mut set = set();
        set.editable = Editable::Yes(crate::edit::Target { schema: "s".into(), table: "t".into(), key: vec![0], key_name: "PRIMARY".into(), editable: vec![true, true] });
        let mut state = GridState::default();
        frames(&mut set, &mut state, |top, set| egui::pos2(top.x + set.widths[0] + 60.0, top.y + BAR + (14.0f32 * 2.9).round() + (14.0f32 * 1.8).round() * 1.5), true);
        assert!(state.editing.as_ref().is_some_and(|e| e.row == 1 && e.col == 1));
        // Read only: no editor.
        let mut set2 = self::set();
        set2.editable = Editable::No("test".into());
        let mut state = GridState::default();
        frames(&mut set2, &mut state, |top, set| egui::pos2(top.x + set.widths[0] + 60.0, top.y + BAR + (14.0f32 * 2.9).round() + (14.0f32 * 1.8).round() * 1.5), true);
        assert!(state.editing.is_none());
    }

    /// Rows chosen: TSV with a header, INSERT on the result's table; a rectangle: its cells only.
    #[test]
    fn copies() {
        let mut set = set();
        let mut state = GridState::default();
        state.rows = [1, 3].into();
        let (text, toast) = copy_text(&set, &state, Format::Tsv);
        assert_eq!(text, "a\tb\n4\tx\n2\tx");
        assert_eq!(toast, "2 lignes copiées en TSV");
        let (text, toast) = copy_text(&set, &state, Format::SqlInsert);
        assert!(text.starts_with("INSERT INTO `t` (`a`, `b`) VALUES"), "{text}");
        assert_eq!(toast, "2 lignes copiées en INSERT");
        // The order shown: sorted locally, row 3 (value 2) comes first.
        set.view.sort = Some((0, false));
        set.view.changed();
        set.view.refresh(&set.columns.clone(), &set.cells.clone());
        assert_eq!(copy_text(&set, &state, Format::Tsv).0, "a\tb\n2\tx\n4\tx");
        state.rows.clear();
        state.range = Some(((0, 1), (1, 1)));
        let (text, toast) = copy_text(&set, &state, Format::Tsv);
        assert_eq!(text, "x\nx");
        assert_eq!(toast, "2 × 1 cellules copiées en TSV");
        assert_eq!(copy_format("insert"), Format::SqlInsert);
        assert_eq!(copy_format("?"), Format::Tsv);
    }

    /// Time of a frame of 500 rows x 32 columns, scrolling: `cargo test --release -- --ignored bench --nocapture`.
    #[test]
    #[ignore]
    fn bench_frame() {
        for (label, sorted) in [("sans tri", false), ("tri + filtre local", true)] {
            let col = |n: usize| ColumnInfo { name: format!("colonne_{n}"), table: "t".into(), type_name: if n % 3 == 0 { "int" } else { "varchar" }, numeric: n % 3 == 0, primary: n == 0, ..Default::default() };
            let mut cells = Cells::new(32);
            for r in 0..500 {
                for c in 0..32 {
                    cells.push_text(&format!("valeur {r} {c} un peu longue"));
                }
            }
            let paged = tenet_db::sql::paging::parse("SELECT * FROM t").unwrap();
            let mut set = ResultSet::new((0..32).map(col).collect(), cells, Some(PagedQuery { paged, sort: None, offset: 0, count: 500 }));
            if sorted {
                set.view.sort = Some((1, true));
                set.view.text = "valeur".into();
                set.view.changed();
            }
            let ctx = egui::Context::default();
            let mut state = GridState::default();
            let mut times = Vec::new();
            for frame in 0..120 {
                let events = vec![egui::Event::PointerMoved(egui::pos2(700.0, 500.0)), egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: egui::vec2(0.0, -20.0), modifiers: Default::default(), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Unknown }];
                let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(2400.0, 1400.0))), events, time: Some(frame as f64 / 120.0), ..Default::default() };
                let t = std::time::Instant::now();
                let mut out = ctx.run_ui(input, |ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        show(ui, &mut set, &mut state, 14.0, 0, None, &mut String::from("tsv"));
                    });
                });
                let prims = ctx.tessellate(std::mem::take(&mut out.shapes), out.pixels_per_point);
                times.push(t.elapsed());
                let _ = prims;
                out.textures_delta.clear();
            }
            times.sort();
            eprintln!("frame grille ({label}) : médiane {:?}, p95 {:?}, max {:?}", times[60], times[114], times[119]);
        }
    }
}
