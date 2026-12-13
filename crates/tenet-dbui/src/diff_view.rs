//! Structure comparison window: a reference (connection, schema, table or the whole schema) and
//! a target to bring in line; the differences as a list to tick, and the ALTER script of the
//! ticked ones, ready to copy, open in the target's editor or run there.

use std::collections::HashSet;
use std::sync::mpsc::{Receiver, channel};

use tenet_db::structure::{self, Change, DiffItem, Object, TableDef};
use egui::{Align, Align2, Color32, FontFamily, FontId, Layout, RichText, Sense, Stroke, Ui, pos2, vec2};

use super::App;
use crate::icons::{self, Icon};
use crate::session::State;
use crate::theme;
use crate::widgets::{self, dialog_frame, icon_button, semibold};

#[derive(Clone, Default, PartialEq)]
pub struct Side {
    pub conn_id: String,
    pub db: String,
    /// Empty: the whole schema.
    pub table: String,
}

type Fetched = Result<(Vec<TableDef>, Vec<TableDef>), String>;

pub struct DiffDialog {
    pub reference: Side,
    pub target: Side,
    rx: Option<Receiver<Fetched>>,
    items: Vec<DiffItem>,
    chosen: Vec<bool>,
    error: Option<String>,
    /// What was compared: the script is written for this target.
    compared: Option<(Side, Side, String)>,
    script: String,
    dirty: bool,
    selected: Option<usize>,
    filter: String,
    collapsed: HashSet<String>,
}

impl DiffDialog {
    pub fn new(reference: Side, target: Side) -> Self {
        Self { reference, target, rx: None, items: Vec::new(), chosen: Vec::new(), error: None, compared: None, script: String::new(), dirty: false, selected: None, filter: String::new(), collapsed: HashSet::new() }
    }

    fn rebuild(&mut self) {
        if let Some((r, t, header)) = &self.compared {
            let _ = r;
            self.script = structure::script(&self.items, &self.chosen, Some(&t.db), header);
        }
        self.dirty = false;
    }
}

fn change_style(c: Change) -> (&'static str, Color32) {
    match c {
        Change::Added => ("+", theme::GREEN),
        Change::Removed => ("−", theme::ERROR),
        Change::Modified => ("~", theme::ORANGE),
    }
}

fn side_label(app: &App, s: &Side) -> String {
    let conn = app.sessions.iter().find(|x| x.conn.id == s.conn_id).map_or("?", |x| x.conn.name.as_str());
    if s.table.is_empty() { format!("{conn} · {}", s.db) } else { format!("{conn} · {}.{}", s.db, s.table) }
}

impl App {
    /// Opens the window with `reference` filled in; the target on the same connection, to choose.
    pub(super) fn open_diff(&mut self, conn_id: String, db: String, table: String) {
        let target = Side { conn_id: conn_id.clone(), db: String::new(), table: String::new() };
        self.diff = Some(DiffDialog::new(Side { conn_id, db, table }, target));
    }

    pub(super) fn start_compare_pub(&mut self, ctx: &egui::Context) {
        self.start_compare(ctx);
    }

