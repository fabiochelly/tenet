//! Exporting a base (dump) and loading a SQL file: the window of choices, the work on its own
//! connections, then the window that follows it.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use egui::{Align, Align2, Color32, FontId, Frame, Key, Layout, Margin, Rect, RichText, Sense, Shape, Stroke, StrokeKind, Ui, pos2, vec2};
use tenet_db::config::Connection;
use tenet_db::sql::complete::group_digits;
use tenet_db::{dump, load};

use super::{App, today};
use crate::icons::{self, Icon};
use crate::theme;
use crate::widgets::{self, accent_button, badge, dialog_frame, human_bytes, human_duration, icon_button, medium, plain_button, semibold};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum JobKind {
    Dump,
    Load,
}

/// What the path designates on the disk.
#[derive(Clone, Copy, PartialEq)]
enum Target {
    Nothing,
    File(u64),
    Folder,
}

pub(super) struct JobSetup {
    kind: JobKind,
    database: String,
    path: String,
    compress: dump::Compress,
    workers: u32,
    drop: bool,
    create_database: bool,
    /// Load: through SSH, with the server's own client.
    via_ssh: bool,
    /// The path last looked at, when, and what it is: the disk is not read at every frame.
    seen: Option<(String, Instant, Target)>,
}

enum Progress {
    Dump(Arc<dump::Progress>),
    Load(Arc<load::Progress>),
}

pub(super) struct Job {
    pub(super) kind: JobKind,
    title: String,
    path: String,
    progress: Progress,
    cancel: Arc<AtomicBool>,
    pub(super) rx: Receiver<Result<String, String>>,
    started: Instant,
    pub(super) done: Option<Result<String, String>>,
}

const WIDTH: f32 = 540.0;
/// Between two groups, and between a label and its field.
const GAP: f32 = 18.0;
const LABEL_GAP: f32 = 6.0;
const FIELD: f32 = 30.0;

fn file_name(database: &str, compress: dump::Compress) -> String {
    format!("{}-{}{}", if database.is_empty() { "dump" } else { database }, today(), compress.extension())
}

impl JobSetup {
    /// Another base: the file takes its name, unless the user wrote one.
    fn set_database(&mut self, database: String) {
        let path = Path::new(&self.path);
        if self.kind == JobKind::Dump && path.file_name().is_some_and(|n| n.to_string_lossy() == file_name(&self.database, self.compress)) {
            self.path = path.with_file_name(file_name(&database, self.compress)).to_string_lossy().into_owned();
        }
        self.database = database;
    }

    /// The file's ending follows the compression.
    fn set_compress(&mut self, compress: dump::Compress) {
        let base = self.path.trim_end_matches(".zst").trim_end_matches(".gz").trim_end_matches(".sql");
        self.path = format!("{base}{}", compress.extension());
        self.compress = compress;
    }

    fn target(&mut self) -> Target {
        let path = self.path.trim();
        if let Some((p, at, t)) = &self.seen
            && p == path
            && at.elapsed() < Duration::from_secs(1)
        {
            return *t;
        }
        let t = match std::fs::metadata(path) {
            Ok(m) if m.is_dir() => Target::Folder,
            Ok(m) => Target::File(m.len()),
            Err(_) => Target::Nothing,
        };
        self.seen = Some((path.to_string(), Instant::now(), t));
        t
    }

    fn browse(&mut self) {
        let path = PathBuf::from(self.path.trim());
        let mut dialog = rfd::FileDialog::new();
        if let Some(dir) = path.parent().filter(|d| d.is_dir()) {
            dialog = dialog.set_directory(dir);
        }
        let picked = match self.kind {
            JobKind::Dump => dialog.set_file_name(path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default()).save_file(),
            JobKind::Load => dialog.add_filter("SQL", &["sql", "gz", "zst"]).pick_file(),
        };
        if let Some(p) = picked {
            self.path = p.display().to_string();
        }
    }
}

// ── Pieces ──────────────────────────────────────────────────────────────────

fn label(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).font(medium(12.0)).color(theme::TEXT_DIM));
    ui.add_space(LABEL_GAP);
}

