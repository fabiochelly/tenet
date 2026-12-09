//! Exporting a result: the window (format, its options, the rows and columns taken), the file
//! chosen with the same dialog as the dumps, then the writing on a thread; or the query run
//! again without LIMIT on a connection of its own and written as it streams, with progress and
//! a stop button.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::Instant;

use biodb_core::export::{self, Format, Options};
use egui::{Align, Key, Layout, RichText, Sense, vec2};
use mysql_async::prelude::Queryable;

use super::App;
use crate::grid::{self, GridState};
use crate::icons::{self, Icon};
use crate::session::{PagedQuery, ResultSet};
use crate::theme;
use crate::widgets::{accent_button, dialog_frame, field_label, human_bytes, human_duration, icon_button, plain_button, semibold};

/// Where the result exported is.
#[derive(Clone, PartialEq)]
pub enum Source {
    /// A session's result: (connection id, index of the result).
    Session(String, usize),
    /// The run on several bases: index of the shape.
    Multi(usize),
}

#[derive(Clone, Copy, PartialEq)]
enum Rows {
    All,
    Shown,
    Selected,
}

pub struct ExportDialog {
    source: Source,
    format: Format,
    opts: Options,
    rows: Rows,
    visible_only: bool,
    /// Snapshot when opened: rows chosen, rows shown (if the view filters or sorts), columns shown.
    selected: Vec<usize>,
    shown: Option<Vec<usize>>,
    visible: Option<Vec<usize>>,
    total: usize,
    /// Cells cut at CELL_MAX, or a page of a longer result.
    cut: usize,
    partial: bool,
    /// Run again without LIMIT.
    full: bool,
    query: Option<PagedQuery>,
    db: Option<String>,
    error: Option<String>,
}

pub struct ExportJob {
    title: String,
    rows: Arc<AtomicU64>,
    bytes: Arc<AtomicU64>,
    cancel: Arc<AtomicBool>,
    rx: Receiver<Result<String, String>>,
    started: Instant,
    done: Option<Result<String, String>>,
    streaming: bool,
}

const FORMATS: [Format; 5] = [Format::Csv, Format::Json, Format::SqlInsert, Format::Markdown, Format::Xlsx];

fn count_cut(set: &ResultSet) -> usize {
    let mut n = 0;
    for r in 0..set.cells.rows() {
        for c in 0..set.cells.width {
            if set.cells.is_cut(r, c) {
                n += 1;
            }
        }
    }
    n
}

impl ExportDialog {
    pub fn new(source: Source, set: &ResultSet, state: &GridState, db: Option<String>) -> Self {
        let selected = state.chosen_rows();
        let shown = set.view.active().then(|| set.view.rows(&set.cells));
        let visible = (!set.view.hidden.is_empty()).then(|| set.view.visible_columns(set.columns.len()));
        let partial = set.query.as_ref().is_some_and(|q| q.offset > 0 || (q.count > 0 && set.cells.rows() as u64 >= q.count));
        let opts = Options { table: grid::insert_table(set), ..Options::default() };
        let cut = count_cut(set);
        Self {
            source,
            format: Format::Csv,
            opts,
            rows: if !selected.is_empty() && selected.len() > 1 { Rows::Selected } else if shown.is_some() { Rows::Shown } else { Rows::All },
            visible_only: visible.is_some(),
            selected,
            shown,
            visible,
            total: set.cells.rows(),
            cut,
            partial,
            full: false,
            query: set.query.clone(),
            db,
            error: None,
        }
    }

    fn file_name(&self) -> String {
        let base = if self.opts.table.is_empty() || self.opts.table == "export" { "resultat".to_string() } else { self.opts.table.clone() };
        format!("{base}-{}.{}", super::today(), self.format.extension())
    }
}

/// The SQL of the whole query: the page's LIMIT dropped (one written by hand is kept), the sort
/// on the server kept.
fn full_sql(q: &PagedQuery) -> String {
    let order = q.sort.map(|(c, desc)| format!("{} {}", c + 1, if desc { "DESC" } else { "ASC" }));
    let (offset, count) = q.paged.limit.unwrap_or((0, 0));
    q.paged.render(order.as_deref(), offset, count)
}

impl App {
    fn export_set(&mut self, source: &Source) -> Option<&mut ResultSet> {
        match source {
            Source::Session(id, i) => self.sessions.iter_mut().find(|s| &s.conn.id == id)?.results.get_mut(*i),
            Source::Multi(i) => self.multi.as_mut()?.sets_mut().get_mut(*i).map(|(_, s)| s),
        }
    }