    fn start_compare(&mut self, ctx: &egui::Context) {
        let Some(d) = &mut self.diff else { return };
        let server = |id: &str| self.sessions.iter().find(|s| s.conn.id == id).and_then(|s| s.server.clone());
        let (Some(sa), Some(sb)) = (server(&d.reference.conn_id), server(&d.target.conn_id)) else {
            d.error = Some("Les deux connexions doivent être ouvertes.".into());
            return;
        };
        if d.reference.db.is_empty() || d.target.db.is_empty() {
            d.error = Some("Choisissez un schéma de chaque côté.".into());
            return;
        }
        if d.reference.table.is_empty() && !d.target.table.is_empty() {
            d.error = Some("Une table de référence est nécessaire pour comparer à une table.".into());
            return;
        }
        if d.reference == d.target {
            d.error = Some("La référence et la cible sont identiques.".into());
            return;
        }
        let (ra, rb) = (d.reference.clone(), d.target.clone());
        let (tx, rx) = channel();
        d.rx = Some(rx);
        d.error = None;
        let repaint = ctx.clone();
        self.rt.spawn(async move {
            let only_a = (!ra.table.is_empty()).then(|| vec![ra.table.clone()]);
            let tb = if rb.table.is_empty() { ra.table.clone() } else { rb.table.clone() };
            let only_b = (!tb.is_empty()).then(|| vec![tb]);
            let (a, b) = tokio::join!(structure::fetch(&sa, &ra.db, only_a.as_deref()), structure::fetch(&sb, &rb.db, only_b.as_deref()));
            let _ = tx.send(a.and_then(|a| b.map(|b| (a, b))));
            repaint.request_repaint();
        });
    }