/// A line of explanation under a field.
fn note(ui: &mut Ui, text: &str, color: Color32) {
    ui.add_space(LABEL_GAP);
    ui.add(egui::Label::new(RichText::new(text).size(12.0).color(color)).wrap());
}

/// The path, the folder button inside the field. True when that button is clicked.
fn path_field(ui: &mut Ui, path: &mut String, hint: &str) -> bool {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), FIELD), Sense::hover());
    let back = ui.painter().add(Shape::Noop);
    let text = Rect::from_min_max(rect.min + vec2(10.0, 0.0), rect.max - vec2(FIELD + 4.0, 0.0));
    let edit = egui::TextEdit::singleline(path).frame(Frame::NONE).margin(Margin::ZERO).font(FontId::proportional(13.0)).hint_text(hint).align(egui::Align2::LEFT_CENTER).desired_width(text.width());
    let focused = ui.put(text, edit).has_focus();
    ui.painter().set(back, egui::epaint::RectShape::new(rect, 7.0, theme::INPUT, Stroke::new(1.0, if focused { theme::ACCENT } else { theme::BORDER_STRONG }), StrokeKind::Inside));
    let button = Rect::from_min_max(pos2(rect.max.x - FIELD, rect.min.y), rect.max);
    ui.scope_builder(egui::UiBuilder::new().max_rect(button), |ui| icon_button(ui, Icon::FolderOpen, "Choisir…", true, None)).inner.clicked()
}

/// Choices side by side, of equal widths; the one clicked.
fn segments(ui: &mut Ui, labels: &[&str], current: usize) -> Option<usize> {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), FIELD), Sense::hover());
    ui.painter().rect(rect, 7.0, theme::INPUT, Stroke::new(1.0, theme::BORDER_STRONG), StrokeKind::Inside);
    let inner = rect.shrink(3.0);
    let w = inner.width() / labels.len() as f32;
    let mut picked = None;
    for (k, text) in labels.iter().enumerate() {
        let cell = Rect::from_min_size(pos2(inner.min.x + w * k as f32, inner.min.y), vec2(w, inner.height()));
        let resp = ui.interact(cell, ui.scope_id().with((labels[0], k)), Sense::click());
        let on = k == current;
        resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, on, *text));
        let hover = ui.ctx().animate_bool(resp.id, resp.hovered() && !on);
        if on {
            ui.painter().rect_filled(cell, 5.0, theme::mix(theme::HOVER, theme::ACCENT, 0.35));
        } else if hover > 0.0 {
            ui.painter().rect_filled(cell, 5.0, theme::HOVER.gamma_multiply(hover));
        }
        ui.painter().text(cell.center(), Align2::CENTER_CENTER, *text, medium(12.5), if on { theme::TEXT } else { theme::mix(theme::TEXT_DIM, theme::TEXT, hover) });
        if resp.clicked() && !on {
            picked = Some(k);
        }
    }
    picked
}

/// The options, one per line, in a common frame.
fn options(ui: &mut Ui, content: impl FnOnce(&mut Ui)) {
    Frame::new().fill(theme::PANEL).stroke(Stroke::new(1.0, theme::BORDER)).corner_radius(8).inner_margin(Margin::symmetric(14, 2)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        content(ui);
    });
}

fn rule(ui: &mut Ui) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(r, 0.0, theme::BORDER);
}

/// A line of [`options`]: what it does, how it is written, room for its control on the right.
fn option_line(ui: &mut Ui, title: &str, detail: &str, sense: Sense) -> (Rect, egui::Response) {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 50.0), sense);
    let y = rect.center().y;
    ui.painter().text(pos2(rect.min.x, y - 9.0), Align2::LEFT_CENTER, title, medium(13.0), theme::TEXT);
    ui.painter().text(pos2(rect.min.x, y + 9.0), Align2::LEFT_CENTER, detail, FontId::proportional(11.5), theme::FAINT);
    (rect, resp)
}