    /// The window for the result shown, from the grid's button or menu.
    pub(super) fn open_export(&mut self, multi: bool) {
        if multi {
            let Some(run) = self.multi.as_mut() else { return };
            let i = run.shown_grid().0;
            let Some((_, set)) = run.sets_mut().get_mut(i) else { return };
            set.view.refresh(&set.columns, &set.cells);
            let Some((_, set)) = run.sets().get(i) else { return };
            self.export = Some(ExportDialog::new(Source::Multi(i), set, run.shown_grid().1, None));
        } else {
            let Some(s) = self.sessions.get_mut(self.active) else { return };
            let Some(set) = s.results.get_mut(s.shown) else { return };
            set.view.refresh(&set.columns, &set.cells);
            self.export = Some(ExportDialog::new(Source::Session(s.conn.id.clone(), s.shown), set, &self.grid, s.catalog.current.clone()));
        }
        // BIODB_EXPORT_FILE: written there at once, without the file dialog (tests).
        if let Ok(path) = std::env::var("BIODB_EXPORT_FILE")
            && let Some(mut d) = self.export.take()
        {
            d.format = if path.ends_with(".json") { Format::Json } else if path.ends_with(".sql") { Format::SqlInsert } else if path.ends_with(".md") { Format::Markdown } else if path.ends_with(".xlsx") { Format::Xlsx } else { Format::Csv };
            d.full = std::env::var_os("BIODB_EXPORT_FULL").is_some();
            let ctx = self.repaint_ctx.clone();
            self.start_export(&ctx, d, PathBuf::from(path));
        }
    }