    fn poll_diff(&mut self) {
        let Some(d) = &mut self.diff else { return };
        let Some(rx) = &d.rx else { return };
        let Ok(r) = rx.try_recv() else { return };
        d.rx = None;
        let (a, b) = match r {
            Ok(x) => x,
            Err(e) => {
                d.error = Some(e);
                return;
            }
        };
        let (r, t) = (d.reference.clone(), d.target.clone());
        // A bug in the comparison is shown here, not a crash of the whole application.
        let computed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<Vec<DiffItem>, String> {
        Ok(if r.table.is_empty() {
            structure::diff_schemas(&a, &r.db, &b, &t.db)
        } else {
            match (a.first(), b.first()) {
                (None, _) => return Err(format!("Table « {} » introuvable dans {}.", r.table, r.db)),
                // Missing in the target: created there.
                (Some(_), None) => structure::diff_schemas(&a, &r.db, &[], &t.db),
                (Some(x), Some(y)) => {
                    let mut v = Vec::new();
                    structure::diff_table(x, y, &mut v);
                    v
                }
            }
        })
        }));
        let items = match computed {
            Ok(Ok(items)) => items,
            Ok(Err(e)) => {
                d.error = Some(e);
                return;
            }
            Err(_) => {
                d.error = Some("Erreur interne pendant la comparaison.".into());
                return;
            }
        };
        let header = format!("Synchronisation de structure : {} → {}", side_label(self, &r), side_label(self, &t));
        let d = self.diff.as_mut().unwrap();
        d.chosen = items.iter().map(|i| i.default_on).collect();
        d.items = items;
        d.selected = None;
        d.collapsed.clear();
        d.compared = Some((r, t, header));
        d.rebuild();
    }

    pub(super) fn diff_dialog(&mut self, ctx: &egui::Context) {
        if self.diff.is_none() {
            return;
        }
        self.poll_diff();
        let screen = ctx.content_rect();
        // Inside the frame's margins (22 on each side).
        let (w, h) = ((screen.width() * 0.94).min(1500.0) - 44.0, (screen.height() * 0.92).min(1000.0) - 44.0);
        let mut close = false;
        let mut compare = false;
        let mut run = false;
        let mut open_editor = false;
        let mut load: Vec<(String, String)> = Vec::new();
        // Choices for the selectors, read before borrowing the dialog.
        let sessions: Vec<(String, String, bool)> = self.sessions.iter().filter(|s| s.state == State::Ready).map(|s| (s.conn.id.clone(), s.conn.name.clone(), s.conn.production)).collect();
        let catalog_of = |id: &str, db: &str| -> (Vec<String>, Option<Vec<String>>) {
            let Some(s) = self.sessions.iter().find(|s| s.conn.id == id) else { return (Vec::new(), None) };
            let dbs = s.catalog.databases.iter().map(|d| d.name.clone()).collect();
            let tables = s.catalog.databases.iter().find(|d| d.name == db).and_then(|d| d.tables.as_ref()).map(|t| t.iter().map(|t| t.name.clone()).collect());
            (dbs, tables)
        };
        let d0 = self.diff.as_ref().unwrap();
        let ref_cat = catalog_of(&d0.reference.conn_id, &d0.reference.db);
        let tgt_cat = catalog_of(&d0.target.conn_id, &d0.target.db);
        let target_prod = sessions.iter().find(|s| s.0 == d0.target.conn_id).is_some_and(|s| s.2);
        let d = self.diff.as_mut().unwrap();
        egui::Modal::new(egui::Id::unique("diff")).frame(dialog_frame()).show(ctx, |ui| {
            ui.set_width(w);
            ui.set_height(h);
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::hover());
                icons::paint(ui.painter(), Icon::Diff, r, theme::CYAN);
                ui.label(RichText::new("Comparer des structures").font(semibold(18.0)));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if icon_button(ui, Icon::Cross, "Fermer (Échap)", true, None).clicked() {
                        close = true;
                    }
                });
            });
            ui.add_space(12.0);
            // The two sides.
            let card_w = (w - 64.0) / 2.0;
            ui.horizontal(|ui| {
                side_card(ui, "RÉFÉRENCE", "le modèle", theme::CYAN, &mut d.reference, &sessions, &ref_cat, card_w, "ref", &mut load);
                ui.vertical(|ui| {
                    ui.add_space(52.0);
                    if icon_button(ui, Icon::Diff, "Inverser référence et cible", true, None).clicked() {
                        std::mem::swap(&mut d.reference, &mut d.target);
                    }
                });
                side_card(ui, "À METTRE À JOUR", if target_prod { "PRODUCTION" } else { "la cible" }, if target_prod { theme::ERROR } else { theme::ORANGE }, &mut d.target, &sessions, &tgt_cat, card_w, "tgt", &mut load);
            });
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let busy = d.rx.is_some();
                if widgets::accent_button(ui, Icon::Diff, if busy { "Lecture des structures…" } else { "Comparer" }, !busy).clicked() {
                    compare = true;
                }
                if busy {
                    ui.add(egui::Spinner::new().color(theme::CYAN));
                }
                if let Some(e) = &d.error {
                    ui.label(RichText::new(e).color(theme::ERROR));
                } else if d.compared.is_some() {
                    let n = d.items.len();
                    let on = d.chosen.iter().filter(|c| **c).count();
                    if n == 0 {
                        ui.label(RichText::new("✓ Structures identiques").color(theme::GREEN).font(semibold(14.0)));
                    } else {
                        ui.label(RichText::new(format!("{n} différence{}", if n > 1 { "s" } else { "" })).color(theme::TEXT).font(semibold(14.0)));
                        ui.label(RichText::new(format!("· {on} cochée{}", if on > 1 { "s" } else { "" })).color(theme::TEXT_DIM));
                    }
                }
            });
            ui.add_space(10.0);
            if d.compared.is_none() {
                ui.add_space(40.0);
                ui.vertical_centered(|ui| {
                    ui.label(RichText::new("Choisissez la référence et la cible, puis « Comparer ».").color(theme::TEXT_DIM).size(15.0));
                    ui.label(RichText::new("Sans table choisie, tout le schéma est comparé.").color(theme::FAINT));
                });
                return;
            }
            let body_h = ui.available_height() - 52.0;
            ui.horizontal_top(|ui| {
                let list_w = (w * 0.42).max(360.0);
                ui.allocate_ui_with_layout(vec2(list_w, body_h), Layout::top_down(Align::Min), |ui| {
                    ui.set_min_size(vec2(list_w, body_h));
                    diff_list(ui, d, body_h);
                });
                ui.add_space(12.0);
                ui.allocate_ui_with_layout(vec2(ui.available_width(), body_h), Layout::top_down(Align::Min), |ui| {
                    ui.set_min_size(vec2(ui.available_width(), body_h));
                    sql_panel(ui, &d.script, body_h);
                });
            });
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let any = d.chosen.iter().any(|c| *c);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let label = if target_prod { "Exécuter sur la cible (PRODUCTION)" } else { "Exécuter sur la cible" };
                    if widgets::accent_button(ui, Icon::Play, label, any).clicked() {
                        run = true;
                    }
                    if widgets::plain_button(ui, Icon::FileText, "Ouvrir dans l'éditeur de la cible", any).clicked() {
                        open_editor = true;
                    }
                    if widgets::plain_button(ui, Icon::Copy, "Copier le SQL", any).clicked() {
                        ui.ctx().copy_text(d.script.clone());
                    }
                });
            });
        });
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            close = true;
        }
        if let Some(d) = &mut self.diff
            && d.dirty
        {
            d.rebuild();
        }
        for (id, db) in load {
            if let Some(s) = self.sessions.iter_mut().find(|s| s.conn.id == id) {
                s.load_tables(&db);
            }
        }
        if compare {
            self.start_compare(ctx);
        }
        if open_editor || run {
            let d = self.diff.as_ref().unwrap();
            let script = d.script.clone();
            let target = d.compared.as_ref().map(|c| c.1.conn_id.clone()).unwrap_or_default();
            if let Some(i) = self.sessions.iter().position(|s| s.conn.id == target) {
                self.active = i;
                if open_editor {
                    let s = &mut self.sessions[i];
                    let sep = if s.editor.text.trim().is_empty() { "" } else { "\n\n" };
                    s.editor.cursor = s.editor.text.len();
                    s.editor.selection = None;
                    s.editor.insert(ctx, &format!("{sep}{script}"));
                    self.info("Script ajouté à l'éditeur de la cible");
                } else {
                    let list: Vec<String> = tenet_db::sql::split::statements(&script).into_iter().map(|r| script[r].to_string()).collect();
                    self.run_list(list);
                }
                close = true;
            }
        }
        if close {
            self.diff = None;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn side_card(ui: &mut Ui, title: &str, subtitle: &str, color: Color32, side: &mut Side, sessions: &[(String, String, bool)], cat: &(Vec<String>, Option<Vec<String>>), width: f32, salt: &str, load: &mut Vec<(String, String)>) {
    egui::Frame::new().fill(theme::mix(theme::PANEL, color, 0.06)).stroke(Stroke::new(1.0, theme::mix(theme::BORDER, color, 0.45))).corner_radius(10).inner_margin(egui::Margin::same(14)).show(ui, |ui| {
        ui.set_width(width - 28.0);
        ui.vertical(|ui| {
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(4.0, 16.0), Sense::hover());
            ui.painter().rect_filled(r, 2.0, color);
            ui.label(RichText::new(title).font(semibold(12.5)).color(color));
            ui.label(RichText::new(subtitle).size(12.0).color(theme::FAINT));
        });
        ui.add_space(8.0);
        let field_w = width - 28.0;
        let names: Vec<String> = sessions.iter().map(|s| s.1.clone()).collect();
        let current = sessions.iter().find(|s| s.0 == side.conn_id).map_or("(connexion ouverte)".to_string(), |s| s.1.clone());
        if let Some(n) = widgets::search_combo(ui, ("diff-conn", salt), &current, &names, field_w, Some((Icon::Plug, color)))
            && let Some(s) = sessions.iter().find(|s| s.1 == n)
            && s.0 != side.conn_id
        {
            side.conn_id = s.0.clone();
            side.db.clear();
            side.table.clear();
        }
        ui.add_space(6.0);
        let db_label = if side.db.is_empty() { "(schéma)".to_string() } else { side.db.clone() };
        if let Some(db) = widgets::search_combo(ui, ("diff-db", salt), &db_label, &cat.0, field_w, Some((Icon::Database, theme::YELLOW))) {
            side.db = db;
            side.table.clear();
            load.push((side.conn_id.clone(), side.db.clone()));
        }
        ui.add_space(6.0);
        const WHOLE: &str = "(tout le schéma)";
        let mut tables = vec![WHOLE.to_string()];
        if let Some(t) = &cat.1 {
            tables.extend(t.iter().cloned());
        } else if !side.db.is_empty() {
            load.push((side.conn_id.clone(), side.db.clone()));
        }
        let t_label = if side.table.is_empty() { WHOLE.to_string() } else { side.table.clone() };
        if let Some(t) = widgets::search_combo(ui, ("diff-table", salt), &t_label, &tables, field_w, Some((Icon::Table, theme::ACCENT))) {
            side.table = if t == WHOLE { String::new() } else { t };
        }
        });
    });
}