fn switch_line(ui: &mut Ui, title: &str, detail: &str, on: &mut bool) {
    let (rect, resp) = option_line(ui, title, detail, Sense::click());
    if resp.clicked() {
        *on = !*on;
    }
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, *on, title));
    let k = ui.ctx().animate_bool(resp.id, *on);
    let r = Rect::from_center_size(pos2(rect.max.x - 17.0, rect.center().y), vec2(34.0, 18.0));
    let edge = if resp.hovered() { theme::ACCENT } else { theme::mix(theme::BORDER_STRONG, theme::ACCENT, k) };
    ui.painter().rect(r, 9.0, theme::mix(theme::HOVER, theme::ACCENT_FILL, k), Stroke::new(1.0, edge), StrokeKind::Inside);
    ui.painter().circle_filled(pos2(egui::lerp(r.min.x + 9.0..=r.max.x - 9.0, k), r.center().y), 6.0, Color32::WHITE);
}

/// − n +; the number is also dragged or typed.
fn workers_line(ui: &mut Ui, n: &mut u32) {
    let (rect, _) = option_line(ui, "Connexions parallèles", "Davantage va plus vite mais charge le serveur", Sense::hover());
    let r = Rect::from_center_size(pos2(rect.max.x - 48.0, rect.center().y), vec2(96.0, 28.0));
    ui.painter().rect(r, 7.0, theme::INPUT, Stroke::new(1.0, theme::BORDER_STRONG), StrokeKind::Inside);
    for (less, x) in [(true, r.min.x + 14.0), (false, r.max.x - 14.0)] {
        let cell = Rect::from_center_size(pos2(x, r.center().y), vec2(24.0, 24.0));
        let enabled = if less { *n > 1 } else { *n < 16 };
        let resp = ui.interact(cell, ui.scope_id().with(("workers", less)), if enabled { Sense::click() } else { Sense::hover() });
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, if less { "Moins" } else { "Plus" }));
        if enabled && resp.hovered() {
            ui.painter().rect_filled(cell, 5.0, theme::HOVER);
        }
        let color = if enabled { theme::TEXT } else { theme::BORDER_STRONG };
        let c = cell.center();
        ui.painter().line_segment([c - vec2(4.5, 0.0), c + vec2(4.5, 0.0)], Stroke::new(1.5, color));
        if !less {
            ui.painter().line_segment([c - vec2(0.0, 4.5), c + vec2(0.0, 4.5)], Stroke::new(1.5, color));
        }
        if resp.clicked() {
            *n = if less { *n - 1 } else { *n + 1 };
        }
    }
    ui.scope(|ui| {
        let w = &mut ui.visuals_mut().widgets;
        for s in [&mut w.inactive, &mut w.hovered, &mut w.active] {
            s.weak_bg_fill = Color32::TRANSPARENT;
            s.bg_fill = Color32::TRANSPARENT;
            s.bg_stroke = Stroke::NONE;
        }
        ui.spacing_mut().button_padding = vec2(2.0, 0.0);
        ui.spacing_mut().interact_size = vec2(36.0, 24.0);
        ui.put(Rect::from_center_size(r.center(), vec2(36.0, 24.0)), egui::DragValue::new(n).range(1..=16).speed(0.1));
    });
}

fn warning(ui: &mut Ui, text: &str) {
    ui.add_space(GAP);
    Frame::new().fill(theme::ERROR.gamma_multiply(0.10)).stroke(Stroke::new(1.0, theme::ERROR.gamma_multiply(0.4))).corner_radius(8).inner_margin(Margin::symmetric(12, 9)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
            icons::paint(ui.painter(), Icon::Warning, r, theme::ERROR);
            ui.label(RichText::new(text).size(12.5).color(theme::TEXT));
        });
    });
}

/// The spacing is written in the window itself: the one inherited from Tenet is tight.
fn prepare(ui: &mut Ui) {
    ui.set_width(WIDTH);
    ui.spacing_mut().item_spacing = vec2(8.0, 0.0);
}

// ── The windows ─────────────────────────────────────────────────────────────