    pub(super) fn export_dialog(&mut self, ctx: &egui::Context) {
        let Some(d) = &mut self.export else { return };
        let mut close = false;
        let mut save = false;
        let mut copy = false;
        egui::Modal::new(egui::Id::unique("export")).frame(dialog_frame()).show(ctx, |ui| {
            ui.set_width(600.0);
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::hover());
                icons::paint(ui.painter(), Icon::Download, r, theme::ACCENT);
                ui.label(RichText::new("Exporter les résultats").font(semibold(18.0)));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if icon_button(ui, Icon::Cross, "Fermer (Échap)", true, None).clicked() {
                        close = true;
                    }
                });
            });
            ui.add_space(10.0);
            egui::Grid::new("export-grid").num_columns(2).spacing(vec2(14.0, 10.0)).show(ui, |ui| {
                field_label(ui, "Format");
                ui.horizontal(|ui| {
                    for f in FORMATS {
                        let label = match f {
                            Format::SqlInsert => "INSERT SQL",
                            Format::Xlsx => "Excel",
                            other => other.label(),
                        };
                        if ui.selectable_label(d.format == f, label).clicked() {
                            d.format = f;
                        }
                    }
                });
                ui.end_row();
                match d.format {
                    Format::Csv => {
                        field_label(ui, "Séparateur");
                        ui.horizontal(|ui| {
                            ui.radio_value(&mut d.opts.separator, ';', "point-virgule ;");
                            ui.radio_value(&mut d.opts.separator, ',', "virgule ,");
                            ui.radio_value(&mut d.opts.separator, '\t', "tabulation");
                        });
                        ui.end_row();
                        field_label(ui, "Options");
                        ui.horizontal(|ui| {
                            crate::widgets::checkbox(ui, &mut d.opts.header, "Ligne d'en-tête");
                            crate::widgets::checkbox(ui, &mut d.opts.bom, "BOM UTF-8 (pour Excel)");
                        });
                        ui.end_row();
                        field_label(ui, "NULL écrit");
                        ui.add(egui::TextEdit::singleline(&mut d.opts.null_text).hint_text("(vide)").desired_width(120.0));
                        ui.end_row();
                    }
                    Format::SqlInsert => {
                        field_label(ui, "Table");
                        ui.add(egui::TextEdit::singleline(&mut d.opts.table).hint_text("base.table ou table").desired_width(300.0));
                        ui.end_row();
                        field_label(ui, "Lignes par INSERT");
                        let mut b = d.opts.batch as u32;
                        if ui.add(egui::DragValue::new(&mut b).range(1..=10_000)).changed() {
                            d.opts.batch = b as usize;
                        }
                        ui.end_row();
                    }
                    Format::Xlsx => {
                        field_label(ui, "Feuille");
                        ui.add(egui::TextEdit::singleline(&mut d.opts.sheet).desired_width(200.0));
                        ui.end_row();
                    }
                    _ => {}
                }
                field_label(ui, "Lignes");
                ui.vertical(|ui| {
                    ui.add_enabled_ui(!d.full, |ui| {
                        ui.radio_value(&mut d.rows, Rows::All, format!("Toutes ({})", d.total));
                        if let Some(s) = &d.shown {
                            ui.radio_value(&mut d.rows, Rows::Shown, format!("Affichées : filtre et tri de la grille ({})", s.len()));
                        }
                        ui.add_enabled_ui(!d.selected.is_empty(), |ui| {
                            ui.radio_value(&mut d.rows, Rows::Selected, format!("Sélectionnées ({})", d.selected.len()));
                        });
                    });
                });
                ui.end_row();
                if let Some(v) = &d.visible {
                    field_label(ui, "Colonnes");
                    ui.vertical(|ui| {
                        ui.radio_value(&mut d.visible_only, false, "Toutes");
                        ui.radio_value(&mut d.visible_only, true, format!("Visibles ({})", v.len()));
                    });
                    ui.end_row();
                }
            });
            // A page, or cut cells: the whole query again.
            if d.query.is_some() && (d.cut > 0 || d.partial) {
                ui.add_space(10.0);
                egui::Frame::new().fill(theme::YELLOW.gamma_multiply(0.08)).stroke(egui::Stroke::new(1.0, theme::YELLOW.gamma_multiply(0.35))).corner_radius(10).inner_margin(egui::Margin::symmetric(12, 9)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let mut why = Vec::new();
                    if d.cut > 0 {
                        why.push(format!("{} cellule{} tronquée{} à 64 Ko", d.cut, if d.cut > 1 { "s" } else { "" }, if d.cut > 1 { "s" } else { "" }));
                    }
                    if d.partial {
                        why.push("la grille ne montre qu'une page (LIMIT)".to_string());
                    }
                    ui.horizontal(|ui| {
                        let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                        icons::paint(ui.painter(), Icon::Warning, r, theme::YELLOW);
                        ui.label(RichText::new(why.join(" ; ")).color(theme::YELLOW));
                    });
                    crate::widgets::checkbox(ui, &mut d.full, "Réexécuter la requête pour un export complet");
                    ui.label(RichText::new("Sans LIMIT de page, sur une connexion à part, écrite au fil de l'eau. Le filtre et le tri locaux ne s'appliquent pas.").size(12.0).color(theme::TEXT_DIM));
                });
            }
            if let Some(e) = &d.error {
                ui.add_space(6.0);
                ui.label(RichText::new(e).color(theme::ERROR));
            }
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                if !d.format.is_binary() && !d.full && plain_button(ui, Icon::Copy, "Copier", true).on_hover_text("Dans le presse-papiers, sans fichier").clicked() {
                    copy = true;
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if accent_button(ui, Icon::Save, "Enregistrer…", true).clicked() {
                        save = true;
                    }
                    if plain_button(ui, Icon::Cross, "Annuler", true).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                        close = true;
                    }
                });
            });
        });
        if close {
            self.export = None;
            return;
        }
        if copy {
            let d = self.export.take().unwrap();
            let source = d.source.clone();
            let Some(set) = self.export_set(&source) else { return };
            let (rows, cols) = scope(&d, set);
            let mut view = export::View::new(&set.columns, &set.cells);
            if let Some(r) = &rows {
                view = view.with_rows(r);
            }
            if let Some(c) = &cols {
                view = view.with_cols(c);
            }
            match export::to_string(&view, d.format, &d.opts) {
                Ok(t) => {
                    let n = view.row_count();
                    ctx.copy_text(t);
                    self.info(format!("{n} ligne(s) copiée(s) en {}", d.format.label()));
                }
                Err(e) => self.error(format!("Copie impossible : {e}")),
            }
            return;
        }
        if save {
            let d = self.export.as_ref().unwrap();
            let home = std::env::var("HOME").unwrap_or_default();
            let picked = rfd::FileDialog::new().set_directory(&home).set_file_name(d.file_name()).add_filter(d.format.label(), &[d.format.extension()]).save_file();
            let Some(path) = picked else { return };
            let d = self.export.take().unwrap();
            self.start_export(ctx, d, path);
        }
    }

    fn start_export(&mut self, ctx: &egui::Context, d: ExportDialog, path: PathBuf) {
        let (tx, rx) = channel();
        let rows = Arc::new(AtomicU64::new(0));
        let bytes = Arc::new(AtomicU64::new(0));
        let cancel = Arc::new(AtomicBool::new(false));
        let repaint = ctx.clone();
        let format = d.format;
        let title = format!("Export {} → {}", format.label(), path.display());
        let streaming = d.full && d.query.is_some();
        if streaming {
            let Source::Session(id, _) = &d.source else { return };
            let Some(server) = self.sessions.iter().find(|s| &s.conn.id == id).and_then(|s| s.server.clone()) else { return };
            let sql = full_sql(d.query.as_ref().unwrap());
            let cols = if d.visible_only { d.visible.clone() } else { None };
            let (opts, db) = (d.opts.clone(), d.db.clone());
            let (r2, b2, c2) = (rows.clone(), bytes.clone(), cancel.clone());
            let started = Instant::now();
            self.rt.spawn(async move {
                let r = stream_export(server, db, sql, format, opts, cols, path.clone(), r2, b2, c2).await;
                if r.is_err() {
                    let _ = std::fs::remove_file(&path);
                }
                let _ = tx.send(r.map(|(n, size)| format!("{} lignes · {} → {} en {}", biodb_core::sql::complete::group_digits(n), human_bytes(size), path.display(), human_duration(started.elapsed()))));
                repaint.request_repaint();
            });
        } else {
            let source = d.source.clone();
            let Some(set) = self.export_set(&source) else { return };
            let (sel_rows, cols) = scope(&d, set);
            let columns = set.columns.clone();
            let cells = set.cells.clone();
            let opts = d.opts.clone();
            let r2 = rows.clone();
            let started = Instant::now();
            std::thread::spawn(move || {
                let mut view = export::View::new(&columns, &cells);
                if let Some(r) = &sel_rows {
                    view = view.with_rows(r);
                }
                if let Some(c) = &cols {
                    view = view.with_cols(c);
                }
                let n = view.row_count() as u64;
                let r = export::save(&path, &view, format, &opts).map(|()| {
                    r2.store(n, Ordering::Relaxed);
                    let size = std::fs::metadata(&path).map_or(0, |m| m.len());
                    format!("{} lignes · {} → {} en {}", biodb_core::sql::complete::group_digits(n), human_bytes(size), path.display(), human_duration(started.elapsed()))
                });
                let _ = tx.send(r);
                repaint.request_repaint();
            });
        }
        // BIODB_EXPORT_CANCEL=ms: the stop button pressed after that long (tests).
        if let Some(ms) = std::env::var("BIODB_EXPORT_CANCEL").ok().and_then(|v| v.parse::<u64>().ok()) {
            let c = cancel.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(ms));
                c.store(true, Ordering::Relaxed);
            });
        }
        self.export_job = Some(ExportJob { title, rows, bytes, cancel, rx, started: Instant::now(), done: None, streaming });
    }

    pub(super) fn export_job_dialog(&mut self, ctx: &egui::Context) {
        let Some(job) = &mut self.export_job else { return };
        if job.done.is_none()
            && let Ok(r) = job.rx.try_recv()
        {
            job.done = Some(r);
        }
        if job.done.is_none() {
            ctx.request_repaint_after(std::time::Duration::from_millis(150));
        }
        let mut close = false;
        egui::Modal::new(egui::Id::unique("export-job")).frame(dialog_frame()).show(ctx, |ui| {
            ui.set_width(560.0);
            ui.label(RichText::new(&job.title).font(semibold(15.0)));
            ui.add_space(10.0);
            match &job.done {
                None => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        let rows = job.rows.load(Ordering::Relaxed);
                        let text = if job.streaming {
                            format!("{} lignes · {} écrits · {}", biodb_core::sql::complete::group_digits(rows), human_bytes(job.bytes.load(Ordering::Relaxed)), human_duration(job.started.elapsed()))
                        } else {
                            format!("Écriture… {}", human_duration(job.started.elapsed()))
                        };
                        ui.label(RichText::new(text).color(theme::TEXT_DIM));
                    });
                    ui.add_space(10.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if job.streaming && plain_button(ui, Icon::Stop, "Arrêter", !job.cancel.load(Ordering::Relaxed)).clicked() {
                            job.cancel.store(true, Ordering::Relaxed);
                        }
                    });
                }
                Some(r) => {
                    let (icon, color, text) = match r {
                        Ok(t) => (Icon::Check, theme::GREEN, t.clone()),
                        Err(e) => (Icon::Warning, theme::ERROR, e.clone()),
                    };
                    ui.horizontal(|ui| {
                        let (rr, _) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
                        icons::paint(ui.painter(), icon, rr, color);
                        ui.label(RichText::new(if r.is_ok() { "Exporté" } else { "Échec" }).font(semibold(14.0)).color(color));
                    });
                    ui.add_space(4.0);
                    ui.add(egui::Label::new(RichText::new(text).color(theme::TEXT)).wrap());
                    ui.add_space(12.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if accent_button(ui, Icon::Check, "Fermer", true).clicked() || ui.input(|i| i.key_pressed(Key::Enter) || i.key_pressed(Key::Escape)) {
                            close = true;
                        }
                    });
                }
            }
        });
        if close {
            self.export_job = None;
        }
    }
}