/// The differences, grouped by table, each with its box.
fn diff_list(ui: &mut Ui, d: &mut DiffDialog, height: f32) {
    ui.horizontal(|ui| {
        ui.add(egui::TextEdit::singleline(&mut d.filter).hint_text("Filtrer…").desired_width(ui.available_width() - 170.0));
        if ui.small_button("Tout cocher").clicked() {
            d.chosen.iter_mut().for_each(|c| *c = true);
            d.dirty = true;
        }
        if ui.small_button("Aucun").clicked() {
            d.chosen.iter_mut().for_each(|c| *c = false);
            d.dirty = true;
        }
    });
    ui.add_space(6.0);
    // « table » : les tables qui le contiennent ; « table.col » : leurs éléments qui contiennent « col ».
    let filter = tenet_db::fuzzy::TreeFilter::parse(&d.filter);
    // Tables in first-seen order.
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    for (i, it) in d.items.iter().enumerate() {
        if !filter.is_empty() && (filter.schema_marks(&it.table).is_none() || filter.table_marks(&it.name).is_none()) {
            continue;
        }
        match groups.iter_mut().find(|(t, _)| *t == it.table) {
            Some((_, v)) => v.push(i),
            None => groups.push((it.table.clone(), vec![i])),
        }
    }
    let detail_h = if d.selected.is_some() { 130.0 } else { 0.0 };
    egui::Frame::new().fill(theme::INPUT).corner_radius(8).stroke(Stroke::new(1.0, theme::BORDER)).inner_margin(egui::Margin::same(4)).show(ui, |ui| {
        egui::ScrollArea::vertical().id_salt("diff-list").max_height(height - 50.0 - detail_h).auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            for (table, idx) in &groups {
                // A whole-table item (created, dropped, view) stands alone; otherwise a header.
                let whole = idx.len() == 1 && matches!(d.items[idx[0]].object, Object::Table | Object::View) && d.items[idx[0]].name == *table;
                if whole {
                    item_row(ui, d, idx[0], 0.0, true);
                    continue;
                }
                let on = idx.iter().filter(|&&i| d.chosen[i]).count();
                let open = !d.collapsed.contains(table);
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::click());
                if resp.hovered() {
                    ui.painter().rect_filled(rect, 6.0, theme::HOVER);
                }
                let p = ui.painter();
                icons::paint(p, if open { Icon::ChevronDown } else { Icon::ChevronRight }, icons::square(pos2(rect.min.x + 12.0, rect.center().y), 12.0), theme::TEXT_DIM);
                // The group's box: all, none or some.
                let cb = icons::square(pos2(rect.min.x + 34.0, rect.center().y), 15.0);
                checkbox_paint(p, cb, if on == idx.len() { Some(true) } else if on == 0 { Some(false) } else { None });
                icons::paint(p, Icon::Table, icons::square(pos2(rect.min.x + 56.0, rect.center().y), 14.0), theme::ACCENT);
                p.text(pos2(rect.min.x + 68.0, rect.center().y), Align2::LEFT_CENTER, table, FontId::new(13.5, FontFamily::Name(crate::fonts::UI_SEMIBOLD.into())), theme::TEXT);
                p.text(pos2(rect.max.x - 10.0, rect.center().y), Align2::RIGHT_CENTER, format!("{on}/{}", idx.len()), FontId::new(12.0, FontFamily::Monospace), theme::FAINT);
                if resp.clicked() {
                    let over_box = resp.interact_pointer_pos().is_some_and(|q| cb.expand(5.0).contains(q));
                    if over_box {
                        let all = on < idx.len();
                        for &i in idx {
                            d.chosen[i] = all;
                        }
                        d.dirty = true;
                    } else if open {
                        d.collapsed.insert(table.clone());
                    } else {
                        d.collapsed.remove(table);
                    }
                }
                if open {
                    for &i in idx {
                        item_row(ui, d, i, 22.0, false);
                    }
                }
            }
            if groups.is_empty() {
                ui.add_space(20.0);
                ui.vertical_centered(|ui| ui.label(RichText::new(if d.items.is_empty() { "Aucune différence" } else { "Rien ne correspond au filtre" }).color(theme::FAINT)));
            }
        });
    });
    // The selected difference, both sides.
    if let Some(i) = d.selected.filter(|&i| i < d.items.len()) {
        let it = &d.items[i];
        ui.add_space(6.0);
        egui::Frame::new().fill(theme::PANEL).corner_radius(8).inner_margin(egui::Margin::same(10)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.set_height(detail_h - 26.0);
            egui::ScrollArea::vertical().id_salt("diff-detail").show(ui, |ui| {
                let mono = FontId::new(12.5, FontFamily::Monospace);
                let line = |ui: &mut Ui, label: &str, color: Color32, text: Option<&str>| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(label).color(color).size(12.0).strong());
                        match text {
                            Some(t) if !t.is_empty() => ui.label(RichText::new(t.lines().take(12).collect::<Vec<_>>().join("\n")).font(mono.clone()).color(theme::TEXT)),
                            Some(_) => ui.label(RichText::new("présente").color(theme::TEXT_DIM)),
                            None => ui.label(RichText::new("absente").color(theme::FAINT).italics()),
                        };
                    });
                };
                line(ui, "Référence", theme::CYAN, it.reference.as_deref());
                line(ui, "Cible       ", theme::ORANGE, it.target.as_deref());
            });
        });
    }
}