/// Some(true): started; Some(false): given up.
fn setup_ui(ui: &mut Ui, j: &mut JobSetup, conn: &Connection, names: &[String]) -> Option<bool> {
    prepare(ui);
    let dumping = j.kind == JobKind::Dump;
    // Enter starts an export that replaces no file; a focused button or field keeps its own
    // Enter (looked at now: a field gives up the focus when it takes the key).
    let free = ui.memory(|m| m.focused().is_none());
    ui.label(RichText::new(if dumping { "Exporter une base" } else { "Charger un fichier SQL" }).font(semibold(17.0)).color(theme::TEXT));
    ui.add_space(5.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new(&conn.name).size(12.5).color(theme::TEXT_DIM));
        if conn.production {
            badge(ui, "PROD", theme::PROD);
        }
    });
    ui.add_space(GAP + 2.0);

    label(ui, if dumping { "Base" } else { "Base de destination" });
    let current = if j.database.is_empty() { "Choisir une base" } else { &j.database };
    if let Some(db) = widgets::search_combo(ui, "job-db", current, names, ui.available_width(), Some((Icon::Database, theme::YELLOW))) {
        j.set_database(db);
    }
    ui.add_space(GAP);

    label(ui, "Fichier");
    if path_field(ui, &mut j.path, if dumping { "" } else { ".sql, .sql.zst ou .sql.gz" }) {
        j.browse();
    }
    let target = j.target();
    let typed = !j.path.trim().is_empty();
    match target {
        Target::Folder => note(ui, "C'est un dossier : ajoutez un nom de fichier", theme::ERROR),
        Target::File(_) if dumping => note(ui, "Ce fichier existe déjà : il sera remplacé", theme::YELLOW),
        Target::File(n) => note(ui, &human_bytes(n), theme::FAINT),
        Target::Nothing if !dumping && typed => note(ui, "Fichier introuvable", theme::ERROR),
        Target::Nothing => {}
    }
    ui.add_space(GAP);

    if dumping {
        label(ui, "Compression");
        let (k, about) = match j.compress {
            dump::Compress::Zstd(_) => (0, "Recommandé : rapide, et le fichier le plus petit"),
            dump::Compress::Gzip(_) => (1, "Plus lent, mais lisible par tous les outils"),
            dump::Compress::None => (2, "Du SQL en clair, bien plus volumineux"),
        };
        if let Some(k) = segments(ui, &["zstd", "gzip", "Aucune"], k) {
            j.set_compress([dump::Compress::Zstd(3), dump::Compress::Gzip(1), dump::Compress::None][k]);
        }
        note(ui, about, theme::FAINT);
        ui.add_space(GAP);
    } else if let Some(ssh) = &conn.ssh {
        label(ui, "Méthode");
        if let Some(k) = segments(ui, &["Depuis Tenet", "Via SSH"], usize::from(j.via_ssh)) {
            j.via_ssh = k == 1;
        }
        if j.via_ssh {
            note(ui, &format!("Le plus rapide : le fichier est envoyé compressé à {}, puis exécuté par son client mysql. Une erreur arrête le chargement.", ssh.host), theme::FAINT);
        } else {
            note(ui, "Les requêtes partent en parallèle, sur plusieurs connexions", theme::FAINT);
            ui.add_space(GAP);
        }
    }

    if dumping {
        options(ui, |ui| {
            switch_line(ui, "Remplacer les tables existantes", "DROP TABLE avant chaque CREATE TABLE", &mut j.drop);
            rule(ui);
            switch_line(ui, "Créer la base au chargement", "CREATE DATABASE et USE en tête du fichier", &mut j.create_database);
            rule(ui);
            workers_line(ui, &mut j.workers);
        });
    } else if !j.via_ssh {
        options(ui, |ui| workers_line(ui, &mut j.workers));
    }
    if !dumping && conn.production {
        warning(ui, "Connexion de production : le fichier modifiera ses données");
    }

    ui.add_space(GAP + 4.0);
    let ok = !j.database.is_empty() && typed && if dumping { target != Target::Folder } else { matches!(target, Target::File(_)) };
    let mut action = None;
    ui.allocate_ui_with_layout(vec2(ui.available_width(), 30.0), Layout::right_to_left(Align::Center), |ui| {
        let (icon, text) = if dumping { (Icon::Download, "Exporter") } else { (Icon::Upload, "Charger") };
        if accent_button(ui, icon, text, ok).clicked() {
            action = Some(true);
        }
        if plain_button(ui, Icon::Cross, "Annuler", true).clicked() {
            action = Some(false);
        }
    });
    if ui.input(|i| i.key_pressed(Key::Escape)) {
        action = Some(false);
    } else if dumping && ok && target == Target::Nothing && free && ui.input(|i| i.key_pressed(Key::Enter)) {
        action = Some(true);
    }
    action
}

