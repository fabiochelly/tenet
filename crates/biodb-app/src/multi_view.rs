//! Running the editor's query on several databases: a window to tick them (filtered, grouped by
//! connection, remembered), then a run in parallel (10 connections per server by default) whose
//! progress is shown base by base, the rows of all bases gathered in one grid with a `base`
//! column first.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use biodb_core::db::{Cells, ColumnInfo};
use biodb_core::multi::{self, Outcome, Update};
use biodb_core::sql::classify::{Effect, classify};
use biodb_core::sql::split::editor_statements;
use egui::{Align, Align2, Color32, FontFamily, FontId, Layout, RichText, Sense, Stroke, Ui, pos2, vec2};

use super::App;
use super::diff_view::checkbox_paint;
use crate::grid::{self, GridState};
use crate::icons::{self, Icon};
use crate::session::{ResultSet, State};
use crate::theme;
use crate::widgets::{self, dialog_frame, human_duration, icon_button, semibold};

const SYSTEM: &[&str] = &["information_schema", "mysql", "performance_schema", "sys"];

pub struct MultiSetup {
    /// The statement under the cursor (or the selection), and the whole script.
    current: String,
    script: String,
    whole: bool,
    selected: HashSet<(String, String)>,
    filter: String,
    system: bool,
    confirmed: bool,
    workers: u32,
    focus: bool,
}

#[derive(Clone)]
enum Status {
    Waiting,
    Running(Instant),
    Done { rows: usize, affected: Option<u64>, truncated: bool, elapsed: Duration },
    Failed(String, Duration),
    Skipped,
}

struct Target {
    conn: String,
    db: String,
    status: Status,
}

pub struct MultiRun {
    sql: String,
    targets: Vec<Target>,
    rx: Receiver<(usize, Update)>,
    /// One grid per shape of result (same column names).
    sets: Vec<(String, ResultSet)>,
    shown: usize,
    cancel: Arc<AtomicBool>,
    started: Instant,
    finished: Option<Duration>,
    workers: u32,
    several_conns: bool,
    /// The run as started, to run it again.
    plan: Vec<(String, String)>,
    statements: Arc<Vec<String>>,
    grid: GridState,
    selected: Option<usize>,
}

impl MultiRun {
    fn count(&self) -> (usize, usize, usize) {
        let mut done = 0;
        let mut failed = 0;
        let mut running = 0;
        for t in &self.targets {
            match t.status {
                Status::Done { .. } => done += 1,
                Status::Failed(..) => failed += 1,
                Status::Running(_) => running += 1,
                _ => {}
            }
        }
        (done, failed, running)
    }

    /// (bases finished, bases in all, failed), for the tab.
    pub fn progress(&self) -> (usize, usize, usize) {
        let (done, failed, _) = self.count();
        (done + failed, self.targets.len(), failed)
    }

    pub(super) fn sets(&self) -> &[(String, ResultSet)] {
        &self.sets
    }

    pub(super) fn sets_mut(&mut self) -> &mut Vec<(String, ResultSet)> {
        &mut self.sets
    }

    /// The shape shown and the state of its grid (selection), for an export.
    pub(super) fn shown_grid(&self) -> (usize, &GridState) {
        (self.shown, &self.grid)
    }

    fn is_running(&self) -> bool {
        self.finished.is_none()
    }

    /// Text of the run, one line per base, for the clipboard.
    fn report(&self) -> String {
        let mut out = format!("-- {}\n", self.sql.lines().next().unwrap_or(""));
        for t in &self.targets {
            let state = match &t.status {
                Status::Waiting => "en attente".to_string(),
                Status::Running(_) => "en cours".to_string(),
                Status::Done { rows, affected: Some(a), .. } if *rows == 0 => format!("ok, {a} ligne(s) affectée(s)"),
                Status::Done { rows, truncated, .. } => format!("ok, {rows} ligne(s){}", if *truncated { " (tronqué)" } else { "" }),
                Status::Failed(e, d) => format!("ERREUR ({}) {e}", human_duration(*d)),
                Status::Skipped => "non exécutée".to_string(),
            };
            out.push_str(&format!("{}\t{}\t{state}\n", t.conn, t.db));
        }
        out
    }
}