/// Rows and columns taken from the dialog's choices (None: all).
fn scope(d: &ExportDialog, set: &ResultSet) -> (Option<Vec<usize>>, Option<Vec<usize>>) {
    let rows = match d.rows {
        Rows::All => None,
        Rows::Shown => d.shown.clone(),
        Rows::Selected => Some(d.selected.clone()),
    };
    let cols = if d.visible_only { d.visible.clone().or_else(|| Some(set.view.visible_columns(set.columns.len()))) } else { None };
    (rows, cols)
}

#[allow(clippy::too_many_arguments)]
async fn stream_export(
    server: Arc<biodb_core::db::Server>,
    db: Option<String>,
    sql: String,
    format: Format,
    opts: Options,
    cols: Option<Vec<usize>>,
    path: PathBuf,
    rows: Arc<AtomicU64>,
    bytes: Arc<AtomicU64>,
    cancel: Arc<AtomicBool>,
) -> Result<(u64, u64), String> {
    use std::io::Write;
    let mut conn = server.new_conn().await?;
    let id = conn.id();
    if let Some(db) = db {
        conn.query_drop(format!("USE {}", biodb_core::sql::complete::quote_ident(&db))).await.map_err(|e| e.to_string())?;
    }
    let file = std::fs::File::create(&path).map_err(|e| format!("{} : {e}", path.display()))?;
    struct Counting<W> {
        inner: W,
        n: Arc<AtomicU64>,
    }
    impl<W: Write> Write for Counting<W> {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            let k = self.inner.write(b)?;
            self.n.fetch_add(k as u64, Ordering::Relaxed);
            Ok(k)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            self.inner.flush()
        }
    }
    let mut w = std::io::BufWriter::with_capacity(1 << 16, Counting { inner: file, n: bytes.clone() });
    let io = |e: std::io::Error| format!("{} : {e}", path.display());
    let mut result = conn.query_iter(sql).await.map_err(|e| e.to_string())?;
    let columns: Vec<biodb_core::db::ColumnInfo> = result.columns().map(|c| c.iter().map(biodb_core::db::column_info).collect()).unwrap_or_default();
    if columns.is_empty() {
        return Err("la requête ne renvoie pas de lignes".into());
    }
    let binary: Vec<bool> = columns.iter().map(|c| c.binary).collect();
    let mut stream = export::Stream::new(format, opts, columns, cols);
    stream.begin(&mut w).map_err(io)?;
    let mut chunk = biodb_core::db::Cells::new(binary.len());
    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = server.kill_query(id).await;
            return Err("export arrêté ; fichier partiel supprimé".into());
        }
        let row: Option<mysql_async::Row> = result.next().await.map_err(|e| e.to_string())?;
        let Some(row) = row else { break };
        for (i, b) in binary.iter().enumerate() {
            chunk.push_value_full(row.as_ref(i).unwrap_or(&mysql_async::Value::NULL), *b);
        }
        if chunk.rows() >= 2000 || chunk.bytes() > 8 << 20 {
            let n = chunk.rows() as u64;
            stream.chunk(&mut w, std::mem::replace(&mut chunk, biodb_core::db::Cells::new(binary.len()))).map_err(io)?;
            rows.fetch_add(n, Ordering::Relaxed);
        }
    }
    let n = chunk.rows() as u64;
    stream.chunk(&mut w, chunk).map_err(io)?;
    rows.fetch_add(n, Ordering::Relaxed);
    stream.finish(&mut w).map_err(io)?;
    w.flush().map_err(io)?;
    drop(result);
    Ok((stream.rows(), bytes.load(Ordering::Relaxed)))
}