/// A figure over its name.
fn figure(ui: &mut Ui, rect: Rect, value: &str, name: &str) {
    ui.painter().text(rect.min, Align2::LEFT_TOP, value, medium(14.0), theme::TEXT);
    ui.painter().text(rect.min + vec2(0.0, 20.0), Align2::LEFT_TOP, name, FontId::proportional(11.5), theme::FAINT);
}

/// True to close it.
fn job_ui(ui: &mut Ui, job: &Job) -> bool {
    prepare(ui);
    let mut close = false;
    let (fraction, figures, current) = match &job.progress {
        Progress::Dump(p) => {
            let total = p.tables_total.load(Ordering::Relaxed);
            let done = p.tables_done.load(Ordering::Relaxed);
            let rows = p.rows.load(Ordering::Relaxed);
            let est = p.rows_estimate.load(Ordering::Relaxed).max(1);
            let f = (rows as f32 / est as f32).max(done as f32 / total.max(1) as f32).min(0.99);
            (f, [(format!("{done} / {total}"), "tables"), (group_digits(rows), "lignes"), (human_bytes(p.bytes.load(Ordering::Relaxed)), "de SQL")], p.current.lock().map(|c| c.join(", ")).unwrap_or_default())
        }
        Progress::Load(p) => {
            let total = p.file_bytes.load(Ordering::Relaxed);
            let read = p.read.load(Ordering::Relaxed);
            let f = (read as f32 / total.max(1) as f32).min(1.0);
            (f, [(human_bytes(read), "lus"), (human_bytes(total), "au total"), (group_digits(p.statements.load(Ordering::Relaxed)), "requêtes")], p.current.lock().map(|c| c.clone()).unwrap_or_default())
        }
    };
    ui.horizontal(|ui| {
        if let Some(r) = &job.done {
            let (icon, color) = if r.is_ok() { (Icon::Check, theme::GREEN) } else { (Icon::Warning, theme::ERROR) };
            let (rr, _) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
            icons::paint(ui.painter(), icon, rr, color);
        }
        let end = match &job.done {
            None => "",
            Some(Ok(_)) => " : terminé",
            Some(Err(_)) => " : échec",
        };
        ui.add(egui::Label::new(RichText::new(format!("{}{end}", job.title)).font(semibold(17.0)).color(theme::TEXT)).truncate());
    });
    ui.add_space(5.0);
    ui.add(egui::Label::new(RichText::new(&job.path).size(12.0).color(theme::TEXT_DIM)).wrap());
    ui.add_space(GAP + 2.0);
    match &job.done {
        None => {
            let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 6.0), Sense::hover());
            ui.painter().rect_filled(row, 3.0, theme::INPUT);
            // Never narrower than its round ends.
            let w = (row.width() * fraction).max(6.0);
            ui.painter().rect_filled(Rect::from_min_size(row.min, vec2(w, row.height())), 3.0, theme::ACCENT);
            ui.add_space(8.0);
            let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 16.0), Sense::hover());
            let g = ui.painter().layout_no_wrap(format!("{:.0} %", fraction * 100.0), medium(12.0), theme::TEXT);
            let left = Rect::from_min_max(row.min, pos2(row.max.x - g.size().x - 12.0, row.max.y));
            ui.painter().galley(pos2(row.max.x - g.size().x, row.center().y - g.size().y / 2.0), g, theme::TEXT);
            // On one line: a statement being loaded may hold line breaks.
            let shown: String = current.chars().take(160).map(|c| if c.is_control() { ' ' } else { c }).collect();
            let mut line = egui::text::LayoutJob::simple_singleline(shown, FontId::monospace(11.5), theme::FAINT);
            line.wrap = egui::text::TextWrapping { max_width: left.width(), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
            let g = ui.painter().layout_job(line);
            ui.painter().galley(pos2(left.min.x, left.center().y - g.size().y / 2.0), g, theme::FAINT);
            ui.add_space(GAP);
            let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::hover());
            let w = row.width() / 4.0;
            let t = job.started.elapsed();
            let elapsed = (if t.as_secs() < 60 { format!("{} s", t.as_secs()) } else { human_duration(t) }, "écoulées");
            for (k, (value, name)) in figures.iter().chain([&elapsed]).enumerate() {
                figure(ui, Rect::from_min_size(row.min + vec2(w * k as f32, 0.0), vec2(w, row.height())), value, name);
            }
        }
        Some(r) => {
            let (Ok(text) | Err(text)) = r;
            egui::ScrollArea::vertical().max_height(260.0).auto_shrink([false, true]).show(ui, |ui| {
                ui.add(egui::Label::new(RichText::new(text).size(13.0).color(theme::TEXT)).wrap());
            });
        }
    }
    ui.add_space(GAP + 4.0);
    ui.allocate_ui_with_layout(vec2(ui.available_width(), 30.0), Layout::right_to_left(Align::Center), |ui| {
        if job.done.is_none() {
            let stopping = job.cancel.load(Ordering::Relaxed);
            if plain_button(ui, Icon::Stop, if stopping { "Arrêt…" } else { "Arrêter" }, !stopping).clicked() {
                job.cancel.store(true, Ordering::Relaxed);
            }
        } else if accent_button(ui, Icon::Check, "Fermer", true).clicked() || ui.input(|i| i.key_pressed(Key::Enter) || i.key_pressed(Key::Escape)) {
            close = true;
        }
    });
    close
}