pub(super) fn checkbox_paint(p: &egui::Painter, r: egui::Rect, state: Option<bool>) {
    let on = state != Some(false);
    p.rect(r, 4.0, if on { theme::ACCENT } else { theme::INPUT }, Stroke::new(1.2, if on { theme::ACCENT } else { theme::TEXT_DIM }), egui::StrokeKind::Inside);
    match state {
        Some(true) => {
            let c = r.center();
            p.line(vec![c + vec2(-3.5, 0.2), c + vec2(-1.0, 2.8), c + vec2(3.8, -2.6)], Stroke::new(1.8, theme::BG));
        }
        None => {
            p.line_segment([r.center() + vec2(-3.5, 0.0), r.center() + vec2(3.5, 0.0)], Stroke::new(1.8, theme::BG));
        }
        Some(false) => {}
    }
}

fn item_row(ui: &mut Ui, d: &mut DiffDialog, i: usize, indent: f32, standalone: bool) {
    let it = &d.items[i];
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::click());
    let selected = d.selected == Some(i);
    let p = ui.painter();
    if selected {
        p.rect_filled(rect, 6.0, theme::SELECTION);
    } else if resp.hovered() {
        p.rect_filled(rect, 6.0, theme::HOVER);
    }
    let x = rect.min.x + indent;
    let cb = icons::square(pos2(x + 34.0, rect.center().y), 15.0);
    checkbox_paint(p, cb, Some(d.chosen[i]));
    let (sign, color) = change_style(it.change);
    let badge = egui::Rect::from_center_size(pos2(x + 56.0, rect.center().y), vec2(18.0, 18.0));
    p.rect_filled(badge, 5.0, theme::mix(theme::INPUT, color, 0.22));
    p.text(badge.center(), Align2::CENTER_CENTER, sign, FontId::new(14.0, FontFamily::Monospace), color);
    let mut tx = x + 72.0;
    if standalone {
        let icon = if it.object == Object::View { Icon::View } else { Icon::Table };
        icons::paint(p, icon, icons::square(pos2(tx + 7.0, rect.center().y), 14.0), if it.object == Object::View { theme::TEAL } else { theme::ACCENT });
        tx += 20.0;
    }
    let what = match (it.object, it.change) {
        (Object::Table, Change::Added) => "table à créer".to_string(),
        (Object::Table, Change::Removed) => "table en trop".to_string(),
        (Object::View, Change::Added) => "vue à créer".to_string(),
        (Object::View, Change::Removed) => "vue en trop".to_string(),
        (Object::View, _) => "vue différente".to_string(),
        (o, _) => o.label().to_string(),
    };
    let name_g = p.layout_no_wrap(it.name.clone(), FontId::new(13.5, FontFamily::Monospace), if it.change == Change::Removed { theme::mix(theme::TEXT, theme::ERROR, 0.35) } else { theme::TEXT });
    let name_w = name_g.size().x;
    p.galley(pos2(tx, rect.center().y - name_g.size().y / 2.0), name_g, theme::TEXT);
    p.text(pos2(tx + name_w + 10.0, rect.center().y), Align2::LEFT_CENTER, what, FontId::proportional(12.0), theme::FAINT);
    // What changes, briefly: the type of a modified column.
    if it.change == Change::Modified && it.object == Object::Column {
        let short = |s: &Option<String>| s.as_deref().map(|d| d.split_once(' ').map_or(d, |x| x.1).split_whitespace().next().unwrap_or("").to_string()).unwrap_or_default();
        let (a, b) = (short(&it.target), short(&it.reference));
        let moved = it.reference.as_deref().is_some_and(|r| r.ends_with("(position)"));
        let note = if a != b && !a.is_empty() {
            format!("{a} → {b}")
        } else if moved {
            "position".to_string()
        } else {
            "définition".to_string()
        };
        p.with_clip_rect(rect).text(pos2(rect.max.x - 10.0, rect.center().y), Align2::RIGHT_CENTER, note, FontId::new(12.0, FontFamily::Monospace), theme::ORANGE);
    }
    if resp.clicked() {
        if resp.interact_pointer_pos().is_some_and(|q| cb.expand(5.0).contains(q)) {
            d.chosen[i] = !d.chosen[i];
            d.dirty = true;
        } else {
            d.selected = if selected { None } else { Some(i) };
        }
    }
    if resp.double_clicked() {
        d.chosen[i] = !d.chosen[i];
        d.dirty = true;
    }
    resp.on_hover_text(it.sql_preview(None));
}

/// The script, coloured, read-only but selectable.
pub(super) fn sql_panel(ui: &mut Ui, script: &str, height: f32) {
    let width = ui.available_width() - 26.0;
    egui::Frame::new().fill(theme::INPUT).corner_radius(8).stroke(Stroke::new(1.0, theme::BORDER)).inner_margin(egui::Margin::same(12)).show(ui, |ui| {
        ui.set_min_height(height - 26.0);
        ui.set_max_width(width);
        egui::ScrollArea::both().id_salt("diff-sql").auto_shrink([false, false]).show(ui, |ui| {
            let mut text = script.to_string();
            let mut layouter = |ui: &Ui, buf: &dyn egui::TextBuffer, _w: f32| ui.fonts_mut(|f| f.layout_job(crate::editor::highlight(buf.as_str(), 13.0)));
            ui.add(egui::TextEdit::multiline(&mut text).frame(egui::Frame::NONE).interactive(true).code_editor().desired_width(f32::INFINITY).layouter(&mut layouter));
        });
    });
}