/// Fuzzy positions of the filter in a name, or None when it does not match.
fn matches(filter: &str, name: &str) -> Option<Vec<usize>> {
    if filter.is_empty() {
        return Some(Vec::new());
    }
    biodb_core::fuzzy::fuzzy(filter, name).map(|(_, p)| p)
}

impl MultiSetup {
    pub(super) fn set_filter(&mut self, f: &str) {
        self.filter = f.to_string();
    }
}

impl App {
    /// Opens the window; `extra` is ticked as well (a schema right-clicked in the tree).
    pub(super) fn open_multi(&mut self, extra: Option<(String, String)>) {
        let Some(s) = self.sessions.get(self.active) else { return };
        let current = s.editor.selection.clone().map(|r| s.editor.text[r].to_string()).or_else(|| s.editor.target().map(|(_, t)| t)).unwrap_or_default();
        let script = s.editor.text.clone();
        if current.trim().is_empty() && script.trim().is_empty() {
            self.error("Écrivez d'abord la requête à exécuter dans l'éditeur.");
            return;
        }
        let mut selected: HashSet<(String, String)> = self.config.settings.multi_targets.iter().filter_map(|t| t.split_once('\t')).map(|(a, b)| (a.to_string(), b.to_string())).collect();
        if let Some(e) = extra {
            selected.insert(e);
        }
        self.multi_setup = Some(MultiSetup { whole: current.trim().is_empty(), current, script, selected, filter: String::new(), system: false, confirmed: false, workers: self.config.settings.multi_workers.clamp(1, 32), focus: true });
    }