impl App {
    pub(super) fn open_job_setup(&mut self, kind: JobKind, database: Option<String>, via_ssh: bool) {
        let Some(s) = self.sessions.get(self.active) else { return };
        let database = database.or_else(|| s.catalog.current.clone()).unwrap_or_default();
        let via_ssh = via_ssh && s.conn.ssh.is_some();
        let compress = dump::Compress::Zstd(3);
        let path = match kind {
            JobKind::Dump => tenet_db::config::home_dir().join(file_name(&database, compress)).to_string_lossy().into_owned(),
            JobKind::Load => String::new(),
        };
        self.job_setup = Some(JobSetup { kind, database, path, compress, workers: self.config.settings.workers, drop: true, create_database: false, via_ssh, seen: None });
    }

    pub(super) fn job_setup_dialog(&mut self, ctx: &egui::Context) {
        let Some(j) = &mut self.job_setup else { return };
        let Some(s) = self.sessions.get(self.active) else {
            self.job_setup = None;
            return;
        };
        let names: Vec<String> = s.catalog.databases.iter().map(|d| d.name.clone()).collect();
        let action = egui::Modal::new(egui::Id::unique("job-setup")).frame(dialog_frame()).show(ctx, |ui| setup_ui(ui, j, &s.conn, &names)).inner;
        match action {
            Some(false) => self.job_setup = None,
            Some(true) => {
                let j = self.job_setup.take().unwrap();
                self.config.settings.workers = j.workers;
                self.start_job(ctx, j);
            }
            None => {}
        }
    }

    fn start_job(&mut self, ctx: &egui::Context, j: JobSetup) {
        let Some(s) = self.sessions.get(self.active) else { return };
        let Some(server) = s.server.clone() else { return };
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = channel();
        let repaint = ctx.clone();
        let path = PathBuf::from(j.path.trim());
        let (title, progress) = match j.kind {
            JobKind::Dump => {
                let p = Arc::new(dump::Progress::default());
                let mut o = dump::DumpOptions::new(&j.database);
                o.workers = j.workers as usize;
                o.compression = j.compress;
                o.drop = j.drop;
                o.create_database = j.create_database;
                o.insert_rows = self.config.settings.insert_rows as usize;
                let (p2, c2) = (p.clone(), cancel.clone());
                self.rt.spawn(async move {
                    let r = dump::dump(server, o, path.clone(), p2, c2).await.map(|r| {
                        format!("{} tables, {} lignes · {} SQL → {} en {}", r.tables, group_digits(r.rows), human_bytes(r.sql_bytes), human_bytes(r.file_bytes), human_duration(r.elapsed))
                    });
                    let _ = tx.send(r);
                    repaint.request_repaint();
                });
                (format!("Export de {}", j.database), Progress::Dump(p))
            }
            JobKind::Load if j.via_ssh => {
                let p = Arc::new(load::Progress::default());
                let conn = s.conn.clone();
                let credentials = crate::session::credentials(self.vault.as_ref(), &conn);
                let db = j.database.clone();
                let (p2, c2) = (p.clone(), cancel.clone());
                self.rt.spawn(async move {
                    let r = async {
                        let (password, secrets) = credentials?;
                        tenet_db::remote::ssh_load(&conn, password, secrets, &db, path, p2, c2).await
                    }
                    .await
                    .map(|r| {
                        let mut t = format!("Chargé via SSH en {} · {} envoyés", human_duration(r.elapsed), human_bytes(r.sent));
                        if !r.output.is_empty() {
                            t.push_str(&format!("\n{}", r.output));
                        }
                        t
                    });
                    let _ = tx.send(r);
                    repaint.request_repaint();
                });
                (format!("Chargement dans {} via SSH", j.database), Progress::Load(p))
            }
            JobKind::Load => {
                let p = Arc::new(load::Progress::default());
                let o = load::LoadOptions { database: Some(j.database.clone()), workers: j.workers as usize, ..Default::default() };
                let (p2, c2) = (p.clone(), cancel.clone());
                self.rt.spawn(async move {
                    let r = load::load(server, path, o, p2, c2).await.map(|r| {
                        let mut t = format!("{} requêtes en {}", group_digits(r.statements), human_duration(r.elapsed));
                        if !r.errors.is_empty() {
                            t.push_str(&format!(" · {} erreur(s) :\n{}", r.errors.len(), r.errors.iter().take(5).cloned().collect::<Vec<_>>().join("\n")));
                        }
                        t
                    });
                    let _ = tx.send(r);
                    repaint.request_repaint();
                });
                (format!("Chargement dans {}", j.database), Progress::Load(p))
            }
        };
        self.job = Some(Job { kind: j.kind, title, path: j.path.trim().to_string(), progress, cancel, rx, started: Instant::now(), done: None });
    }

    pub(super) fn job_dialog(&mut self, ctx: &egui::Context) {
        let Some(job) = &self.job else { return };
        if egui::Modal::new(egui::Id::unique("job")).frame(dialog_frame()).show(ctx, |ui| job_ui(ui, job)).inner {
            self.job = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(path: &str) -> JobSetup {
        JobSetup { kind: JobKind::Dump, database: "crm".into(), path: path.into(), compress: dump::Compress::Zstd(3), workers: 6, drop: true, create_database: false, via_ssh: false, seen: None }
    }

    #[test]
    fn the_file_follows_the_base_until_it_is_named_by_hand() {
        let mut j = setup(&format!("/tmp/{}", file_name("crm", dump::Compress::Zstd(3))));
        j.set_compress(dump::Compress::Gzip(1));
        j.set_database("boutique".into());
        assert_eq!(j.path, format!("/tmp/boutique-{}.sql.gz", today()));
        let mut j = setup("/tmp/avant-migration.sql.zst");
        j.set_database("boutique".into());
        j.set_compress(dump::Compress::None);
        assert_eq!(j.path, "/tmp/avant-migration.sql");
    }
}