    pub(super) fn multi_setup_dialog(&mut self, ctx: &egui::Context) {
        let Some(m) = &mut self.multi_setup else { return };
        let mut close = false;
        let mut go = false;
        let screen = ctx.content_rect();
        let w = (screen.width() * 0.6).clamp(620.0, 900.0);
        let list_h = (screen.height() * 0.42).clamp(220.0, 480.0);
        let sql = if m.whole { m.script.clone() } else { m.current.clone() };
        let statements: Vec<String> = editor_statements(&sql).into_iter().map(|r| sql[r].to_string()).collect();
        let writes = statements.iter().any(|s| !matches!(classify(s), Effect::Read));
        // The open connections and their bases, filtered.
        let filter = m.filter.trim().to_lowercase();
        struct Group {
            id: String,
            name: String,
            production: bool,
            read_only: bool,
            color: Color32,
            dbs: Vec<(String, Vec<usize>)>,
            total: usize,
        }
        let groups: Vec<Group> = self
            .sessions
            .iter()
            .filter(|s| s.state == State::Ready)
            .map(|s| {
                let all: Vec<&str> = s.catalog.databases.iter().map(|d| d.name.as_str()).filter(|n| m.system || !SYSTEM.contains(n)).collect();
                // Names holding the text as typed come alone; fuzzy only when there are none
                // (`client1` must not bring cc_client21).
                let exact: Vec<(String, Vec<usize>)> = if filter.is_empty() {
                    Vec::new()
                } else {
                    all.iter().filter_map(|n| n.to_lowercase().find(&filter).map(|at| (n.to_string(), (at..at + filter.len()).collect()))).collect()
                };
                let dbs = if !exact.is_empty() { exact } else { all.iter().filter_map(|n| matches(&filter, n).map(|p| (n.to_string(), p))).collect() };
                Group { id: s.conn.id.clone(), name: s.conn.name.clone(), production: s.conn.production, read_only: s.conn.read_only, color: super::group_color(&s.conn.group), dbs, total: all.len() }
            })
            .collect();
        let chosen: Vec<&(String, String)> = m.selected.iter().filter(|(c, d)| groups.iter().any(|g| &g.id == c && (m.system || !SYSTEM.contains(&d.as_str())))).collect();
        let n_chosen = chosen.len();
        let prod_writes = writes && chosen.iter().any(|(c, _)| groups.iter().any(|g| &g.id == c && g.production));
        let ro_writes = writes && chosen.iter().any(|(c, _)| groups.iter().any(|g| &g.id == c && g.read_only));
        egui::Modal::new(egui::Id::unique("multi-setup")).frame(dialog_frame()).show(ctx, |ui| {
            ui.set_width(w);
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::hover());
                icons::paint(ui.painter(), Icon::Layers, r, theme::CYAN);
                ui.label(RichText::new("Exécuter sur plusieurs bases").font(semibold(18.0)));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if icon_button(ui, Icon::Cross, "Fermer (Échap)", true, None).clicked() {
                        close = true;
                    }
                });
            });
            ui.label(RichText::new("La même requête sur chaque base cochée, en parallèle ; les lignes de toutes les bases sont réunies dans un seul tableau.").color(theme::TEXT_DIM));
            ui.add_space(10.0);
            // What will run.
            ui.horizontal(|ui| {
                ui.radio_value(&mut m.whole, false, "Requête sous le curseur").on_hover_text("Ou la sélection");
                let n = editor_statements(&m.script).len();
                ui.radio_value(&mut m.whole, true, format!("Tout le script ({n} requête{})", if n > 1 { "s" } else { "" }));
            });
            ui.add_space(4.0);
            egui::Frame::new().fill(theme::INPUT).corner_radius(8).stroke(Stroke::new(1.0, theme::BORDER)).inner_margin(egui::Margin::same(10)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::ScrollArea::vertical().id_salt("multi-sql").max_height(110.0).show(ui, |ui| {
                    let shown: String = sql.lines().take(40).collect::<Vec<_>>().join("\n");
                    let job = crate::editor::highlight(if shown.trim().is_empty() { "-- (rien)" } else { &shown }, 12.5);
                    ui.label(job);
                });
            });
            ui.add_space(12.0);
            // The bases.
            ui.horizontal(|ui| {
                let edit = ui.add(egui::TextEdit::singleline(&mut m.filter).hint_text("Filtrer les bases (fuzzy)…").desired_width(260.0));
                if m.focus {
                    edit.request_focus();
                    m.focus = false;
                }
                let visible: Vec<(String, String)> = groups.iter().flat_map(|g| g.dbs.iter().map(|(d, _)| (g.id.clone(), d.clone()))).collect();
                if ui.button(format!("Cocher les visibles ({})", visible.len())).clicked() || (edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))) {
                    m.selected.extend(visible.iter().cloned());
                    m.confirmed = false;
                }
                if ui.button("Décocher les visibles").clicked() {
                    for v in &visible {
                        m.selected.remove(v);
                    }
                }
                if ui.button("Aucune").clicked() {
                    m.selected.clear();
                }
                crate::widgets::checkbox(ui, &mut m.system, "bases système");
            });
            ui.add_space(6.0);
            egui::Frame::new().fill(theme::INPUT).corner_radius(8).stroke(Stroke::new(1.0, theme::BORDER)).inner_margin(egui::Margin::same(4)).show(ui, |ui| {
                egui::ScrollArea::vertical().id_salt("multi-list").max_height(list_h).min_scrolled_height(list_h).auto_shrink([false, false]).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    if groups.is_empty() {
                        ui.label(RichText::new("Aucune connexion ouverte.").color(theme::FAINT));
                    }
                    for g in &groups {
                        let on = g.dbs.iter().filter(|(d, _)| m.selected.contains(&(g.id.clone(), d.clone()))).count();
                        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::click());
                        if resp.hovered() {
                            ui.painter().rect_filled(rect, 6.0, theme::HOVER);
                        }
                        let p = ui.painter();
                        let cb = icons::square(pos2(rect.min.x + 16.0, rect.center().y), 15.0);
                        checkbox_paint(p, cb, if on == 0 { Some(false) } else if on == g.dbs.len() { Some(true) } else { None });
                        icons::paint(p, Icon::Database, icons::square(pos2(rect.min.x + 40.0, rect.center().y), 15.0), if g.production { theme::ERROR } else { g.color });
                        p.text(pos2(rect.min.x + 54.0, rect.center().y), Align2::LEFT_CENTER, &g.name, semibold(13.5), theme::TEXT);
                        let tag = if g.production { "PRODUCTION · " } else if g.read_only { "lecture seule · " } else { "" };
                        p.text(pos2(rect.max.x - 10.0, rect.center().y), Align2::RIGHT_CENTER, format!("{tag}{on} / {} visibles · {} bases", g.dbs.len(), g.total), FontId::proportional(12.0), if g.production { theme::ERROR } else { theme::FAINT });
                        if resp.clicked() {
                            let all = on < g.dbs.len();
                            for (d, _) in &g.dbs {
                                let k = (g.id.clone(), d.clone());
                                if all {
                                    m.selected.insert(k);
                                } else {
                                    m.selected.remove(&k);
                                }
                            }
                            m.confirmed = false;
                        }
                        // The bases, in columns.
                        let col_w = 220.0;
                        let cols = ((ui.available_width() - 24.0) / col_w).floor().max(1.0) as usize;
                        for chunk in g.dbs.chunks(cols) {
                            ui.horizontal(|ui| {
                                ui.add_space(24.0);
                                for (d, marks) in chunk {
                                    let key = (g.id.clone(), d.clone());
                                    let checked = m.selected.contains(&key);
                                    let (r, resp) = ui.allocate_exact_size(vec2(col_w, 26.0), Sense::click());
                                    if resp.hovered() {
                                        ui.painter().rect_filled(r, 6.0, theme::HOVER);
                                    }
                                    let p = ui.painter();
                                    let cb = icons::square(pos2(r.min.x + 14.0, r.center().y), 14.0);
                                    checkbox_paint(p, cb, Some(checked));
                                    let mut job = egui::text::LayoutJob::default();
                                    for (bi, ch) in d.char_indices() {
                                        let hit = marks.contains(&bi);
                                        job.append(ch.encode_utf8(&mut [0; 4]), 0.0, egui::text::TextFormat::simple(FontId::new(13.0, FontFamily::Monospace), if hit { theme::ACCENT } else if checked { theme::TEXT } else { theme::TEXT_DIM }));
                                    }
                                    let gal = p.layout_job(job);
                                    p.with_clip_rect(r.shrink(2.0)).galley(pos2(r.min.x + 28.0, r.center().y - gal.size().y / 2.0), gal, theme::TEXT);
                                    if resp.clicked() {
                                        if checked {
                                            m.selected.remove(&key);
                                        } else {
                                            m.selected.insert(key);
                                        }
                                        m.confirmed = false;
                                    }
                                }
                            });
                        }
                        ui.add_space(4.0);
                    }
                });
            });
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Connexions en parallèle").color(theme::TEXT_DIM));
                ui.add(egui::DragValue::new(&mut m.workers).range(1..=32)).on_hover_text("Par serveur : chacune prend la base suivante dès qu'elle a fini");
                ui.add_space(12.0);
                if writes {
                    let (c, t) = if prod_writes { (theme::ERROR, format!("Écrit dans {n_chosen} base(s), dont en PRODUCTION")) } else { (theme::YELLOW, format!("Écrit dans {n_chosen} base(s)")) };
                    let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                    icons::paint(ui.painter(), Icon::Warning, r, c);
                    ui.label(RichText::new(t).color(c));
                }
            });
            if ro_writes {
                ui.label(RichText::new("Des bases cochées sont sur une connexion en lecture seule : elles seront ignorées.").color(theme::YELLOW));
            }
            if writes {
                crate::widgets::checkbox(ui, &mut m.confirmed, format!("Je confirme l'écriture sur {n_chosen} base(s)"));
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let ready = n_chosen > 0 && !statements.is_empty() && (!writes || m.confirmed);
                    if widgets::accent_button(ui, Icon::Play, &format!("Exécuter sur {n_chosen} base{}", if n_chosen > 1 { "s" } else { "" }), ready).clicked() {
                        go = true;
                    }
                    if widgets::plain_button(ui, Icon::Cross, "Annuler", true).clicked() {
                        close = true;
                    }
                });
            });
        });
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            close = true;
        }
        if go {
            let m = self.multi_setup.take().unwrap();
            self.config.settings.multi_workers = m.workers;
            self.config.settings.multi_targets = m.selected.iter().map(|(c, d)| format!("{c}\t{d}")).collect();
            self.config.settings.multi_targets.sort();
            self.save_config();
            let sql = if m.whole { m.script } else { m.current };
            let statements: Vec<String> = editor_statements(&sql).into_iter().map(|r| sql[r].to_string()).collect();
            let writes = statements.iter().any(|s| !matches!(classify(s), Effect::Read));
            // In the order of the connections, then of the bases.
            let mut plan: Vec<(String, String)> = Vec::new();
            for s in self.sessions.iter().filter(|s| s.state == State::Ready && !(writes && s.conn.read_only)) {
                for d in &s.catalog.databases {
                    if m.selected.contains(&(s.conn.id.clone(), d.name.clone())) && (m.system || !SYSTEM.contains(&d.name.as_str())) {
                        plan.push((s.conn.id.clone(), d.name.clone()));
                    }
                }
            }
            self.start_multi(ctx, sql, statements, plan, m.workers);
        } else if close {
            self.multi_setup = None;
        }
    }

    /// BIODB_MULTI=filter: the editor's text run at once on every base matching (tests, captures).
    pub(super) fn auto_multi(&mut self, ctx: &egui::Context, filter: &str) {
        let Some(s) = self.sessions.get(self.active) else { return };
        let sql = s.editor.text.clone();
        let plan: Vec<(String, String)> = s.catalog.databases.iter().filter(|d| matches(filter, &d.name).is_some()).map(|d| (s.conn.id.clone(), d.name.clone())).collect();
        let statements: Vec<String> = editor_statements(&sql).into_iter().map(|r| sql[r].to_string()).collect();
        let workers = self.config.settings.multi_workers;
        self.start_multi(ctx, sql, statements, plan, workers);
    }

    fn start_multi(&mut self, ctx: &egui::Context, sql: String, statements: Vec<String>, plan: Vec<(String, String)>, workers: u32) {
        if plan.is_empty() {
            self.error("Aucune base à exécuter.");
            return;
        }
        // A SELECT without LIMIT gets the page size, on each base.
        let page = self.config.settings.page_size as u64;
        let statements: Vec<String> = statements
            .into_iter()
            .map(|st| match biodb_core::sql::paging::parse(&st) {
                Some(p) if p.limit.is_none() => p.render(None, 0, page),
                _ => st,
            })
            .collect();
        let statements = Arc::new(statements);
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let names = |id: &str| self.sessions.iter().find(|s| s.conn.id == id).map(|s| s.conn.name.clone()).unwrap_or_default();
        let targets: Vec<Target> = plan.iter().map(|(c, d)| Target { conn: names(c), db: d.clone(), status: Status::Waiting }).collect();
        let several_conns = plan.iter().map(|(c, _)| c).collect::<HashSet<_>>().len() > 1;
        // One pool of workers per server.
        let mut by_conn: Vec<(String, Vec<(usize, String)>)> = Vec::new();
        for (i, (c, d)) in plan.iter().enumerate() {
            match by_conn.iter_mut().find(|(id, _)| id == c) {
                Some((_, v)) => v.push((i, d.clone())),
                None => by_conn.push((c.clone(), vec![(i, d.clone())])),
            }
        }
        let repaint = ctx.clone();
        let on: Arc<dyn Fn(usize, Update) + Send + Sync> = Arc::new(move |i, u| {
            let _ = tx.send((i, u));
            repaint.request_repaint();
        });
        for (id, dbs) in by_conn {
            let Some(server) = self.sessions.iter().find(|s| s.conn.id == id).and_then(|s| s.server.clone()) else { continue };
            let limit = 100_000;
            self.rt.spawn(multi::run_many(server, dbs, statements.clone(), limit, workers as usize, cancel.clone(), on.clone()));
        }
        self.multi = Some(MultiRun { sql, targets, rx, sets: Vec::new(), shown: 0, cancel, started: Instant::now(), finished: None, workers, several_conns, plan, statements, grid: GridState::default(), selected: None });
        self.show_multi = true;
        self.show_log = false;
        self.side = super::Side::None;
    }

    /// News from the workers: statuses, rows gathered.
    pub(super) fn poll_multi(&mut self) {
        let Some(run) = &mut self.multi else { return };
        while let Ok((i, u)) = run.rx.try_recv() {
            let Some(t) = run.targets.get_mut(i) else { continue };
            match u {
                Update::Running => t.status = Status::Running(Instant::now()),
                Update::Skipped => t.status = Status::Skipped,
                Update::Done { result: Err(e), elapsed } => t.status = Status::Failed(e, elapsed),
                Update::Done { result: Ok(outcomes), elapsed } => {
                    let label = if run.several_conns { format!("{} · {}", t.conn, t.db) } else { t.db.clone() };
                    let mut rows = 0;
                    let mut affected = None;
                    let mut truncated = false;
                    for o in outcomes {
                        match o {
                            Outcome::Affected { affected: a, .. } => *affected.get_or_insert(0) += a,
                            Outcome::Rows { columns, cells, truncated: tr } => {
                                rows += cells.rows();
                                truncated |= tr;
                                let shape = columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>().join("\u{1}");
                                let k = match run.sets.iter().position(|(s, _)| *s == shape) {
                                    Some(k) => k,
                                    None => {
                                        let mut cols = vec![ColumnInfo { name: "base".into(), table: String::new(), type_name: "base", numeric: false, binary: false, primary: false, ..Default::default() }];
                                        cols.extend(columns);
                                        let width = cols.len();
                                        let mut set = ResultSet::new(cols, Cells::new(width), None);
                                        set.done = true;
                                        set.editable = crate::edit::Editable::No("résultat réuni de plusieurs bases".into());
                                        run.sets.push((shape, set));
                                        run.sets.len() - 1
                                    }
                                };
                                let set = &mut run.sets[k].1;
                                let n = set.columns.len() - 1;
                                for r in 0..cells.rows() {
                                    set.cells.push_text(&label);
                                    for c in 0..n {
                                        match cells.get(r, c) {
                                            Some(v) => set.cells.push_text(v),
                                            None => set.cells.push_null(),
                                        }
                                    }
                                }
                                // Widths measured again on the first rows of each base.
                                if set.cells.rows() <= 200 {
                                    set.widths.clear();
                                }
                            }
                        }
                    }
                    t.status = Status::Done { rows, affected, truncated, elapsed };
                }
            }
        }
        if run.finished.is_none() && run.targets.iter().all(|t| matches!(t.status, Status::Done { .. } | Status::Failed(..) | Status::Skipped)) {
            run.finished = Some(run.started.elapsed());
        }
    }

    fn rerun_multi(&mut self, ctx: &egui::Context) {
        let Some(run) = self.multi.take() else { return };
        let statements = (*run.statements).clone();
        self.start_multi(ctx, run.sql, statements, run.plan, run.workers);
    }

    /// The results of the run, in place of the session's.
    pub(super) fn multi_view(&mut self, ui: &mut Ui, font_size: f32) {
        let ctx = ui.ctx().clone();
        let mut rerun = false;
        let mut grid_action = None;
        let Some(run) = &mut self.multi else { return };
        let total = run.targets.len();
        let (done, failed, running) = run.count();
        let finished = done + failed;
        let elapsed = run.finished.unwrap_or_else(|| run.started.elapsed());
        // The banner: progress, counts, actions.
        egui::Frame::new().fill(theme::PANEL).inner_margin(egui::Margin::symmetric(14, 10)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                if run.is_running() {
                    ui.add(egui::Spinner::new().color(theme::YELLOW).size(16.0));
                } else {
                    let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                    icons::paint(ui.painter(), if failed > 0 { Icon::Warning } else { Icon::Check }, r, if failed > 0 { theme::ERROR } else { theme::GREEN });
                }
                ui.label(RichText::new(format!("{finished} / {total} bases")).font(semibold(15.0)).color(theme::TEXT));
                ui.label(RichText::new(format!("· {done} ok")).color(theme::GREEN));
                if failed > 0 {
                    ui.label(RichText::new(format!("· {failed} en erreur")).color(theme::ERROR));
                }
                if running > 0 {
                    ui.label(RichText::new(format!("· {running} en cours")).color(theme::YELLOW));
                }
                ui.label(RichText::new(format!("· {} · {} connexions en parallèle", human_duration(elapsed), run.workers)).color(theme::TEXT_DIM));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if run.is_running() {
                        if widgets::plain_button(ui, Icon::Stop, "Arrêter", true).clicked() {
                            run.cancel.store(true, Ordering::Relaxed);
                        }
                    } else if widgets::plain_button(ui, Icon::Reload, "Relancer", true).clicked() {
                        rerun = true;
                    }
                    if widgets::plain_button(ui, Icon::Copy, "Copier le rapport", true).clicked() {
                        ctx.copy_text(run.report());
                    }
                });
            });
            ui.add_space(6.0);
            // One segment per base, coloured by its state.
            let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 6.0), Sense::hover());
            let p = ui.painter();
            p.rect_filled(bar, 3.0, theme::INPUT);
            let seg = bar.width() / total.max(1) as f32;
            let time = ui.input(|i| i.time);
            for (k, t) in run.targets.iter().enumerate() {
                let color = match t.status {
                    Status::Done { .. } => theme::GREEN,
                    Status::Failed(..) => theme::ERROR,
                    Status::Running(_) => theme::mix(theme::YELLOW, theme::ORANGE, (0.5 + 0.5 * (time * 6.0 + k as f64).sin()) as f32),
                    Status::Skipped => theme::FAINT,
                    Status::Waiting => continue,
                };
                let r = egui::Rect::from_min_max(pos2(bar.min.x + seg * k as f32, bar.min.y), pos2(bar.min.x + seg * (k + 1) as f32 - if seg > 4.0 { 1.0 } else { 0.0 }, bar.max.y));
                p.rect_filled(r, 1.5, color);
            }
        });
        if run.is_running() {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
        // The bases on the left, the rows on the right.
        let h = ui.available_height();
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.allocate_ui_with_layout(vec2(330.0, h), Layout::top_down(Align::Min), |ui| {
                ui.set_min_size(vec2(330.0, h));
                ui.painter().rect_filled(ui.max_rect(), 0.0, theme::mix(theme::BG, theme::PANEL, 0.5));
                egui::ScrollArea::vertical().id_salt("multi-status").auto_shrink([false, false]).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    let mut row_icons = icons::Batch::default();
                    for (k, t) in run.targets.iter().enumerate() {
                        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::click());
                        // Out of view: only its place.
                        if !ui.is_rect_visible(rect) {
                            continue;
                        }
                        let p = ui.painter();
                        if run.selected == Some(k) {
                            p.rect_filled(rect, 0.0, theme::SELECTION);
                        } else if resp.hovered() {
                            p.rect_filled(rect, 0.0, theme::HOVER);
                        }
                        let c = pos2(rect.min.x + 16.0, rect.center().y);
                        let (detail, color) = match &t.status {
                            Status::Waiting => {
                                p.circle_stroke(c, 4.0, Stroke::new(1.2, theme::FAINT));
                                ("en attente".to_string(), theme::FAINT)
                            }
                            Status::Running(since) => {
                                let a = (ui.input(|i| i.time) * 6.0).sin() as f32 * 0.5 + 0.5;
                                p.circle_filled(c, 4.5, theme::mix(theme::YELLOW, theme::ORANGE, a));
                                (human_duration(since.elapsed()), theme::YELLOW)
                            }
                            Status::Done { rows, affected, truncated, elapsed } => {
                                row_icons.add(p, Icon::Check, icons::square(c, 14.0), theme::GREEN);
                                let what = match affected {
                                    Some(a) if *rows == 0 => format!("{a} affectée{}", if *a > 1 { "s" } else { "" }),
                                    _ => format!("{}{} ligne{}", biodb_core::sql::complete::group_digits(*rows as u64), if *truncated { "+" } else { "" }, if *rows > 1 { "s" } else { "" }),
                                };
                                (format!("{what} · {}", human_duration(*elapsed)), theme::TEXT_DIM)
                            }
                            Status::Failed(e, _) => {
                                row_icons.add(p, Icon::Cross, icons::square(c, 13.0), theme::ERROR);
                                (e.chars().take(60).collect(), theme::ERROR)
                            }
                            Status::Skipped => {
                                p.line_segment([c - vec2(4.0, 0.0), c + vec2(4.0, 0.0)], Stroke::new(1.5, theme::FAINT));
                                ("non exécutée".to_string(), theme::FAINT)
                            }
                        };
                        let name = if run.several_conns { format!("{} · {}", t.conn, t.db) } else { t.db.clone() };
                        let clip = rect.shrink2(vec2(4.0, 0.0));
                        widgets::text_clipped(p, clip, pos2(rect.min.x + 30.0, rect.center().y), Align2::LEFT_CENTER, name, FontId::new(13.0, FontFamily::Monospace), theme::TEXT);
                        let failed = matches!(t.status, Status::Failed(..));
                        if !failed {
                            widgets::text_clipped(p, clip, pos2(rect.max.x - 10.0, rect.center().y), Align2::RIGHT_CENTER, detail, FontId::proportional(12.0), color);
                        }
                        let resp = if let Status::Failed(e, _) = &t.status { resp.on_hover_text(RichText::new(e).color(theme::ERROR)) } else { resp };
                        if failed {
                            widgets::text_clipped(p, clip, pos2(rect.max.x - 10.0, rect.center().y), Align2::RIGHT_CENTER, "erreur", FontId::proportional(12.0), theme::ERROR);
                        }
                        if resp.clicked() {
                            run.selected = if run.selected == Some(k) { None } else { Some(k) };
                        }
                    }
                    row_icons.paint(ui.painter());
                });
            });
            // A thin border between the two.
            let (sep, _) = ui.allocate_exact_size(vec2(1.0, h), Sense::hover());
            ui.painter().rect_filled(sep, 0.0, theme::BORDER);
            ui.allocate_ui_with_layout(vec2(ui.available_width(), h), Layout::top_down(Align::Min), |ui| {
                ui.set_min_size(vec2(ui.available_width(), h));
                // The selected base in error: its message in full.
                if let Some(Status::Failed(e, _)) = run.selected.and_then(|k| run.targets.get(k)).map(|t| &t.status) {
                    egui::Frame::new().fill(theme::mix(theme::BG, theme::ERROR, 0.08)).inner_margin(egui::Margin::same(12)).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new(e).color(theme::ERROR).font(FontId::new(13.0, FontFamily::Monospace)));
                    });
                }
                if run.sets.len() > 1 {
                    ui.horizontal(|ui| {
                        ui.add_space(8.0);
                        for k in 0..run.sets.len() {
                            if super::pill(ui, &format!("Forme {}", k + 1), Some(&run.sets[k].1.cells.rows().to_string()), theme::CYAN, run.shown == k).on_hover_text("Les bases dont le résultat a ces colonnes").clicked() {
                                run.shown = k;
                                run.grid = GridState::default();
                            }
                        }
                    });
                }
                match run.sets.get_mut(run.shown) {
                    Some((_, set)) => {
                        grid_action = grid::show(ui, set, &mut run.grid, font_size, 7_000 + run.shown as u64, None, &mut self.config.settings.copy_format);
                    }
                    None => {
                        ui.add_space(30.0);
                        ui.vertical_centered(|ui| {
                            let text = if run.is_running() { "Les lignes s'afficheront ici au fil des bases." } else if failed == total { "Aucune base n'a abouti." } else { "Pas de lignes : le détail de chaque base est à gauche." };
                            ui.label(RichText::new(text).color(theme::TEXT_DIM));
                        });
                    }
                }
            });
        });
        if rerun {
            self.rerun_multi(&ctx);
        }
        match grid_action {
            Some(grid::GridAction::Export) => self.open_export(true),
            Some(grid::GridAction::Info(t)) => self.info(t),
            _ => {}
        }
    }
}
