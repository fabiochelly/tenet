//! The window: connections and their schema on the left, the SQL editor above the results, and
//! the dialogs (connection, dump, load, confirmation before a risky statement).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::Instant;

use egui::{Align, Align2, Color32, FontFamily, FontId, Frame, Key, Layout, Margin, Modifiers, Panel, RichText, Sense, Stroke, Ui, pos2, vec2};

use tenet_db::config::{Config, Connection, Engine, Ssh, SshAuth, Tls, default_path};
use tenet_db::db::Control;
use tenet_db::sql::classify::{Effect, classify};
use tenet_db::sql::complete::{group_digits, quote_ident};
use tenet_db::table_edit::ObjectOp;
use tenet_db::sql::split::editor_statements as statements;
use tenet_db::fuzzy::SchemaTableMatch;
use tenet_db::vault::Vault;
use tenet_db::{dump, load};

#[path = "diff_view.rs"]
mod diff_view;
#[path = "multi_view.rs"]
mod multi_view;
#[path = "export_view.rs"]
mod export_view;
#[path = "history_view.rs"]
mod history_view;
#[path = "plan_view.rs"]
mod plan_view;
#[path = "edits_view.rs"]
mod edits_view;
#[path = "table_editor.rs"]
mod table_editor;
#[path = "s3_view.rs"]
mod s3_view;

/// What the results area shows in place of the results and the log.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Side {
    None,
    History,
    Plan,
}

use crate::grid::{self, GridState};
use crate::icons::{self, Icon};
use crate::session::{Session, State};
use crate::theme;
use crate::tabs;
use crate::widgets::{self, dialog_frame, field_label, human_bytes, human_duration, icon_button, labeled_button, medium, semibold};

struct Confirm {
    statements: Vec<String>,
    reasons: Vec<String>,
}

struct ConnDialog {
    draft: Connection,
    password: String,
    ssh_secret: String,
    use_ssh: bool,
    is_new: bool,
    error: Option<String>,
    testing: Option<Receiver<Result<String, String>>>,
    tested: Option<Result<String, String>>,
}

impl ConnDialog {
    fn new(draft: Connection, is_new: bool) -> Self {
        let use_ssh = draft.ssh.is_some();
        Self { draft, password: String::new(), ssh_secret: String::new(), use_ssh, is_new, error: None, testing: None, tested: None }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum JobKind {
    Dump,
    Load,
}

struct JobSetup {
    kind: JobKind,
    database: String,
    path: String,
    compress: dump::Compress,
    workers: u32,
    drop: bool,
    create_database: bool,
    /// Load: through SSH, with the server's own client.
    via_ssh: bool,
}

enum Progress {
    Dump(Arc<dump::Progress>),
    Load(Arc<load::Progress>),
}

struct Job {
    kind: JobKind,
    title: String,
    progress: Progress,
    cancel: Arc<AtomicBool>,
    rx: Receiver<Result<String, String>>,
    started: Instant,
    done: Option<Result<String, String>>,
}

enum Toast {
    Info(String),
    Error(String),
}

pub struct App {
    /// Dans la fenêtre de Tenet : le style et les polices sont les siens.
    embedded: bool,
    rt: tokio::runtime::Runtime,
    config: Config,
    config_path: PathBuf,
    vault: Option<Vault>,
    vault_rx: Option<Receiver<Result<Vault, String>>>,
    sessions: Vec<Session>,
    active: usize,
    /// The object storages open; the one shown takes the place of the editor and the results.
    s3: Vec<s3_view::S3Session>,
    s3_active: Option<usize>,
    s3_dialog: Option<s3_view::S3Dialog>,
    grid: GridState,
    confirm: Option<Confirm>,
    conn_dialog: Option<ConnDialog>,
    job_setup: Option<JobSetup>,
    diff: Option<diff_view::DiffDialog>,
    structure: table_editor::StructureState,
    multi_setup: Option<multi_view::MultiSetup>,
    multi: Option<multi_view::MultiRun>,
    /// The results of the run on several bases are shown.
    show_multi: bool,
    /// BIODB_DIFF=reference_db>target_db: the comparison opened and run once connected (tests, captures).
    pending_diff: Option<(String, String)>,
    /// BIODB_MULTI=filter: the editor's text run on the matching bases once connected (tests).
    pending_multi: Option<String>,
    /// Connections clicked before the keyring answered: opened once it has.
    waiting_vault: Vec<String>,
    job: Option<Job>,
    import_rx: Option<Receiver<Result<(Config, String), String>>>,
    tree_filter: String,
    toast: Option<(Toast, Instant)>,
    show_log: bool,
    /// (connection, log length) last looked at: a run that ends picks the tab to show.
    seen_log: (String, usize),
    /// BIODB_RUN: a query typed and run once the session is ready (tests, captures).
    pending_run: Option<String>,
    /// BIODB_CURSOR: (byte offset, since) — set again for a moment, until egui keeps it.
    test_cursor: Option<(usize, std::time::Instant)>,
    /// An input method is composing (its preedit text is not empty).
    ime_composing: bool,
    /// The first frame is over.
    started: bool,
    side: Side,
    history_ui: history_view::HistoryUi,
    export: Option<export_view::ExportDialog>,
    export_job: Option<export_view::ExportJob>,
    edits_dialog: Option<edits_view::EditsDialog>,
    /// The box "run it for real" of EXPLAIN ANALYZE.
    analyze_ok: bool,
    /// BIODB_GRID / BIODB_EXPORT / BIODB_HISTORY / BIODB_EXPLAIN / BIODB_EDIT: done once the
    /// first result is in (tests, captures).
    pending_test: Option<TestSteps>,
    repaint_ctx: egui::Context,
}

/// Steps for captures, from the environment.
#[derive(Default)]
struct TestSteps {
    /// "text" filtered, then "col" or "col:desc" sorted locally.
    grid_filter: Option<String>,
    grid_sort: Option<String>,
    export: bool,
    history: bool,
    explain: Option<bool>,
    /// "row,col,value": a cell changed, then the SQL preview.
    edit: Option<String>,
}

impl TestSteps {
    fn from_env() -> Option<Self> {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let t = TestSteps {
            grid_filter: var("BIODB_GRID_FILTER"),
            grid_sort: var("BIODB_GRID_SORT"),
            export: var("BIODB_EXPORT").is_some(),
            history: var("BIODB_HISTORY").is_some(),
            explain: var("BIODB_EXPLAIN").map(|v| v == "analyze"),
            edit: var("BIODB_EDIT"),
        };
        (t.grid_filter.is_some() || t.grid_sort.is_some() || t.export || t.history || t.explain.is_some() || t.edit.is_some()).then_some(t)
    }
}

impl App {
    pub fn new(ctx: &egui::Context) -> Self {
        Self::create(ctx, false)
    }

    /// La vue pour Tenet : ni polices ni style globaux (ceux de Tenet restent), ni réglage
    /// du défilement (Tenet a le sien).
    pub fn embedded(ctx: &egui::Context) -> Self {
        Self::create(ctx, true)
    }

    fn create(ctx: &egui::Context, embedded: bool) -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().thread_name("tenet-db-io").build().expect("runtime tokio");
        let config_path = default_path();
        let (config, toast) = match Config::load(&config_path) {
            Ok(c) => (c, None),
            Err(e) => (Config::default(), Some((Toast::Error(e), Instant::now()))),
        };
        if !embedded {
            crate::fonts::install(ctx, Some(config.settings.code_font.as_str()).filter(|s| !s.is_empty()));
            theme::apply_style(ctx, config.settings.font_size);
        }
        let (tx, rx) = channel();
        let repaint = ctx.clone();
        rt.spawn(async move {
            let _ = tx.send(Vault::open().await);
            repaint.request_repaint();
        });
        let mut app = Self {
            embedded,
            rt,
            config,
            config_path,
            vault: None,
            vault_rx: Some(rx),
            sessions: Vec::new(),
            active: 0,
            s3: Vec::new(),
            s3_active: None,
            s3_dialog: None,
            grid: GridState::default(),
            confirm: None,
            conn_dialog: None,
            job_setup: None,
            diff: None,
            structure: Default::default(),
            multi_setup: None,
            multi: None,
            show_multi: false,
            pending_multi: std::env::var("BIODB_MULTI").ok(),
            waiting_vault: Vec::new(),
            pending_diff: std::env::var("BIODB_DIFF").ok().and_then(|v| v.split_once('>').map(|(a, b)| (a.to_string(), b.to_string()))),
            job: None,
            import_rx: None,
            tree_filter: std::env::var("BIODB_FILTER").unwrap_or_default(),
            toast,
            show_log: false,
            seen_log: (String::new(), 0),
            pending_run: std::env::var("BIODB_RUN").ok(),
            test_cursor: None,
            ime_composing: false,
            started: false,
            side: Side::None,
            history_ui: Default::default(),
            export: None,
            export_job: None,
            edits_dialog: None,
            analyze_ok: false,
            pending_test: TestSteps::from_env(),
            repaint_ctx: ctx.clone(),
        };
        // No connection yet: offer IntelliJ's.
        if app.config.connections.is_empty() {
            app.import_intellij(ctx, true);
        }
        app
    }

    fn save_config(&mut self) {
        if let Err(e) = self.config.save(&self.config_path) {
            self.toast = Some((Toast::Error(format!("configuration non enregistrée : {e}")), Instant::now()));
        }
    }

    fn info(&mut self, s: impl Into<String>) {
        self.toast = Some((Toast::Info(s.into()), Instant::now()));
    }

    fn error(&mut self, s: impl Into<String>) {
        self.toast = Some((Toast::Error(s.into()), Instant::now()));
    }

    /// `quiet` : lancé tout seul à l'ouverture, il ne dit rien s'il n'a rien trouvé.
    fn import_intellij(&mut self, ctx: &egui::Context, quiet: bool) {
        let (tx, rx) = channel();
        let mut config = self.config.clone();
        let repaint = ctx.clone();
        self.rt.spawn(async move {
            let r = async {
                let vault = Vault::open().await?;
                let home = tenet_db::config::home_dir();
                let report = tenet_db::intellij::import(&mut config, &[home.join("Work"), home.join("biodrive/devs"), home.join("IdeaProjects"), home.join("PhpstormProjects")], &vault).await?;
                let mut text = format!("IntelliJ : {} ajoutée(s), {} mise(s) à jour", report.added, report.updated);
                if report.kept > 0 {
                    text.push_str(&format!(", {} modifiée(s) dans Tenet conservée(s)", report.kept));
                }
                if !report.without_password.is_empty() {
                    text.push_str(&format!(" · sans mot de passe : {}", report.without_password.join(", ")));
                }
                if quiet && report.added + report.updated == 0 && report.without_password.is_empty() {
                    text.clear();
                }
                Ok::<_, String>((config, text))
            }
            .await;
            let _ = tx.send(r);
            repaint.request_repaint();
        });
        self.import_rx = Some(rx);
    }

    fn open_connection(&mut self, ctx: &egui::Context, id: &str) {
        if self.config.s3.iter().any(|a| a.id == id) {
            self.open_s3(ctx, id);
            return;
        }
        self.s3_active = None;
        if let Some(i) = self.sessions.iter().position(|s| s.conn.id == id) {
            self.active = i;
            return;
        }
        let Some(conn) = self.config.connection(id).cloned() else { return };
        // The keyring is still opening: connecting now would go without the password
        // ("Access denied … using password: NO"). Wait for it.
        if self.vault_rx.is_some() {
            if !self.waiting_vault.iter().any(|w| w == id) {
                self.waiting_vault.push(id.to_string());
                self.info(format!("{} : ouverture du trousseau, la connexion suit…", conn.name));
            }
            return;
        }
        let session = Session::open(conn, self.vault.as_ref(), self.rt.handle().clone(), ctx.clone());
        self.sessions.push(session);
        self.active = self.sessions.len() - 1;
        self.grid = GridState::default();
        self.config.settings.last_connection = Some(id.to_string());
    }

    fn close_session(&mut self, i: usize) {
        if i < self.sessions.len() {
            self.sessions[i].save_scratch();
            self.sessions.remove(i);
            self.active = self.active.min(self.sessions.len().saturating_sub(1));
        }
    }

    /// The database session shown: none while a storage is.
    fn session(&mut self) -> Option<&mut Session> {
        if self.s3_active.is_some() {
            return None;
        }
        self.sessions.get_mut(self.active)
    }

    // ── Running ─────────────────────────────────────────────────────────────

    fn request_run(&mut self, all: bool) {
        let Some(s) = self.sessions.get_mut(self.active) else { return };
        if s.state != State::Ready || s.is_running() {
            return;
        }
        let list: Vec<String> = if all {
            let text = s.editor.selection.clone().map_or(s.editor.text.clone(), |r| s.editor.text[r].to_string());
            statements(&text).into_iter().map(|r| text[r].to_string()).collect()
        } else {
            s.editor.target().map(|(_, t)| vec![t]).unwrap_or_default()
        };
        self.run_list(list);
    }

    /// Runs statements on the active session, after a confirmation if they write to production
    /// or look dangerous.
    fn run_list(&mut self, list: Vec<String>) {
        let confirm_prod = self.config.settings.confirm_production_writes;
        let Some(s) = self.sessions.get_mut(self.active) else { return };
        if s.state != State::Ready || s.is_running() {
            return;
        }
        let list: Vec<String> = list.into_iter().filter(|t| !t.trim().is_empty()).collect();
        if list.is_empty() {
            return;
        }
        if s.results.get(s.shown).is_some_and(|r| r.has_edits()) {
            self.error("Des modifications de la grille ne sont pas appliquées : appliquez-les ou annulez-les d'abord.");
            return;
        }
        let mut reasons = Vec::new();
        let mut writes = false;
        for st in &list {
            match classify(st) {
                Effect::Read => {}
                Effect::Write => writes = true,
                Effect::Danger(why) => {
                    writes = true;
                    reasons.push(why);
                }
            }
        }
        if writes && s.conn.read_only {
            let name = s.conn.name.clone();
            self.error(format!("« {name} » est en lecture seule : écriture refusée."));
            return;
        }
        if writes && s.conn.production && confirm_prod {
            reasons.insert(0, format!("« {} » est une connexion de PRODUCTION.", s.conn.name));
        }
        if reasons.is_empty() {
            let page = self.config.settings.page_size as u64;
            self.sessions[self.active].execute(list, page);
        } else {
            self.confirm = Some(Confirm { statements: list, reasons });
        }
    }

    // ── « Corriger avec l'IA » ──────────────────────────────────────────────

    fn ask_ai(&mut self, failed: Arc<crate::aifix::Failed>) {
        let Some(s) = self.sessions.get_mut(self.active) else { return };
        s.ask_ai(failed);
        self.show_log = true;
        self.show_multi = false;
        self.side = Side::None;
    }

    /// Alt+Entrée: the failed statement under the cursor, else the last one if it is the last
    /// thing the log says.
    fn ask_ai_here(&mut self) {
        let Some(s) = self.sessions.get(self.active) else { return };
        let squash = |q: &str| q.split_whitespace().collect::<Vec<_>>().join(" ").trim_end_matches(';').trim_end().to_string();
        let here = s.editor.target().map(|(_, q)| squash(&q));
        let found = here.and_then(|h| s.log.iter().rev().filter_map(|l| l.failed.clone()).find(|f| squash(&f.sql) == h)).or_else(|| s.log.last().and_then(|l| l.failed.clone()));
        match found {
            Some(f) => self.ask_ai(f),
            None => self.info(crate::host::t("Aucune requête en échec à corriger.")),
        }
    }

    fn ai_action(&mut self, ctx: &egui::Context, a: crate::aifix::FixAction) {
        use crate::aifix::FixAction;
        let Some(s) = self.sessions.get_mut(self.active) else { return };
        let Some(fix) = s.ai.as_mut() else { return };
        match a {
            FixAction::Stop => fix.stop(),
            FixAction::Close => s.ai = None,
            FixAction::Copy => {
                if let Some(q) = &fix.proposed {
                    ctx.copy_text(q.clone());
                    self.info(crate::host::t("Requête corrigée copiée"));
                }
            }
            FixAction::Replace | FixAction::ReplaceRun => {
                let Some(new) = fix.proposed.clone() else { return };
                match crate::aifix::replace_statement(&s.editor.text, s.editor.cursor, &fix.failed.sql, &new) {
                    Some((range, text)) => {
                        fix.applied = true;
                        s.editor.replace_range(ctx, range, &text);
                        if a == FixAction::ReplaceRun {
                            // Its result in front once it comes; a new error brings the log back.
                            self.show_log = false;
                            self.run_list(vec![new]);
                        }
                    }
                    None => self.error(crate::host::t("La requête en échec n'est plus dans l'éditeur : copiez la correction.")),
                }
            }
        }
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        // A storage has its own keys; those that run SQL would act on a hidden session.
        if self.s3_active.is_some() || self.s3_dialog.is_some() {
            return;
        }
        // A cell being edited keeps its keys; the history's search takes Ctrl+Entrée.
        let focused = ctx.memory(|m| m.focused());
        if focused == Some(grid::edit_id()) {
            return;
        }
        if focused == Some(history_view::search_id()) && self.side == Side::History && ctx.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::Enter)) {
            self.history_run_selected(ctx);
            return;
        }
        let (explain, history, ask_ai) = ctx.input_mut(|i| (i.consume_key(Modifiers::CTRL | Modifiers::ALT, Key::E), i.consume_key(Modifiers::CTRL, Key::H), i.consume_key(Modifiers::ALT, Key::Enter)));
        let (multi, run, run_all, stop, refresh, zoom_in, zoom_out) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::CTRL | Modifiers::ALT, Key::Enter),
                i.consume_key(Modifiers::CTRL, Key::Enter),
                i.consume_key(Modifiers::CTRL | Modifiers::SHIFT, Key::Enter) || i.consume_key(Modifiers::NONE, Key::F9),
                self.sessions.get(self.active).is_some_and(|s| s.is_running()) && !self.sessions[self.active].editor.popup_open() && i.consume_key(Modifiers::NONE, Key::Escape),
                i.consume_key(Modifiers::NONE, Key::F5),
                i.consume_key(Modifiers::CTRL, Key::Plus) || i.consume_key(Modifiers::CTRL, Key::Equals),
                i.consume_key(Modifiers::CTRL, Key::Minus),
            )
        });
        if self.confirm.is_some() || self.conn_dialog.is_some() || self.job_setup.is_some() || self.diff.is_some() || self.multi_setup.is_some() || self.export.is_some() || self.export_job.is_some() || self.edits_dialog.is_some() {
            return;
        }
        if explain {
            self.explain_current(false);
        }
        if ask_ai {
            self.ask_ai_here();
        }
        if history {
            self.toggle_history();
        }
        if multi {
            self.open_multi(None);
        } else if run_all {
            self.request_run(true);
        } else if run {
            self.request_run(false);
        }
        if stop && let Some(s) = self.session() {
            s.control(Control::Stop);
        }
        if refresh && let Some(s) = self.session() {
            s.refresh_databases();
        }
        if zoom_in || zoom_out {
            let size = &mut self.config.settings.font_size;
            *size = (*size + if zoom_in { 1.0 } else { -1.0 }).clamp(10.0, 26.0);
            if !self.embedded {
                theme::apply_style(ctx, *size);
            }
        }
    }

    // ── Background results ──────────────────────────────────────────────────

    fn poll(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.vault_rx
            && let Ok(r) = rx.try_recv()
        {
            self.vault_rx = None;
            match r {
                Ok(v) => self.vault = Some(v),
                Err(e) => self.error(format!("Trousseau indisponible : {e}. Les mots de passe enregistrés ne peuvent pas être lus.")),
            }
            for id in std::mem::take(&mut self.waiting_vault) {
                self.open_connection(ctx, &id);
            }
            // BIODB_OPEN: a connection by name (tests, captures).
            if let Ok(name) = std::env::var("BIODB_OPEN")
                && let Some(id) = self.config.connections.iter().find(|c| c.name == name).map(|c| c.id.clone())
            {
                self.open_connection(ctx, &id);
            }
            // Reopen the last connection once secrets are readable.
            if self.sessions.is_empty()
                && let Some(id) = self.config.settings.last_connection.clone()
            {
                self.open_connection(ctx, &id);
            }
        }
        if let Some(rx) = &self.import_rx
            && let Ok(r) = rx.try_recv()
        {
            self.import_rx = None;
            match r {
                Ok((config, text)) => {
                    self.config.connections = config.connections;
                    self.save_config();
                    if !text.is_empty() {
                        self.info(text);
                    }
                }
                Err(e) => self.error(format!("Import IntelliJ : {e}")),
            }
        }
        for s in &mut self.sessions {
            s.poll();
        }
        for s in &mut self.s3 {
            for note in s.poll() {
                self.toast = Some((note, Instant::now()));
            }
        }
        if self.pending_run.is_some()
            && let Some(s) = self.sessions.get_mut(self.active)
            && s.state == State::Ready
        {
            let sql = self.pending_run.take().unwrap();
            s.editor.replace_all(ctx, sql);
            // BIODB_CURSOR=text: the cursor just inside that text, nothing run (captures).
            if let Ok(needle) = std::env::var("BIODB_CURSOR") {
                if needle == "$" {
                    self.test_cursor = Some((s.editor.text.len(), std::time::Instant::now()));
                } else if let Some(at) = s.editor.text.find(&needle) {
                    let at = at + needle.chars().next().map_or(0, char::len_utf8);
                    self.test_cursor = Some((at, std::time::Instant::now()));
                }
            } else if self.pending_multi.is_none() {
                self.request_run(true);
            }
        }
        if let Some((at, since)) = self.test_cursor
            && let Some(s) = self.sessions.get_mut(self.active)
        {
            s.editor.set_cursor(ctx, at);
            let t = since.elapsed().as_secs_f32();
            if t > 2.0 && std::env::var("BIODB_COMPLETE").is_ok() {
                s.editor.complete_now(&s.catalog);
            }
            if t > 4.0 {
                self.test_cursor = None;
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(50));
            }
        }
        self.test_steps(ctx);
        if let Some(job) = &mut self.job
            && job.done.is_none()
            && let Ok(r) = job.rx.try_recv()
        {
            job.done = Some(r);
            if job.kind == JobKind::Load
                && let Some(s) = self.sessions.get_mut(self.active)
            {
                s.refresh_databases();
            }
        }
        if self.job.as_ref().is_some_and(|j| j.done.is_none()) || self.sessions.iter().any(|s| s.is_running() || s.state == State::Connecting) {
            ctx.request_repaint_after(std::time::Duration::from_millis(120));
        }
    }

    // ── Layout ──────────────────────────────────────────────────────────────

    fn root(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        self.poll(&ctx);
        self.poll_multi();
        self.shortcuts(&ctx);
        ui.painter().rect_filled(ui.max_rect(), 0.0, theme::BG);
        Panel::top("toolbar").frame(Frame::new().fill(theme::PANEL).inner_margin(Margin::from(TOOLBAR_MARGIN))).exact_size(tabs::BAR_H).show_separator_line(false).show(ui, |ui| self.toolbar(ui));
        Panel::bottom("status").frame(Frame::new().fill(theme::PANEL).inner_margin(Margin::symmetric(12, 4))).exact_size(26.0).show_separator_line(false).show(ui, |ui| self.status_bar(ui));
        let tree = Panel::left("tree")
            .frame(Frame::new().fill(theme::PANEL).inner_margin(Margin::symmetric(8, 8)))
            .resizable(true)
            .default_size(self.config.settings.tree_width)
            .size_range(200.0..=600.0)
            .show_separator_line(true)
            .show(ui, |ui| self.tree(ui));
        self.config.settings.tree_width = tree.response.rect.width();
        egui::CentralPanel::default().frame(Frame::new().fill(theme::BG)).show(ui, |ui| self.workspace(ui));
        if self.pending_multi.is_some()
            && self.pending_run.is_none()
            && let Some(s) = self.sessions.get(self.active)
            && s.state == State::Ready
            && !s.catalog.databases.is_empty()
        {
            let f = self.pending_multi.take().unwrap();
            // `?filter`: only the window, filter typed (captures).
            if let Some(f) = f.strip_prefix('?') {
                self.open_multi(None);
                if let Some(m) = &mut self.multi_setup {
                    m.set_filter(f);
                }
            } else {
                self.auto_multi(&ctx, &f);
            }
        }
        if self.pending_diff.is_some()
            && let Some(s) = self.sessions.get(self.active)
            && s.state == State::Ready
            && !s.catalog.databases.is_empty()
        {
            let (a, b) = self.pending_diff.take().unwrap();
            let id = s.conn.id.clone();
            self.open_diff(id, a, String::new());
            if let Some(d) = &mut self.diff {
                d.target.db = b;
            }
            self.start_compare_pub(&ctx);
        }
        self.dialogs(&ctx);
        self.toast_view(&ctx);
    }

    fn toolbar(&mut self, ui: &mut Ui) {
        let bar = ui.max_rect().expand2(TOOLBAR_MARGIN);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let (r, _) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::hover());
            icons::paint(ui.painter(), Icon::Database, icons::square(pos2(r.center().x, bar.center().y), 17.0), theme::TEXT_DIM);
            ui.add_space(6.0);
            // Open sessions, as tabs.
            let mut strip = tabs::Strip::new(ui, bar);
            let mut activate = None;
            let mut close = None;
            for (i, s) in self.sessions.iter().enumerate() {
                let active = i == self.active && self.s3_active.is_none();
                let dot = match &s.state {
                    State::Ready if s.is_running() => theme::YELLOW,
                    State::Ready => theme::GREEN,
                    State::Connecting => theme::TEXT_DIM,
                    State::Failed(_) => theme::ERROR,
                };
                let (resp, shut) = strip.tab(ui, tabs::Tab { name: &s.conn.name, icon: icons::engine(s.conn.engine).0, color: connection_color(&s.conn), state: dot, active });
                if shut {
                    close = Some(i);
                } else if resp.clicked() {
                    activate = Some(i);
                }
                resp.on_hover_text(s.conn.summary());
            }
            if let Some(i) = activate {
                self.active = i;
                self.s3_active = None;
                self.grid = GridState::default();
            }
            if let Some(i) = close {
                self.close_session(i);
            }
            self.s3_tabs(ui, &mut strip);
            strip.end(ui);
            ui.spacing_mut().item_spacing.x = 4.0;
            // Everything on the right is about SQL.
            if self.s3_active.is_some() {
                return;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                let ready = self.sessions.get(self.active).is_some_and(|s| s.state == State::Ready);
                let running = self.sessions.get(self.active).is_some_and(|s| s.is_running());
                if icon_button(ui, Icon::History, "Historique des requêtes (Ctrl-H)", ready, None).clicked() {
                    self.toggle_history();
                }
                if icon_button(ui, Icon::Plan, "Expliquer le plan de la requête sous le curseur (Ctrl-Alt-E)", ready, None).clicked() {
                    self.explain_current(false);
                }
                if icon_button(ui, Icon::Layers, "Exécuter sur plusieurs bases (Ctrl-Alt-Entrée)", ready, None).clicked() {
                    self.open_multi(None);
                }
                if icon_button(ui, Icon::Diff, "Comparer des structures (schémas ou tables)", ready, None).clicked() {
                    let s = &self.sessions[self.active];
                    let (id, db) = (s.conn.id.clone(), s.catalog.current.clone().unwrap_or_default());
                    self.open_diff(id, db, String::new());
                }
                if icon_button(ui, Icon::Upload, "Charger un fichier SQL (.sql, .sql.zst, .sql.gz)", ready && self.job.is_none(), None).clicked() {
                    self.open_job_setup(JobKind::Load, None, false);
                }
                if icon_button(ui, Icon::Download, "Exporter une base (dump)", ready && self.job.is_none(), None).clicked() {
                    self.open_job_setup(JobKind::Dump, None, false);
                }
                ui.add_space(8.0);
                if icon_button(ui, Icon::Stop, "Arrêter (Échap)", running, Some(theme::ERROR)).clicked()
                    && let Some(s) = self.session()
                {
                    s.control(Control::Stop);
                }
                if icon_button(ui, Icon::PlayAll, "Exécuter tout le script, ou la sélection (Ctrl-Maj-Entrée, F9)", ready && !running, Some(theme::GREEN)).clicked() {
                    self.request_run(true);
                }
                if icon_button(ui, Icon::Play, "Exécuter la requête sous le curseur (Ctrl-Entrée)", ready && !running, Some(theme::GREEN)).clicked() {
                    self.request_run(false);
                }
                // The database statements run in.
                if let Some(s) = self.sessions.get_mut(self.active)
                    && s.state == State::Ready
                {
                    ui.add_space(8.0);
                    let current = s.catalog.current.clone().unwrap_or_else(|| "(aucune base)".into());
                    let names: Vec<String> = s.catalog.databases.iter().map(|d| d.name.clone()).collect();
                    let chosen = widgets::search_combo(ui, ("current-db", &s.conn.id), &current, &names, 240.0, Some((Icon::Database, theme::YELLOW)));
                    ui.add_space(6.0);
                    if let Some(db) = chosen {
                        s.use_database(&db);
                    }
                }
            });
        });
    }

    fn status_bar(&mut self, ui: &mut Ui) {
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 14.0;
            let small = |t: String, c: Color32| RichText::new(t).size(12.0).color(c);
            if let Some(s) = self.s3_active.and_then(|i| self.s3.get(i)) {
                let (text, color) = s.status();
                ui.label(small(text, color));
                if s.account.read_only {
                    ui.label(small("LECTURE SEULE".into(), theme::YELLOW));
                }
                if s.account.production {
                    widgets::badge(ui, "PRODUCTION", theme::PROD);
                }
                return;
            }
            match self.sessions.get(self.active) {
                None => {
                    ui.label(small("Aucune connexion ouverte".into(), theme::TEXT_DIM));
                }
                Some(s) => {
                    match &s.state {
                        State::Connecting => ui.label(small(format!("Connexion à {}…", s.conn.summary()), theme::TEXT_DIM)),
                        // The failure itself: in the tree and in Tenet's messages.
                        State::Failed(_) => ui.label(small(s.conn.summary(), theme::TEXT_DIM)),
                        State::Ready => ui.label(small(format!("{} · {}", s.conn.summary(), s.server.as_ref().map_or(String::new(), |sv| sv.version.clone())), theme::TEXT_DIM)),
                    };
                    if s.conn.read_only {
                        ui.label(small("LECTURE SEULE".into(), theme::YELLOW));
                    }
                    if s.conn.production {
                        widgets::badge(ui, "PRODUCTION", theme::PROD);
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if let Some(run) = &s.run {
                            ui.label(small(format!("en cours · {}", human_duration(run.started.elapsed())), theme::YELLOW));
                        } else if let Some(e) = s.last_elapsed {
                            ui.label(small(human_duration(e), theme::TEXT_DIM));
                        }
                        if let Some(r) = s.results.get(s.shown) {
                            ui.label(small(format!("{} lignes · {} colonnes", group_digits(r.cells.rows() as u64), r.columns.len()), theme::TEXT_DIM));
                        }
                        let line = s.editor.text[..s.editor.cursor.min(s.editor.text.len())].matches('\n').count() + 1;
                        ui.label(small(format!("ligne {line}"), theme::FAINT));
                    });
                }
            }
        });
    }

    // ── Tree ────────────────────────────────────────────────────────────────

    fn tree(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        ui.horizontal(|ui| {
            ui.label(RichText::new("Connexions").font(semibold(13.0)).color(theme::TEXT_DIM));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                if icon_button(ui, Icon::Import, "Importer les connexions d'IntelliJ", self.import_rx.is_none(), None).clicked() {
                    self.import_intellij(&ctx, false);
                }
                if icon_button(ui, Icon::Plus, "Nouvelle connexion", true, None).clicked() {
                    self.conn_dialog = Some(ConnDialog::new(Connection::new("Nouvelle connexion"), true));
                }
            });
        });
        let field = ui.add(egui::TextEdit::singleline(&mut self.tree_filter).desired_width(f32::INFINITY));
        if !field.has_focus() {
            ui.painter().rect_stroke(field.rect, 6.0, Stroke::new(1.0, theme::BORDER_STRONG), egui::StrokeKind::Inside);
        }
        if self.tree_filter.is_empty() {
            // Une loupe pour seule indication.
            let c = egui::pos2(field.rect.min.x + 14.0, field.rect.center().y);
            icons::paint(ui.painter(), Icon::Magnifier, icons::square(c, 13.0), theme::FAINT);
        }
        ui.add_space(4.0);
        let filter = self.tree_filter.trim().to_lowercase();
        let tree_filter = tenet_db::fuzzy::TreeFilter::parse(&filter);
        let filtering = !tree_filter.is_empty();
        let mut open = None;
        let mut edit = None;
        let mut delete = None;
        let mut insert: Option<String> = None;
        let mut run_select: Option<String> = None;
        let mut job_for: Option<(JobKind, String, bool)> = None;
        let mut diff_for: Option<(String, String, String)> = None;
        let mut structure: Option<(usize, table_editor::Action)> = None;
        let mut multi_for: Option<(String, String)> = None;
        let mut activate_session = None;
        let mut fold: Option<usize> = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            let mut row_icons = icons::Batch::default();
            // Grouped as in IntelliJ.
            let mut groups: Vec<String> = self.config.connections.iter().map(|c| c.group.clone()).collect();
            groups.sort();
            groups.dedup();
            for group in groups {
                if !group.is_empty() {
                    ui.add_space(4.0);
                    ui.label(RichText::new(group.to_uppercase()).size(10.5).color(theme::FAINT));
                }
                for c in self.config.connections.iter().filter(|c| c.group == group) {
                    let session = self.sessions.iter_mut().position(|s| s.conn.id == c.id);
                    let is_active = session == Some(self.active) && session.is_some() && self.s3_active.is_none();
                    let resp = tree_row(ui, &mut row_icons, 0, icons::engine(c.engine).0, &c.name, if session.is_some() { connection_color(c) } else { theme::mix(connection_color(c), theme::PANEL, 0.35) }, is_active, session.is_some(), c.production.then_some("PROD"), &[]);
                    let resp = resp.on_hover_text(format!("{}\n{}", c.summary(), c.engine.label()));
                    if resp.clicked() || resp.double_clicked() {
                        // Again on the active one: fold or unfold its schemas.
                        if is_active { fold = session } else { open = Some(c.id.clone()) }
                    }
                    resp.context_menu(|ui| {
                        if ui.button("Ouvrir").clicked() {
                            open = Some(c.id.clone());
                            ui.close();
                        }
                        if ui.button("Modifier…").clicked() {
                            edit = Some(c.id.clone());
                            ui.close();
                        }
                        if ui.button("Supprimer").clicked() {
                            delete = Some(c.id.clone());
                            ui.close();
                        }
                        if let Some(si) = session {
                            ui.separator();
                            if ui.button("Nouveau schéma…").clicked() {
                                structure = Some((si, table_editor::Action::Object(ObjectOp::CreateSchema { name: String::new(), charset: "utf8mb4".into(), collation: String::new() })));
                                ui.close();
                            }
                        }
                    });
                    let Some(si) = session else { continue };
                    let s = &mut self.sessions[si];
                    if let State::Failed(e) = &s.state {
                        ui.label(RichText::new(e).size(11.5).color(theme::ERROR));
                        continue;
                    }
                    if s.folded && !filtering {
                        continue;
                    }
                    let mut to_load = Vec::new();
                    let mut use_db = None;
                    let key = (filter.clone(), s.schema_epoch);
                    if s.filter_key != key {
                        s.filter_key = key;
                        s.filter_cache.clear();
                    }
                    for d in &s.catalog.databases {
                        // Filter: the schemas by name; after a dot, the tables of those schemas.
                        let Some(db_marks) = (if filtering { tree_filter.schema_marks(&d.name) } else { Some(Vec::new()) }) else { continue };
                        let mut db_hit = Some((0, db_marks));
                        let mut table_hits: Vec<(usize, SchemaTableMatch)> = Vec::new();
                        if filtering && tree_filter.table.is_some() {
                            match &d.tables {
                                None => to_load.push(d.name.clone()),
                                Some(tables) => {
                                    // Computed once per filter text and schema state.
                                    let hit = s.filter_cache.entry(d.name.clone()).or_insert_with(|| {
                                        let hits = tables.iter().enumerate().filter_map(|(i, t)| tree_filter.table_marks(&t.name).map(|m| (i, SchemaTableMatch { score: 0, schema: Vec::new(), table: m }))).collect();
                                        (None, hits)
                                    });
                                    table_hits = hit.1.clone();
                                    if table_hits.is_empty() {
                                        continue;
                                    }
                                }
                            }
                        }
                        // Filtering opens the schemas whose tables match.
                        let expanded = s.expanded.contains(&d.name) || (filtering && tree_filter.table.is_some());
                        let current = s.catalog.current.as_deref() == Some(&d.name);
                        let favorite = s.conn.schemas.iter().any(|f| f.eq_ignore_ascii_case(&d.name));
                        let count = match (d.tables.as_ref().map(|t| t.len()), favorite) {
                            (Some(n), true) => Some(format!("★ {n}")),
                            (Some(n), false) => Some(n.to_string()),
                            (None, true) => Some("★".to_string()),
                            (None, false) => None,
                        };
                        // Letters matched: from the schema alone, else from the best table's split.
                        let db_marks: Vec<usize> = db_hit.take().map(|(_, p)| p).unwrap_or_default();
                        let resp = tree_row(ui, &mut row_icons, 1, if expanded { Icon::ChevronDown } else { Icon::ChevronRight }, &d.name, if current { theme::YELLOW } else { theme::TEXT_DIM }, current, true, count.as_deref(), &db_marks);
                        if resp.clicked() {
                            if expanded {
                                s.expanded.remove(&d.name);
                            } else {
                                s.expanded.insert(d.name.clone());
                                to_load.push(d.name.clone());
                            }
                        }
                        if resp.double_clicked() {
                            use_db = Some(d.name.clone());
                        }
                        resp.context_menu(|ui| {
                            if ui.button("Exécuter sur plusieurs bases…").clicked() {
                                multi_for = Some((s.conn.id.clone(), d.name.clone()));
                                ui.close();
                            }
                            if ui.button("Comparer la structure…").clicked() {
                                diff_for = Some((s.conn.id.clone(), d.name.clone(), String::new()));
                                ui.close();
                            }
                            if ui.button("Exporter (dump)…").clicked() {
                                job_for = Some((JobKind::Dump, d.name.clone(), false));
                                ui.close();
                            }
                            if ui.button("Charger un script SQL…").clicked() {
                                job_for = Some((JobKind::Load, d.name.clone(), false));
                                ui.close();
                            }
                            if s.conn.ssh.is_some() && ui.button("Charger via SSH (mysql < fichier)…").clicked() {
                                job_for = Some((JobKind::Load, d.name.clone(), true));
                                ui.close();
                            }
                            ui.separator();
                            if ui.button("Nouvelle table…").clicked() {
                                structure = Some((si, table_editor::Action::NewTable { db: d.name.clone() }));
                                ui.close();
                            }
                            ui.menu_button("Structure du schéma", |ui| {
                                if ui.button("Jeu de caractères et collation…").clicked() {
                                    structure = Some((si, table_editor::Action::Object(ObjectOp::AlterSchema { name: d.name.clone(), charset: String::new(), collation: String::new() })));
                                    ui.close();
                                }
                                if ui.button("Renommer le schéma…").clicked() {
                                    structure = Some((si, table_editor::Action::Object(ObjectOp::RenameSchema { old: d.name.clone(), new: d.name.clone(), tables: Vec::new(), drop_old: false })));
                                    ui.close();
                                }
                                if ui.button("Supprimer le schéma…").clicked() {
                                    structure = Some((si, table_editor::Action::Object(ObjectOp::DropSchema { name: d.name.clone() })));
                                    ui.close();
                                }
                            });
                            if ui.button("Copier le DDL du schéma").clicked() {
                                structure = Some((si, table_editor::Action::Ddl { db: d.name.clone(), table: None, to_editor: false }));
                                ui.close();
                            }
                            if ui.button("Ouvrir le DDL du schéma dans l'éditeur").clicked() {
                                structure = Some((si, table_editor::Action::Ddl { db: d.name.clone(), table: None, to_editor: true }));
                                ui.close();
                            }
                            ui.separator();
                            if ui.button("Utiliser cette base (USE)").clicked() {
                                use_db = Some(d.name.clone());
                                ui.close();
                            }
                            if ui.button("Copier le nom").clicked() {
                                ui.ctx().copy_text(d.name.clone());
                                ui.close();
                            }
                        });
                        if !expanded {
                            continue;
                        }
                        let Some(tables) = &d.tables else {
                            ui.label(RichText::new("    chargement…").size(11.5).color(theme::FAINT));
                            continue;
                        };
                        // Filtering: the matching tables, best first; a schema matched by itself shows all.
                        let shown: Vec<(&tenet_db::catalog::Table, Vec<usize>)> = if filtering && tree_filter.table.is_some() {
                            table_hits.iter().map(|(i, m)| (&tables[*i], m.table.clone())).collect()
                        } else {
                            tables.iter().map(|t| (t, Vec::new())).collect()
                        };
                        for (t, marks) in shown {
                            let key = format!("{}\0{}", d.name, t.name);
                            let texp = s.expanded.contains(&key);
                            let rows = t.rows_estimate.map(|n| if n >= 1000 { format!("~{}", group_digits(n)) } else { n.to_string() });
                            let resp = tree_row(ui, &mut row_icons, 2, if t.is_view { Icon::View } else { Icon::Table }, &t.name, if t.is_view { theme::TEAL } else { theme::ACCENT }, false, true, rows.as_deref(), &marks);
                            if resp.clicked() {
                                if texp {
                                    s.expanded.remove(&key);
                                } else {
                                    s.expanded.insert(key.clone());
                                }
                            }
                            let qualified = || if current { quote_ident(&t.name) } else { format!("{}.{}", quote_ident(&d.name), quote_ident(&t.name)) };
                            if resp.double_clicked() {
                                run_select = Some(format!("SELECT * FROM {};", qualified()));
                            }
                            resp.context_menu(|ui| {
                                if ui.button("SELECT * FROM …").clicked() {
                                    run_select = Some(format!("SELECT * FROM {};", qualified()));
                                    ui.close();
                                }
                                if ui.button("Insérer le nom dans l'éditeur").clicked() {
                                    insert = Some(qualified());
                                    ui.close();
                                }
                                if !t.is_view && ui.button("Comparer la structure…").clicked() {
                                    diff_for = Some((s.conn.id.clone(), d.name.clone(), t.name.clone()));
                                    ui.close();
                                }
                                ui.separator();
                                let (db, tn) = (d.name.clone(), t.name.clone());
                                let edit = |focus| table_editor::Action::EditTable { db: db.clone(), table: tn.clone(), focus };
                                if !t.is_view {
                                    if ui.button("Modifier la structure…").clicked() {
                                        structure = Some((si, edit(table_editor::Focus::Table)));
                                        ui.close();
                                    }
                                    if ui.button("Ajouter une colonne…").clicked() {
                                        structure = Some((si, edit(table_editor::Focus::AddColumn(None))));
                                        ui.close();
                                    }
                                    if ui.button("Ajouter un index…").clicked() {
                                        structure = Some((si, edit(table_editor::Focus::AddIndex(None))));
                                        ui.close();
                                    }
                                    if ui.button("Ajouter une clé étrangère…").clicked() {
                                        structure = Some((si, edit(table_editor::Focus::AddForeignKey(None))));
                                        ui.close();
                                    }
                                }
                                ui.menu_button("Table", |ui| {
                                    if ui.button("Renommer ou déplacer…").clicked() {
                                        structure = Some((si, table_editor::Action::Object(ObjectOp::RenameTable { db: db.clone(), old: tn.clone(), new_db: db.clone(), new: tn.clone() })));
                                        ui.close();
                                    }
                                    if !t.is_view && ui.button("Dupliquer…").clicked() {
                                        structure = Some((si, table_editor::Action::Object(ObjectOp::CopyTable { db: db.clone(), table: tn.clone(), new: format!("{tn}_copie"), with_data: false })));
                                        ui.close();
                                    }
                                    if !t.is_view && ui.button("Vider (TRUNCATE)…").clicked() {
                                        structure = Some((si, table_editor::Action::Object(ObjectOp::TruncateTable { db: db.clone(), table: tn.clone() })));
                                        ui.close();
                                    }
                                    if ui.button(if t.is_view { "Supprimer la vue…" } else { "Supprimer la table…" }).clicked() {
                                        structure = Some((si, table_editor::Action::Object(ObjectOp::DropTable { db: db.clone(), table: tn.clone(), is_view: t.is_view })));
                                        ui.close();
                                    }
                                });
                                if ui.button("Copier le DDL").clicked() {
                                    structure = Some((si, table_editor::Action::Ddl { db: db.clone(), table: Some(tn.clone()), to_editor: false }));
                                    ui.close();
                                }
                                if ui.button("Ouvrir le DDL dans l'éditeur").clicked() {
                                    structure = Some((si, table_editor::Action::Ddl { db: db.clone(), table: Some(tn.clone()), to_editor: true }));
                                    ui.close();
                                }
                                if ui.button("SHOW CREATE TABLE").clicked() {
                                    run_select = Some(format!("SHOW CREATE TABLE {};", qualified()));
                                    ui.close();
                                }
                                if ui.button("Copier le nom").clicked() {
                                    ui.ctx().copy_text(t.name.clone());
                                    ui.close();
                                }
                            });
                            if texp {
                                for col in &t.columns {
                                    let detail = format!("{}{}", col.column_type, if col.nullable { "" } else { " ·" });
                                    let icon = if col.key == "PRI" { Icon::Key } else { Icon::Column };
                                    let color = if col.key == "PRI" { theme::YELLOW } else if col.key.is_empty() { theme::FAINT } else { theme::CYAN };
                                    let resp = tree_row(ui, &mut row_icons, 3, icon, &col.name, color, false, true, Some(&detail), &[]);
                                    let resp = if col.comment.is_empty() { resp } else { resp.on_hover_text(&col.comment) };
                                    if resp.double_clicked() {
                                        insert = Some(quote_ident(&col.name));
                                    }
                                    if !t.is_view {
                                        resp.context_menu(|ui| {
                                            let edit = |focus| table_editor::Action::EditTable { db: d.name.clone(), table: t.name.clone(), focus };
                                            if ui.button("Modifier ou renommer la colonne…").clicked() {
                                                structure = Some((si, edit(table_editor::Focus::Column(col.name.clone()))));
                                                ui.close();
                                            }
                                            if ui.button("Ajouter une colonne après…").clicked() {
                                                structure = Some((si, edit(table_editor::Focus::AddColumn(Some(col.name.clone())))));
                                                ui.close();
                                            }
                                            if ui.button("Créer un index sur cette colonne…").clicked() {
                                                structure = Some((si, edit(table_editor::Focus::AddIndex(Some(col.name.clone())))));
                                                ui.close();
                                            }
                                            if ui.button("Créer une clé étrangère…").clicked() {
                                                structure = Some((si, edit(table_editor::Focus::AddForeignKey(Some(col.name.clone())))));
                                                ui.close();
                                            }
                                            ui.separator();
                                            if ui.button("Supprimer la colonne…").clicked() {
                                                structure = Some((si, edit(table_editor::Focus::DropColumn(col.name.clone()))));
                                                ui.close();
                                            }
                                            if ui.button("Copier le nom").clicked() {
                                                ui.ctx().copy_text(col.name.clone());
                                                ui.close();
                                            }
                                        });
                                    }
                                }
                            }
                        }
                    }
                    for db in to_load {
                        s.load_tables(&db);
                    }
                    // A menu action on another connection's schema acts there.
                    if job_for.is_some() && activate_session.is_none() {
                        activate_session = Some(si);
                    }
                    if let Some(db) = use_db {
                        s.use_database(&db);
                    }
                }
            }
            self.s3_tree(ui, &mut row_icons, &filter);
            row_icons.paint(ui.painter());
        });
        if let Some(i) = fold
            && let Some(s) = self.sessions.get_mut(i)
        {
            s.folded = !s.folded;
        }
        if let Some(id) = open {
            self.open_connection(&ctx, &id);
        }
        if let Some(id) = edit {
            self.edit_connection(&id);
        }
        if let Some(i) = activate_session {
            self.s3_active = None;
            self.active = i;
        }
        if let Some(target) = multi_for {
            self.open_multi(Some(target));
        }
        if let Some((si, action)) = structure {
            self.structure_action(&ctx, si, action);
        }
        if let Some((id, db, table)) = diff_for {
            self.open_diff(id, db, table);
        }
        if let Some((kind, db, ssh)) = job_for {
            self.open_job_setup(kind, Some(db), ssh);
        }
        if let Some(id) = delete {
            if let Some(i) = self.sessions.iter().position(|s| s.conn.id == id) {
                self.close_session(i);
            }
            self.config.connections.retain(|c| c.id != id);
            self.save_config();
        }
        if let Some(s) = self.sessions.get_mut(self.active) {
            if let Some(t) = insert {
                s.editor.insert(&ctx, &t);
            }
            if let Some(sql) = run_select {
                let mut text = s.editor.text.trim_end().to_string();
                if !text.is_empty() {
                    text.push_str("\n\n");
                }
                text.push_str(&sql);
                s.editor.replace_all(&ctx, text);
                s.editor.cursor = s.editor.text.len();
                let page = self.config.settings.page_size as u64;
                s.execute(vec![sql.trim_end_matches(';').to_string()], page);
            }
        }
    }

    // ── Editor and results ──────────────────────────────────────────────────

    fn workspace(&mut self, ui: &mut Ui) {
        if let Some(s) = self.s3_active.and_then(|i| self.s3.get_mut(i)) {
            ui.push_id(("s3", s.account.id.clone()), |ui| s.show(ui));
            return;
        }
        let font_size = self.config.settings.font_size;
        let page_size = self.config.settings.page_size as u64;
        let Some(s) = self.sessions.get_mut(self.active) else {
            self.welcome(ui);
            return;
        };
        let production = s.conn.production;
        let mut run_clicked = false;
        let editor_panel = Panel::top("editor")
            .frame(Frame::new().fill(theme::BG))
            .resizable(true)
            .default_size(self.config.settings.editor_height)
            .size_range(100.0..=2000.0)
            .show_separator_line(false)
            .show(ui, |ui| {
                if production {
                    // Production: a red band along the editor, and its name.
                    let r = ui.max_rect();
                    ui.painter().rect_filled(egui::Rect::from_min_size(r.min, vec2(r.width(), 3.0)), 0.0, theme::ERROR);
                }
                let mut area = egui::ScrollArea::vertical().id_salt(("editor-scroll", &s.conn.id)).auto_shrink([false, false]);
                if std::mem::take(&mut s.editor.scroll_top) {
                    area = area.vertical_scroll_offset(0.0);
                }
                let scroll = area.show(ui, |ui| {
                    s.editor.show(ui, &s.catalog, font_size, s.schema_epoch, &s.marks);
                    if std::mem::take(&mut s.editor.run_request) {
                        run_clicked = true;
                    }
                    if let Some(db) = s.editor.want_db.take() {
                        s.load_tables(&db);
                    }
                    // Schemas named in the statement (`db.table`): their tables, for completion.
                    if s.editor.changed || s.editor.popup_open() {
                        for db in tenet_db::sql::complete::wanted_databases(&s.editor.text, s.editor.cursor, &s.catalog) {
                            s.load_tables(&db);
                        }
                    }
                });
                // Everything fits again (the text was cut): back to the top, no line hidden.
                if scroll.content_size.y <= scroll.inner_rect.height() + 0.5 && scroll.state.unclamped_offset().y > 0.0 {
                    s.editor.scroll_top = true;
                    ui.ctx().request_repaint();
                }
            });
        self.config.settings.editor_height = editor_panel.response.rect.height();
        if run_clicked {
            self.request_run(false);
        }
        let s = &mut self.sessions[self.active];
        let mut rerun = None;
        let mut count = false;
        // The results bar: result tabs, the log, then paging.
        Panel::top("result-tabs").frame(Frame::new().fill(theme::PANEL).inner_margin(Margin::symmetric(10, 6))).show_separator_line(false).show(ui, |ui| {
            // A line on top: the splitter, in the accent when dragged.
            let top = ui.max_rect().expand2(vec2(10.0, 6.0));
            ui.painter().line_segment([top.left_top(), top.right_top()], Stroke::new(1.0, theme::BORDER));
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                for i in 0..s.results.len() {
                    let r = &s.results[i];
                    if pill(ui, &format!("Résultat {}", i + 1), Some(&group_digits(r.cells.rows() as u64)), theme::ACCENT, self.side == Side::None && !self.show_log && !self.show_multi && s.shown == i).clicked() {
                        s.shown = i;
                        self.show_log = false;
                        self.show_multi = false;
                        self.side = Side::None;
                        self.grid = GridState::default();
                    }
                }
                let errors = s.log.last().is_some_and(|l| !l.ok);
                let log_color = if errors { theme::ERROR } else { theme::PURPLE };
                if pill(ui, "Journal", Some(&s.log.len().to_string()), log_color, self.side == Side::None && !self.show_multi && (self.show_log || s.results.is_empty())).clicked() {
                    self.show_log = true;
                    self.show_multi = false;
                    self.side = Side::None;
                }
                let log_shown = self.side == Side::None && !self.show_multi && (self.show_log || s.results.is_empty());
                if log_shown && !s.log.is_empty() && icon_button(ui, Icon::Trash, "Vider le journal", true, None).clicked() {
                    s.log.clear();
                    self.seen_log = (s.conn.id.clone(), 0);
                }
                let hist_count = if s.history_state == crate::session::HistoryState::Loading { "…".to_string() } else { s.history.len().to_string() };
                if pill(ui, "Historique", Some(&hist_count), theme::PURPLE, self.side == Side::History).on_hover_text("Ctrl-H").clicked() {
                    self.side = Side::History;
                    self.show_multi = false;
                    self.history_ui.focus = true;
                }
                if s.plan.is_some() && pill(ui, "Plan", None, theme::TEAL, self.side == Side::Plan).on_hover_text("Ctrl-Alt-E").clicked() {
                    self.side = Side::Plan;
                    self.show_multi = false;
                }
                if let Some(m) = &self.multi {
                    let (n, total, failed) = m.progress();
                    let color = if failed > 0 { theme::ERROR } else { theme::CYAN };
                    if pill(ui, "Plusieurs bases", Some(&format!("{n}/{total}")), color, self.show_multi).clicked() {
                        self.show_multi = true;
                        self.show_log = false;
                        self.side = Side::None;
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    if self.show_multi || self.side != Side::None {
                        return;
                    }
                    if let Some(run) = &s.run {
                        if run.paused {
                            if labeled_button(ui, Icon::PlayAll, "Tout charger", false).clicked() {
                                s.control(Control::All);
                            }
                            if labeled_button(ui, Icon::ChevronDown, "Charger la suite", false).clicked() {
                                s.control(Control::More);
                            }
                            ui.label(RichText::new("100 000 lignes sans LIMIT : pause").size(12.0).color(theme::YELLOW));
                        } else {
                            ui.spinner();
                            ui.label(RichText::new(human_duration(run.started.elapsed())).size(12.0).color(theme::YELLOW));
                        }
                        return;
                    }
                    if self.show_log {
                        return;
                    }
                    let Some(set) = s.results.get(s.shown) else { return };
                    let Some(q) = set.query.clone() else { return };
                    let rows = set.cells.rows() as u64;
                    // ▶ next page: a full page suggests more.
                    let has_next = rows >= q.count && q.count > 0;
                    if icon_button(ui, Icon::ChevronRight, "Page suivante", has_next, Some(theme::ACCENT)).clicked() {
                        let mut n = q.clone();
                        n.offset += q.count;
                        rerun = Some(n);
                    }
                    let range = if rows == 0 { "aucune ligne".to_string() } else { format!("{} – {}", group_digits(q.offset + 1), group_digits(q.offset + rows)) };
                    ui.label(RichText::new(range).font(medium(12.5)).color(theme::TEXT));
                    if icon_button(ui, Icon::ChevronLeft, "Page précédente", q.offset > 0, Some(theme::ACCENT)).clicked() {
                        let mut n = q.clone();
                        n.offset = q.offset.saturating_sub(q.count);
                        rerun = Some(n);
                    }
                    ui.add_space(10.0);
                    // LIMIT: the size of a page, editable.
                    let mut limit = q.count;
                    let resp = ui.add(egui::DragValue::new(&mut limit).range(1..=1_000_000).speed(10.0));
                    if (resp.lost_focus() || resp.drag_stopped()) && limit != q.count {
                        let mut n = q.clone();
                        n.count = limit;
                        n.offset = 0;
                        rerun = Some(n);
                    }
                    ui.label(RichText::new("LIMIT").font(FontId::monospace(11.5)).color(theme::PURPLE));
                    ui.add_space(10.0);
                    match &set.total {
                        Some(Ok(n)) => {
                            ui.label(RichText::new(format!("{} au total", group_digits(*n))).size(12.5).color(theme::GREEN));
                        }
                        Some(Err(e)) if e == "…" => {
                            ui.spinner();
                        }
                        other => {
                            let tip = match other {
                                Some(Err(e)) => format!("Échec : {e}"),
                                _ => "Compter toutes les lignes (COUNT(*), sur une autre connexion)".into(),
                            };
                            if pill(ui, "Compter", None, theme::GREEN, false).on_hover_text(tip).clicked() {
                                count = true;
                            }
                        }
                    }
                    if let Some((c, desc)) = q.sort {
                        ui.add_space(10.0);
                        if icon_button(ui, Icon::Cross, "Retirer le tri", true, None).clicked() {
                            let mut n = q.clone();
                            n.sort = None;
                            n.offset = 0;
                            rerun = Some(n);
                        }
                        let name = set.columns.get(c).map(|c| c.name.clone()).unwrap_or_default();
                        ui.label(RichText::new(format!("tri : {name} {}", if desc { "▼" } else { "▲" })).size(12.5).color(theme::ACCENT));
                    }
                });
            });
        });
        if count {
            s.count_rows();
        }
        // The run on several bases, in place of the session's results.
        if self.show_multi && self.multi.is_some() {
            egui::CentralPanel::default().frame(Frame::new().fill(theme::BG)).show(ui, |ui| self.multi_view(ui, font_size));
            return;
        }
        match self.side {
            Side::History => {
                egui::CentralPanel::default().frame(Frame::new().fill(theme::BG)).show(ui, |ui| self.history_view(ui));
                return;
            }
            Side::Plan => {
                egui::CentralPanel::default().frame(Frame::new().fill(theme::BG)).show(ui, |ui| self.plan_view(ui));
                return;
            }
            Side::None => {}
        }
        let mut sort = None;
        let mut grid_action = None;
        let mut log_action = None;
        let refusal = s.conn.read_only.then_some("connexion en lecture seule");
        egui::CentralPanel::default().frame(Frame::new().fill(theme::BG)).show(ui, |ui| {
            let show_log = self.show_log || s.results.is_empty();
            if show_log {
                log_action = log_view(ui, s, font_size);
            } else if let Some(set) = s.results.get_mut(s.shown) {
                if set.columns.is_empty() {
                    ui.label("Aucune colonne");
                } else {
                    match grid::show(ui, set, &mut self.grid, font_size, s.shown as u64, refusal, &mut self.config.settings.copy_format) {
                        Some(grid::GridAction::ServerSort(order)) => {
                            sort = set.query.clone().map(|mut q| {
                                q.sort = order;
                                q.offset = 0;
                                q
                            });
                        }
                        other => grid_action = other,
                    }
                }
            }
        });
        if let Some(q) = rerun.or(sort) {
            let _ = page_size;
            if s.results.get(s.shown).is_some_and(|r| r.has_edits()) {
                self.error("Des modifications de la grille ne sont pas appliquées : appliquez-les ou annulez-les d'abord.");
            } else {
                self.grid = GridState::default();
                s.rerun(q);
            }
        }
        match log_action {
            Some(LogAction::AskAi(failed)) => self.ask_ai(failed),
            Some(LogAction::Fix(a)) => self.ai_action(ui.ctx(), a),
            None => {}
        }
        match grid_action {
            Some(grid::GridAction::Export) => self.open_export(false),
            Some(grid::GridAction::PreviewEdits) => self.edits_action(true),
            Some(grid::GridAction::ApplyEdits) => self.edits_action(false),
            Some(grid::GridAction::Info(t)) => self.info(t),
            _ => {}
        }
        let s = &mut self.sessions[self.active];
        // A run that ends picks the tab: its error in the log, else its result.
        let now = (s.conn.id.clone(), s.log.len());
        if s.run.is_none() && self.seen_log != now {
            let first_look = self.seen_log.0 != now.0;
            self.seen_log = now;
            if !first_look {
                if s.log.last().is_some_and(|l| !l.ok) {
                    self.show_log = true;
                } else if !s.results.is_empty() {
                    self.show_log = false;
                    self.side = Side::None;
                    self.show_multi = false;
                }
            }
        } else if s.run.is_some() && !s.results.is_empty() {
            self.show_log = false;
        }
    }

    /// The welcome screen: on a dotted night, an aurora behind the name, then one card per
    /// connection, grouped as in IntelliJ, each group in its own colour.
    fn welcome(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let full = ui.max_rect();
        let pt = ui.painter().clone();
        pt.rect_filled(full, 0.0, theme::BG);
        let cx = full.center().x.round();
        // Dots, fading away from the centre.
        let mut open = None;
        let mut edit = None;
        let mut new_conn = false;
        let mut import = false;
        let mut new_s3 = false;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            let width = ui.available_width();
            let col_w = 300.0;
            let gap = 14.0;
            let cols = (((width - 80.0 + gap) / (col_w + gap)).floor() as usize).clamp(1, 4);
            let grid_w = cols as f32 * col_w + (cols - 1) as f32 * gap;
            let left = (ui.max_rect().center().x - grid_w / 2.0).round();
            let mut groups: Vec<String> = self.config.connections.iter().map(|c| c.group.clone()).collect();
            groups.sort();
            groups.dedup();
            let card_h = 92.0;
            let rows_h: f32 = groups.iter().map(|g| 34.0 + (self.config.connections.iter().filter(|c| &c.group == g).count().div_ceil(cols)) as f32 * (card_h + gap)).sum();
            let content_h = 250.0 + rows_h + 80.0;
            let (area, _) = ui.allocate_exact_size(vec2(width, content_h.max(ui.available_height())), Sense::hover());
            let pt = ui.painter().clone();
            let top = area.min.y + (area.height() - content_h).max(0.0) * 0.25 + 40.0;
            // Le titre, puis les actions : une seule principale.
            let title = pt.layout_no_wrap("Bases de données".to_string(), semibold(20.0), theme::TEXT);
            pt.galley(pos2((cx - title.size().x / 2.0).round(), top), title, theme::TEXT);
            pt.text(pos2(cx, top + 42.0), Align2::CENTER_CENTER, "MySQL, MariaDB et S3", FontId::proportional(13.0), theme::TEXT_DIM);
            let mut ay = top + 66.0;
            let row = egui::Rect::from_min_size(pos2(area.min.x, ay), vec2(width, 30.0));
            ui.scope_builder(egui::UiBuilder::new().max_rect(row).layout(Layout::left_to_right(Align::Center)), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let actions = [(Icon::Plus, "Nouvelle connexion"), (Icon::S3, "Nouveau stockage S3"), (Icon::Import, "Importer d'IntelliJ")];
                let total: f32 = actions.iter().map(|(_, l)| ui.painter().layout_no_wrap(l.to_string(), medium(13.0), theme::TEXT).size().x + 44.0).sum::<f32>() + 16.0;
                ui.add_space(((width - total) / 2.0).max(0.0).round());
                for (k, (icon, label)) in actions.into_iter().enumerate() {
                    if labeled_button(ui, icon, label, k == 0).clicked() {
                        match k {
                            0 => new_conn = true,
                            1 => new_s3 = true,
                            _ => import = true,
                        }
                    }
                }
            });
            ay += 30.0 + 40.0;
            // The cards.
            for group in &groups {
                let color = theme::stable(group);
                let label = if group.is_empty() { "SANS GROUPE".to_string() } else { group.to_uppercase() };
                pt.circle_filled(pos2(left + 5.0, ay + 8.0), 4.0, color);
                pt.text(pos2(left + 16.0, ay + 8.0), Align2::LEFT_CENTER, label, semibold(11.5), theme::mix(color, theme::TEXT_DIM, 0.35));
                ay += 26.0;
                let conns: Vec<&Connection> = self.config.connections.iter().filter(|c| &c.group == group).collect();
                for (k, c) in conns.iter().enumerate() {
                    let (row, col) = (k / cols, k % cols);
                    let r = egui::Rect::from_min_size(pos2(left + col as f32 * (col_w + gap), ay + row as f32 * (card_h + gap)), vec2(col_w, card_h));
                    let resp = ui.interact(r, egui::Id::unique(("welcome-card", &c.id)), Sense::click());
                    let h = ctx.animate_bool_with_time(resp.id, resp.hovered(), 0.12);
                    let tint = connection_color(c);
                    let r2 = r;
                    pt.rect(r2, 10.0, theme::mix(theme::RAISED, theme::HOVER, 0.5 * h), Stroke::new(1.0, theme::mix(theme::BORDER, theme::BORDER_STRONG, h)), egui::StrokeKind::Inside);
                    // Tile in the connection's colour.
                    let tile = egui::Rect::from_min_size(pos2(r2.min.x + 14.0, r2.min.y + 16.0), vec2(40.0, 40.0));
                    pt.rect_filled(tile, 7.0, tint.gamma_multiply(0.16));
                    icons::paint(&pt, icons::engine(c.engine).0, icons::square(tile.center(), 24.0), tint);
                    let tx = tile.max.x + 12.0;
                    widgets::text_clipped(&pt, egui::Rect::from_min_max(r2.min, pos2(r2.max.x - 10.0, r2.max.y)), pos2(tx, r2.min.y + 24.0), Align2::LEFT_CENTER, &c.name, semibold(14.0), theme::TEXT);
                    let host = match &c.ssh {
                        Some(s) => format!("{}@{} ⇢ {}", c.user, s.host, c.host),
                        None => format!("{}@{}:{}", c.user, c.host, c.port),
                    };
                    let mut job = egui::text::LayoutJob::simple_singleline(host, FontId::monospace(11.0), theme::TEXT_DIM);
                    job.wrap = egui::text::TextWrapping { max_width: r2.max.x - tx - 12.0, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
                    let g = pt.layout_job(job);
                    pt.galley(pos2(tx, r2.min.y + 44.0 - g.size().y / 2.0), g, theme::TEXT_DIM);
                    // Badges.
                    let mut bx = tx;
                    let by = r2.min.y + 68.0;
                    let mut badge = |text: &str, col: Color32| {
                        let g = pt.layout_no_wrap(text.to_string(), semibold(10.0), col);
                        let br = egui::Rect::from_min_size(pos2(bx, by - 9.0), vec2(g.size().x + 12.0, 18.0));
                        pt.rect(br, 9.0, col.gamma_multiply(0.14), Stroke::new(1.0, col.gamma_multiply(0.35)), egui::StrokeKind::Inside);
                        pt.galley(pos2(br.min.x + 6.0, br.center().y - g.size().y / 2.0), g, col);
                        bx = br.max.x + 6.0;
                    };
                    badge(c.engine.label(), icons::engine(c.engine).1);
                    if c.ssh.is_some() {
                        badge("SSH", theme::CYAN);
                    }
                    if c.production {
                        badge("PROD", theme::PROD);
                    }
                    if c.read_only {
                        badge("LECTURE", theme::YELLOW);
                    }
                    if c.password.is_none() {
                        badge("SANS MDP", theme::FAINT);
                    }
                    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(c.summary());
                    if resp.clicked() {
                        open = Some(c.id.clone());
                    }
                    resp.context_menu(|ui| {
                        if ui.button("Ouvrir").clicked() {
                            open = Some(c.id.clone());
                            ui.close();
                        }
                        if ui.button("Modifier…").clicked() {
                            edit = Some(c.id.clone());
                            ui.close();
                        }
                    });
                }
                ay += conns.len().div_ceil(cols) as f32 * (card_h + gap) + 8.0;
            }
            // Keys.
            ay += 16.0;
            let mut job = egui::text::LayoutJob::default();
            for (i, (k, what)) in [("Ctrl-Entrée", "exécuter"), ("Ctrl-Espace", "compléter"), ("F5", "rafraîchir"), ("Ctrl-+/−", "taille")].iter().enumerate() {
                if i > 0 {
                    job.append("   ·   ", 0.0, egui::text::TextFormat::simple(FontId::proportional(12.0), theme::ACCENT.gamma_multiply(0.6)));
                }
                job.append(k, 0.0, egui::text::TextFormat::simple(FontId::monospace(11.5), theme::TEXT_DIM));
                job.append(&format!(" {what}"), 0.0, egui::text::TextFormat::simple(FontId::proportional(12.0), theme::FAINT));
            }
            let g = pt.layout_job(job);
            pt.galley(pos2((cx - g.size().x / 2.0).round(), ay), g, theme::FAINT);
        });
        if let Some(id) = open {
            self.open_connection(&ctx, &id);
        }
        if let Some(id) = edit {
            self.edit_connection(&id);
        }
        if new_conn {
            self.conn_dialog = Some(ConnDialog::new(Connection::new("Nouvelle connexion"), true));
        }
        if import {
            self.import_intellij(&ctx, false);
        }
        if new_s3 {
            self.new_s3();
        }
    }

    fn edit_connection(&mut self, id: &str) {
        if let Some(c) = self.config.connection(id).cloned() {
            self.conn_dialog = Some(ConnDialog::new(c, false));
        }
    }

    // ── Dialogs ─────────────────────────────────────────────────────────────

    fn dialogs(&mut self, ctx: &egui::Context) {
        self.confirm_dialog(ctx);
        self.connection_dialog(ctx);
        self.s3_account_dialog(ctx);
        self.job_setup_dialog(ctx);
        self.job_dialog(ctx);
        self.diff_dialog(ctx);
        // BIODB_STRUCTURE=db.table[:column|:+column|:-column|:index|:fk] or db:new (tests).
        if !self.structure.tested
            && let Ok(spec) = std::env::var("BIODB_STRUCTURE")
            && self.sessions.get(self.active).is_some_and(|s| s.state == State::Ready)
        {
            self.structure.tested = true;
            let (target, focus) = spec.split_once(':').unwrap_or((&spec, ""));
            let (db, table) = target.split_once('.').unwrap_or((target, ""));
            let action = if focus == "new" {
                table_editor::Action::NewTable { db: db.into() }
            } else {
                let focus = match focus {
                    "" => table_editor::Focus::Table,
                    "index" => table_editor::Focus::AddIndex(None),
                    "fk" => table_editor::Focus::AddForeignKey(None),
                    f if f.starts_with('+') => table_editor::Focus::AddColumn(Some(f[1..].into())),
                    f if f.starts_with('-') => table_editor::Focus::DropColumn(f[1..].into()),
                    f => table_editor::Focus::Column(f.into()),
                };
                table_editor::Action::EditTable { db: db.into(), table: table.into(), focus }
            };
            self.structure_action(ctx, self.active, action);
        }
        self.structure_dialogs(ctx);
        self.multi_setup_dialog(ctx);
        self.export_dialog(ctx);
        self.export_job_dialog(ctx);
        self.edits_dialog(ctx);
    }

    /// The storages open, after the databases' tabs.
    fn s3_tabs(&mut self, ui: &mut Ui, strip: &mut tabs::Strip) {
        let (mut activate, mut close) = (None, None);
        for (i, s) in self.s3.iter().enumerate() {
            let active = self.s3_active == Some(i);
            let state = if s.error.is_some() { theme::ERROR } else if s.connecting() { theme::TEXT_DIM } else if s.busy() { theme::YELLOW } else { theme::GREEN };
            let (resp, shut) = strip.tab(ui, tabs::Tab { name: &s.account.name, icon: Icon::S3, color: storage_color(&s.account), state, active });
            if shut {
                close = Some(i);
            } else if resp.clicked() {
                activate = Some(i);
            }
            resp.on_hover_text(if s.busy() { format!("{} — fermer arrête les transferts en cours", s.account.summary()) } else { s.account.summary() });
        }
        if activate.is_some() {
            self.s3_active = activate;
        }
        if let Some(i) = close {
            self.close_s3(i);
        }
    }

    fn toggle_history(&mut self) {
        if self.sessions.get(self.active).is_none() {
            return;
        }
        if self.side == Side::History {
            self.side = Side::None;
        } else {
            self.side = Side::History;
            self.show_multi = false;
            self.history_ui.focus = true;
        }
    }

    /// The steps asked by the environment, once the first result is in (captures).
    fn test_steps(&mut self, ctx: &egui::Context) {
        let Some(t) = &self.pending_test else { return };
        let Some(s) = self.sessions.get_mut(self.active) else { return };
        if t.history && s.state == State::Ready && t.grid_filter.is_none() && t.grid_sort.is_none() && !t.export && t.explain.is_none() && t.edit.is_none() {
            if s.history_state == crate::session::HistoryState::Ready {
                self.pending_test = None;
                self.side = Side::History;
                self.history_ui.focus = true;
                if let Ok(q) = std::env::var("BIODB_HISTORY") && q != "1" {
                    self.history_ui.query = q;
                }
            }
            return;
        }
        if let Some(analyze) = t.explain
            && s.state == State::Ready
            && self.pending_run.is_none()
            && !s.is_running()
        {
            self.pending_test = None;
            self.analyze_ok = analyze;
            self.explain_current(analyze);
            return;
        }
        let Some(set) = s.results.get_mut(s.shown).filter(|r| r.done && !matches!(r.editable, crate::edit::Editable::Checking)) else { return };
        if s.run.is_some() {
            return;
        }
        let t = self.pending_test.take().unwrap();
        if let Some(f) = t.grid_filter {
            set.view.text = f;
        }
        if let Some(sort) = t.grid_sort {
            let (c, desc) = sort.split_once(':').map_or((sort.as_str(), false), |(c, d)| (c, d == "desc"));
            if let Some(i) = set.columns.iter().position(|col| col.name == c) {
                set.view.sort = Some((i, desc));
            }
        }
        set.view.changed();
        if let Some(e) = t.edit {
            let parts: Vec<&str> = e.splitn(3, ',').collect();
            if let [r, c, v] = parts.as_slice()
                && let (Ok(r), Some(c)) = (r.parse::<usize>(), set.columns.iter().position(|col| col.name == *c))
            {
                let rows = set.cells.rows();
                let edits = set.edits.get_or_insert_with(|| crate::edit::Edits::new(rows));
                edits.set(&set.cells, r, c, if *v == "NULL" { None } else { Some(v.to_string()) });
                self.grid.selected = Some((r, c));
            }
            self.edits_action(std::env::var_os("BIODB_EDIT_APPLY").is_none());
        }
        if t.export {
            self.open_export(false);
        }
        if t.history {
            self.side = Side::History;
        }
        let _ = ctx;
    }

    fn confirm_dialog(&mut self, ctx: &egui::Context) {
        let Some(c) = &self.confirm else { return };
        let mut decision = None;
        egui::Modal::new(egui::Id::unique("confirm")).frame(dialog_frame()).show(ctx, |ui| {
            ui.set_width(560.0);
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::hover());
                icons::paint(ui.painter(), Icon::Warning, r, theme::YELLOW);
                ui.label(RichText::new("Confirmer l'exécution").font(semibold(17.0)));
            });
            ui.add_space(8.0);
            for r in &c.reasons {
                ui.label(RichText::new(format!("• {r}")).color(theme::YELLOW));
            }
            ui.add_space(8.0);
            egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                for st in c.statements.iter().take(20) {
                    let shown: String = st.chars().take(600).collect();
                    ui.label(RichText::new(shown).font(FontId::new(12.5, FontFamily::Monospace)).color(theme::TEXT_DIM));
                    ui.add_space(4.0);
                }
                if c.statements.len() > 20 {
                    ui.label(RichText::new(format!("… et {} autres", c.statements.len() - 20)).color(theme::FAINT));
                }
            });
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if labeled_button(ui, Icon::Play, "Exécuter", true).clicked() || ui.input(|i| i.modifiers.ctrl && i.key_pressed(Key::Enter)) {
                        decision = Some(true);
                    }
                    if labeled_button(ui, Icon::Cross, "Annuler", false).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                        decision = Some(false);
                    }
                });
            });
        });
        if let Some(go) = decision {
            let c = self.confirm.take().unwrap();
            if go {
                let page = self.config.settings.page_size as u64;
                if let Some(s) = self.session() {
                    s.execute(c.statements, page);
                }
            }
        }
    }

    fn connection_dialog(&mut self, ctx: &egui::Context) {
        let Some(d) = &mut self.conn_dialog else { return };
        let mut action = None;
        let mut action_test = false;
        let mut to_s3 = false;
        if d.testing.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        egui::Modal::new(egui::Id::unique("conn-dialog")).frame(dialog_frame()).show(ctx, |ui| {
            ui.set_width(560.0);
            ui.label(RichText::new(if d.is_new { "Nouvelle connexion" } else { "Modifier la connexion" }).font(semibold(17.0)));
            ui.add_space(10.0);
            let c = &mut d.draft;
            egui::Grid::new("conn-grid").num_columns(2).spacing(vec2(12.0, 8.0)).show(ui, |ui| {
                field_label(ui, "Nom");
                ui.add(egui::TextEdit::singleline(&mut c.name).desired_width(380.0));
                ui.end_row();
                field_label(ui, "Groupe");
                ui.add(egui::TextEdit::singleline(&mut c.group).desired_width(380.0));
                ui.end_row();
                field_label(ui, "Moteur");
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut c.engine, Engine::Mysql, "MySQL");
                    ui.selectable_value(&mut c.engine, Engine::Mariadb, "MariaDB");
                    if d.is_new && ui.selectable_label(false, "S3").clicked() {
                        to_s3 = true;
                    }
                });
                ui.end_row();
                field_label(ui, "Hôte et port");
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut c.host).desired_width(290.0));
                    ui.add(egui::DragValue::new(&mut c.port).range(1..=65535));
                });
                ui.end_row();
                field_label(ui, "Utilisateur");
                ui.add(egui::TextEdit::singleline(&mut c.user).desired_width(380.0));
                ui.end_row();
                field_label(ui, "Mot de passe");
                let hint = if c.password.as_ref().is_some_and(|p| !p.is_empty()) { "enregistré (chiffré) — laisser vide pour garder" } else { "" };
                ui.add(egui::TextEdit::singleline(&mut d.password).password(true).hint_text(hint).desired_width(380.0));
                ui.end_row();
                field_label(ui, "Base par défaut");
                let mut db = c.database.clone().unwrap_or_default();
                if ui.add(egui::TextEdit::singleline(&mut db).desired_width(380.0)).changed() {
                    c.database = Some(db.trim().to_string()).filter(|s| !s.is_empty());
                }
                ui.end_row();
                field_label(ui, "TLS");
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut c.tls, Tls::Off, "Non");
                    ui.selectable_value(&mut c.tls, Tls::Required, "Requis");
                    ui.selectable_value(&mut c.tls, Tls::Unverified, "Sans vérification");
                });
                ui.end_row();
                field_label(ui, "Sécurité");
                ui.horizontal(|ui| {
                    crate::widgets::checkbox(ui, &mut c.read_only, "Lecture seule");
                    crate::widgets::checkbox(ui, &mut c.production, "Production (confirmer les écritures)");
                });
                ui.end_row();
                field_label(ui, "Tunnel SSH");
                crate::widgets::checkbox(ui, &mut d.use_ssh, "Passer par SSH");
                ui.end_row();
                if d.use_ssh {
                    let home = tenet_db::config::home_dir().to_string_lossy().into_owned();
                    let ssh = c.ssh.get_or_insert_with(|| Ssh { host: String::new(), port: 22, user: std::env::var("USER").or_else(|_| std::env::var("USERNAME")).unwrap_or_default(), auth: SshAuth::Key { path: format!("{home}/.ssh/id_ed25519"), passphrase: None }, label: String::new() });
                    field_label(ui, "Hôte SSH");
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut ssh.host).desired_width(290.0));
                        ui.add(egui::DragValue::new(&mut ssh.port).range(1..=65535));
                    });
                    ui.end_row();
                    field_label(ui, "Utilisateur SSH");
                    ui.add(egui::TextEdit::singleline(&mut ssh.user).desired_width(380.0));
                    ui.end_row();
                    field_label(ui, "Authentification");
                    ui.horizontal(|ui| {
                        let kind = match ssh.auth {
                            SshAuth::Key { .. } => 0,
                            SshAuth::Password { .. } => 1,
                            SshAuth::Agent => 2,
                        };
                        if ui.selectable_label(kind == 0, "Clé").clicked() && kind != 0 {
                            ssh.auth = SshAuth::Key { path: format!("{home}/.ssh/id_ed25519"), passphrase: None };
                        }
                        if ui.selectable_label(kind == 1, "Mot de passe").clicked() && kind != 1 {
                            ssh.auth = SshAuth::Password { password: None };
                        }
                        if ui.selectable_label(kind == 2, "Agent").clicked() && kind != 2 {
                            ssh.auth = SshAuth::Agent;
                        }
                    });
                    ui.end_row();
                    match &mut ssh.auth {
                        SshAuth::Key { path, passphrase } => {
                            field_label(ui, "Clé privée");
                            ui.add(egui::TextEdit::singleline(path).desired_width(380.0));
                            ui.end_row();
                            field_label(ui, "Phrase de passe");
                            let hint = if passphrase.is_some() { "enregistrée — laisser vide pour garder" } else { "aucune" };
                            ui.add(egui::TextEdit::singleline(&mut d.ssh_secret).password(true).hint_text(hint).desired_width(380.0));
                            ui.end_row();
                        }
                        SshAuth::Password { password } => {
                            field_label(ui, "Mot de passe SSH");
                            let hint = if password.is_some() { "enregistré — laisser vide pour garder" } else { "" };
                            ui.add(egui::TextEdit::singleline(&mut d.ssh_secret).password(true).hint_text(hint).desired_width(380.0));
                            ui.end_row();
                        }
                        SshAuth::Agent => {}
                    }
                } else {
                    c.ssh = None;
                }
            });
            if let Some(e) = &d.error {
                ui.add_space(6.0);
                ui.label(RichText::new(e).color(theme::ERROR));
            }
            // The test's outcome, in a coloured strip.
            if let Some(rx) = &d.testing
                && let Ok(r) = rx.try_recv()
            {
                d.tested = Some(r);
                d.testing = None;
            }
            if d.testing.is_some() || d.tested.is_some() {
                ui.add_space(10.0);
                let (color, icon, text) = match &d.tested {
                    _ if d.testing.is_some() => (theme::ACCENT, Icon::Reload, "Connexion en cours…".to_string()),
                    Some(Ok(t)) => (theme::GREEN, Icon::Check, t.clone()),
                    Some(Err(e)) => (theme::ERROR, Icon::Warning, e.clone()),
                    None => unreachable!(),
                };
                Frame::new().fill(color.gamma_multiply(0.10)).stroke(Stroke::new(1.0, color.gamma_multiply(0.4))).corner_radius(10).inner_margin(Margin::symmetric(12, 9)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        if d.testing.is_some() {
                            ui.spinner();
                        } else {
                            let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                            icons::paint(ui.painter(), icon, r, color);
                        }
                        ui.add(egui::Label::new(RichText::new(text).color(theme::TEXT)).wrap());
                    });
                });
            }
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                if ui.add_enabled_ui(d.testing.is_none(), |ui| labeled_button(ui, Icon::Plug, "Tester", false)).inner.clicked() {
                    action_test = true;
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if labeled_button(ui, Icon::Save, "Enregistrer", true).clicked() {
                        action = Some(true);
                    }
                    if labeled_button(ui, Icon::Cross, "Annuler", false).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                        action = Some(false);
                    }
                });
            });
        });
        if to_s3 {
            self.conn_dialog = None;
            self.new_s3();
            return;
        }
        if action_test {
            self.test_connection(ctx);
        }
        match action {
            Some(false) => self.conn_dialog = None,
            Some(true) => {
                let d = self.conn_dialog.as_mut().unwrap();
                let needs_vault = !d.password.is_empty() || !d.ssh_secret.is_empty();
                if needs_vault && self.vault.is_none() {
                    d.error = Some("Trousseau indisponible : impossible de chiffrer le mot de passe.".into());
                    return;
                }
                let mut c = d.draft.clone();
                if let Some(v) = &self.vault {
                    if !d.password.is_empty() {
                        c.password = Some(v.seal(&d.password));
                    }
                    if !d.ssh_secret.is_empty()
                        && let Some(ssh) = c.ssh.as_mut()
                    {
                        match &mut ssh.auth {
                            SshAuth::Key { passphrase, .. } => *passphrase = Some(v.seal(&d.ssh_secret)),
                            SshAuth::Password { password } => *password = Some(v.seal(&d.ssh_secret)),
                            SshAuth::Agent => {}
                        }
                    }
                }
                match self.config.connections.iter_mut().find(|x| x.id == c.id) {
                    Some(old) => {
                        let mut c = c.clone();
                        // Imported, then changed here: a later import must not undo it.
                        c.edited = c.edited || (!c.origin.is_empty() && *old != c);
                        *old = c;
                    }
                    None => self.config.connections.push(c.clone()),
                }
                self.conn_dialog = None;
                self.save_config();
                // An open session takes the new settings at once.
                if let Some(i) = self.sessions.iter().position(|s| s.conn.id == c.id) {
                    self.close_session(i);
                    self.open_connection(ctx, &c.id);
                }
            }
            None => {}
        }
    }

    /// Connects with what the dialog holds (typed secrets, else the saved ones) and reports.
    fn test_connection(&mut self, ctx: &egui::Context) {
        let Some(d) = &mut self.conn_dialog else { return };
        let mut c = d.draft.clone();
        if !d.use_ssh {
            c.ssh = None;
        }
        // A typed secret replaces the saved one, which may no longer be readable.
        if !d.password.is_empty() {
            c.password = None;
        }
        if !d.ssh_secret.is_empty() {
            match c.ssh.as_mut().map(|x| &mut x.auth) {
                Some(SshAuth::Password { password }) => *password = None,
                Some(SshAuth::Key { passphrase, .. }) => *passphrase = None,
                _ => {}
            }
        }
        let (mut password, mut secrets) = match crate::session::credentials(self.vault.as_ref(), &c) {
            Ok(x) => x,
            Err(e) => {
                d.tested = Some(Err(e));
                return;
            }
        };
        if !d.password.is_empty() {
            password = Some(d.password.clone());
        }
        if !d.ssh_secret.is_empty() {
            match c.ssh.as_ref().map(|x| &x.auth) {
                Some(SshAuth::Password { .. }) => secrets.password = Some(d.ssh_secret.clone()),
                Some(SshAuth::Key { .. }) => secrets.passphrase = Some(d.ssh_secret.clone()),
                _ => {}
            }
        }
        let (tx, rx) = channel();
        let repaint = ctx.clone();
        self.rt.spawn(async move {
            let started = Instant::now();
            let r = async {
                let server = tenet_db::db::Server::connect(&c, password, secrets).await?;
                let connected = started.elapsed();
                let dbs = server.databases().await?;
                Ok::<_, String>(format!(
                    "Connexion réussie en {}{} · {} · {} base(s) visibles",
                    human_duration(connected),
                    if c.ssh.is_some() { " (tunnel SSH compris)" } else { "" },
                    server.version,
                    dbs.len()
                ))
            }
            .await;
            let _ = tx.send(r);
            repaint.request_repaint();
        });
        d.tested = None;
        d.testing = Some(rx);
    }

    fn open_job_setup(&mut self, kind: JobKind, database: Option<String>, via_ssh: bool) {
        let Some(s) = self.sessions.get(self.active) else { return };
        let database = database.or_else(|| s.catalog.current.clone()).unwrap_or_default();
        let via_ssh = via_ssh && s.conn.ssh.is_some();
        let home = tenet_db::config::home_dir().to_string_lossy().into_owned();
        let path = match kind {
            JobKind::Dump => format!("{home}/{}-{}.sql.zst", if database.is_empty() { "dump" } else { &database }, today()),
            JobKind::Load => String::new(),
        };
        self.job_setup = Some(JobSetup { kind, database, path, compress: dump::Compress::Zstd(3), workers: self.config.settings.workers, drop: true, create_database: false, via_ssh });
    }

    fn job_setup_dialog(&mut self, ctx: &egui::Context) {
        let Some(j) = &mut self.job_setup else { return };
        let Some(s) = self.sessions.get(self.active) else {
            self.job_setup = None;
            return;
        };
        let mut action = None;
        egui::Modal::new(egui::Id::unique("job-setup")).frame(dialog_frame()).show(ctx, |ui| {
            ui.set_width(560.0);
            let title = match j.kind {
                JobKind::Dump => "Exporter une base",
                JobKind::Load => "Charger un fichier SQL",
            };
            ui.label(RichText::new(title).font(semibold(17.0)));
            ui.label(RichText::new(format!("sur {}", s.conn.name)).color(if s.conn.production { theme::PROD } else { theme::TEXT_DIM }));
            ui.add_space(10.0);
            egui::Grid::new("job-grid").num_columns(2).spacing(vec2(12.0, 8.0)).show(ui, |ui| {
                field_label(ui, "Base");
                let names: Vec<String> = s.catalog.databases.iter().map(|d| d.name.clone()).collect();
                if let Some(db) = widgets::search_combo(ui, "job-db", if j.database.is_empty() { "(choisir)" } else { &j.database }, &names, 380.0, Some((Icon::Database, theme::YELLOW))) {
                    j.database = db;
                }
                ui.end_row();
                field_label(ui, "Fichier");
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut j.path).desired_width(330.0));
                    if icon_button(ui, Icon::FolderOpen, "Choisir…", true, None).clicked() {
                        let picked = match j.kind {
                            JobKind::Dump => rfd::FileDialog::new().set_file_name(PathBuf::from(&j.path).file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default()).save_file(),
                            JobKind::Load => rfd::FileDialog::new().add_filter("SQL", &["sql", "gz", "zst"]).pick_file(),
                        };
                        if let Some(p) = picked {
                            j.path = p.display().to_string();
                        }
                    }
                });
                ui.end_row();
                if j.kind == JobKind::Dump {
                    field_label(ui, "Options");
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            let before = j.compress;
                            ui.radio_value(&mut j.compress, dump::Compress::Zstd(3), "zstd (recommandé)");
                            ui.radio_value(&mut j.compress, dump::Compress::Gzip(1), "gzip");
                            ui.radio_value(&mut j.compress, dump::Compress::None, "aucune");
                            // The file name follows the compression.
                            if before != j.compress {
                                let base = j.path.trim_end_matches(".zst").trim_end_matches(".gz").trim_end_matches(".sql").to_string();
                                j.path = format!("{base}{}", j.compress.extension());
                            }
                        });
                        crate::widgets::checkbox(ui, &mut j.drop, "DROP TABLE avant chaque CREATE");
                        crate::widgets::checkbox(ui, &mut j.create_database, "CREATE DATABASE + USE en tête");
                    });
                    ui.end_row();
                }
                if j.kind == JobKind::Load && s.conn.ssh.is_some() {
                    field_label(ui, "Méthode");
                    ui.vertical(|ui| {
                        ui.radio_value(&mut j.via_ssh, false, "Tenet, requêtes en parallèle");
                        ui.radio_value(&mut j.via_ssh, true, "Via SSH : mysql < fichier sur le serveur (le plus rapide)");
                    });
                    ui.end_row();
                }
                if !(j.kind == JobKind::Load && j.via_ssh) {
                    field_label(ui, "Connexions parallèles");
                    ui.add(egui::Slider::new(&mut j.workers, 1..=16));
                    ui.end_row();
                }
            });
            if j.kind == JobKind::Load && j.via_ssh {
                ui.add_space(6.0);
                let host = s.conn.ssh.as_ref().map(|x| x.host.clone()).unwrap_or_default();
                ui.label(RichText::new(format!("Le fichier est envoyé compressé à {host}, puis exécuté par mariadb/mysql de ce serveur. Une erreur arrête le chargement.")).size(12.0).color(theme::TEXT_DIM));
            }
            if j.kind == JobKind::Load && s.conn.production {
                ui.add_space(6.0);
                ui.label(RichText::new("Attention : connexion de production.").color(theme::ERROR));
            }
            ui.add_space(14.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let ok = !j.database.is_empty() && !j.path.trim().is_empty() && (j.kind == JobKind::Dump || std::path::Path::new(j.path.trim()).is_file());
                let label = if j.kind == JobKind::Dump { "Exporter" } else { "Charger" };
                if ui.add_enabled_ui(ok, |ui| labeled_button(ui, if j.kind == JobKind::Dump { Icon::Download } else { Icon::Upload }, label, true)).inner.clicked() {
                    action = Some(true);
                }
                if labeled_button(ui, Icon::Cross, "Annuler", false).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                    action = Some(false);
                }
            });
        });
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
                (format!("Export de {} → {}", j.database, j.path), Progress::Dump(p))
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
                (format!("Chargement SSH de {} dans {}", j.path, j.database), Progress::Load(p))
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
                (format!("Chargement de {} dans {}", j.path, j.database), Progress::Load(p))
            }
        };
        self.job = Some(Job { kind: j.kind, title, progress, cancel, rx, started: Instant::now(), done: None });
    }

    fn job_dialog(&mut self, ctx: &egui::Context) {
        let Some(job) = &self.job else { return };
        let mut close = false;
        egui::Modal::new(egui::Id::unique("job")).frame(dialog_frame()).show(ctx, |ui| {
            ui.set_width(560.0);
            ui.label(RichText::new(&job.title).font(semibold(15.0)));
            ui.add_space(10.0);
            let (fraction, line, current) = match &job.progress {
                Progress::Dump(p) => {
                    let total = p.tables_total.load(Ordering::Relaxed).max(1);
                    let done = p.tables_done.load(Ordering::Relaxed);
                    let rows = p.rows.load(Ordering::Relaxed);
                    let est = p.rows_estimate.load(Ordering::Relaxed).max(1);
                    let f = (rows as f32 / est as f32).min(0.99).max(done as f32 / total as f32);
                    (f, format!("{done}/{total} tables · {} lignes · {} SQL", group_digits(rows), human_bytes(p.bytes.load(Ordering::Relaxed))), p.current.lock().map(|c| c.join(", ")).unwrap_or_default())
                }
                Progress::Load(p) => {
                    let total = p.file_bytes.load(Ordering::Relaxed).max(1);
                    let read = p.read.load(Ordering::Relaxed);
                    (read as f32 / total as f32, format!("{} / {} lus · {} requêtes", human_bytes(read), human_bytes(total), group_digits(p.statements.load(Ordering::Relaxed))), p.current.lock().map(|c| c.clone()).unwrap_or_default())
                }
            };
            match &job.done {
                None => {
                    ui.add(egui::ProgressBar::new(fraction).desired_height(8.0).fill(theme::ACCENT));
                    ui.add_space(6.0);
                    ui.label(RichText::new(line).color(theme::TEXT_DIM));
                    let shown: String = current.chars().take(120).collect();
                    ui.label(RichText::new(shown).font(FontId::new(12.0, FontFamily::Monospace)).color(theme::FAINT));
                    ui.label(RichText::new(human_duration(job.started.elapsed())).size(12.0).color(theme::FAINT));
                    ui.add_space(10.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if labeled_button(ui, Icon::Stop, "Arrêter", false).clicked() {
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
                        ui.label(RichText::new(if r.is_ok() { "Terminé" } else { "Échec" }).font(semibold(14.0)).color(color));
                    });
                    ui.add_space(4.0);
                    ui.label(RichText::new(text).color(theme::TEXT));
                    ui.add_space(12.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if labeled_button(ui, Icon::Check, "Fermer", true).clicked() || ui.input(|i| i.key_pressed(Key::Enter) || i.key_pressed(Key::Escape)) {
                            close = true;
                        }
                    });
                }
            }
        });
        if close {
            self.job = None;
        }
    }

    fn toast_view(&mut self, ctx: &egui::Context) {
        let Some((toast, at)) = &self.toast else { return };
        let (text, color, life) = match toast {
            Toast::Info(t) => (t.clone(), theme::GREEN, 5.0),
            Toast::Error(t) => (t.clone(), theme::ERROR, 10.0),
        };
        if at.elapsed().as_secs_f32() > life {
            self.toast = None;
            return;
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(500));
        let screen = ctx.content_rect();
        let mut dismiss = false;
        egui::Area::new(egui::Id::unique("toast")).order(egui::Order::Tooltip).anchor(Align2::RIGHT_BOTTOM, vec2(-16.0, -40.0)).show(ctx, |ui| {
            Frame::popup(ui.style()).fill(theme::RAISED).stroke(Stroke::new(1.0, theme::mix(theme::BORDER, color, 0.5))).corner_radius(10).inner_margin(Margin::symmetric(14, 10)).show(ui, |ui| {
                ui.set_max_width((screen.width() * 0.5).min(560.0));
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
                    icons::paint(ui.painter(), if color == theme::ERROR { Icon::Warning } else { Icon::Check }, r, color);
                    ui.label(RichText::new(text).color(theme::TEXT));
                    if icon_button(ui, Icon::Cross, "Fermer", true, None).clicked() {
                        dismiss = true;
                    }
                });
            });
        });
        if dismiss {
            self.toast = None;
        }
    }
}

/// Around the toolbar's content; the tabs' background reaches the edges.
const TOOLBAR_MARGIN: egui::Vec2 = vec2(10.0, 4.0);

fn today() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) as i64;
    let z = secs / 86_400 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// One line of the tree: indent, icon, name, a dim detail on the right.
#[allow(clippy::too_many_arguments)]
fn tree_row(ui: &mut Ui, icons: &mut icons::Batch, depth: usize, icon: Icon, name: &str, icon_color: Color32, highlighted: bool, bright: bool, detail: Option<&str>, marks: &[usize]) -> egui::Response {
    let h = 24.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::click());
    // Scrolled out of view: its place is kept, nothing is laid out nor painted.
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    let painter = ui.painter();
    if highlighted {
        painter.rect_filled(rect, 6.0, theme::mix(theme::PANEL, theme::SELECTION, 0.8));
    } else if resp.hovered() {
        painter.rect_filled(rect, 6.0, theme::HOVER);
    }
    let x = rect.min.x + 6.0 + depth as f32 * 16.0;
    icons.add(painter, icon, icons::square(pos2(x + 8.0, rect.center().y), if depth == 0 { 16.0 } else { 14.0 }), icon_color);
    let font = if depth == 0 { medium(13.0) } else { FontId::proportional(13.0) };
    let color = if bright { theme::TEXT } else { theme::TEXT_DIM };
    let mut right = rect.max.x - 6.0;
    if let Some(d) = detail.filter(|_| depth == 0) {
        // At the root, the only detail is « PROD »: a badge.
        let g = painter.layout_no_wrap(d.to_string(), semibold(9.5), theme::PROD);
        let r = egui::Rect::from_min_max(pos2(right - g.size().x - 10.0, rect.center().y - 7.5), pos2(right, rect.center().y + 7.5));
        painter.rect(r, 7.5, theme::PROD.gamma_multiply(0.18), Stroke::new(1.0, theme::PROD.gamma_multiply(0.55)), egui::StrokeKind::Inside);
        painter.galley(r.center() - g.size() / 2.0, g, theme::PROD);
        right = r.min.x - 6.0;
    } else if let Some(d) = detail {
        let g = painter.layout_no_wrap(d.to_string(), FontId::monospace(11.0), theme::FAINT);
        right -= g.size().x;
        painter.galley(pos2(right, rect.center().y - g.size().y / 2.0), g, theme::FAINT);
        right -= 8.0;
    }
    let clip = egui::Rect::from_min_max(rect.min, pos2(right, rect.max.y));
    if marks.is_empty() {
        widgets::text_clipped(painter, clip, pos2(x + 22.0, rect.center().y), Align2::LEFT_CENTER, name, font, color);
    } else {
        // The letters the filter matched, in the accent colour and underlined.
        let mut job = egui::text::LayoutJob::default();
        for (i, ch) in name.char_indices() {
            let hit = marks.contains(&i);
            let mut f = egui::text::TextFormat::simple(font.clone(), if hit { theme::ACCENT } else { color });
            if hit {
                f.underline = Stroke::new(1.0, theme::ACCENT.gamma_multiply(0.6));
            }
            job.append(ch.encode_utf8(&mut [0; 4]), 0.0, f);
        }
        let g = painter.layout_job(job);
        widgets::galley_clipped(painter, clip, pos2(x + 22.0, rect.center().y - g.size().y / 2.0), g, color);
    }
    resp
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        // The first frame comes before the compositor has told the size and the scale of the
        // window: a whole page laid out and its glyphs rasterized for nothing. Only the background.
        if !std::mem::replace(&mut self.started, true) {
            ui.painter().rect_filled(ui.max_rect(), 0.0, theme::BG);
            ui.ctx().request_repaint();
            return;
        }
        self.root(ui);
    }

    /// Scrolling at native speed: trackpad deltas scaled up, and split in small steps so egui
    /// applies them at once (it smooths, with lag, any step over 8 points).
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        let trackpad = self.config.settings.trackpad_speed.max(0.1);
        let wheel = self.config.settings.wheel_speed.max(1.0);
        ctx.options_mut(|o| o.input_options.line_scroll_speed = wheel);
        let mut out = Vec::with_capacity(raw.events.len());
        for e in raw.events.drain(..) {
            match e {
                egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta, phase, source, modifiers } if phase == egui::TouchPhase::Move => {
                    let d = delta * trackpad;
                    let steps = (d.length() / 7.5).ceil().max(1.0) as usize;
                    for _ in 0..steps {
                        out.push(egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: d / steps as f32, phase, source, modifiers });
                    }
                }
                egui::Event::Ime(ref ime) => {
                    if ime_event_counts(&mut self.ime_composing, ime) {
                        out.push(e);
                    }
                }
                e => out.push(e),
            }
        }
        raw.events = out;
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.save_state();
    }
}

impl App {
    /// Dans une zone d'une autre fenêtre (Tenet) : toute l'interface, ses panneaux nommés
    /// dans cette zone (pas de collision avec ceux de l'hôte).
    pub fn show(&mut self, ui: &mut Ui) {
        self.started = true;
        ui.push_id("tenet-db", |ui| self.root(ui));
    }

    /// Les brouillons des éditeurs et les réglages de cette fenêtre, à la fermeture.
    pub fn save_state(&self) {
        for s in &self.sessions {
            s.save_scratch();
        }
        // Transfers do not outlive the window: stopped cleanly.
        if self.s3.iter().filter(|s| s.stop()).count() > 0 {
            tenet_db::s3_transfer::settle(std::time::Duration::from_secs(2));
        }
        // Only this window's settings: the connections are written when they change, and
        // another Tenet window may have changed them since this one read the file.
        let mut on_disk = Config::load(&self.config_path).unwrap_or_else(|_| self.config.clone());
        on_disk.settings = self.config.settings.clone();
        let _ = on_disk.save(&self.config_path);
    }
}

/// False for the empty preedit of an input method that is not composing. The compositor answers
/// each cursor area egui sends it with one, and egui sends the area again on any event: a frame
/// for ever, at the screen's rate, as long as a text field has the focus. An empty preedit only
/// counts when it ends a composition.
fn ime_event_counts(composing: &mut bool, event: &egui::ImeEvent) -> bool {
    match event {
        egui::ImeEvent::Preedit { text, .. } => {
            let idle = text.is_empty() && !*composing;
            *composing = !text.is_empty();
            !idle
        }
        egui::ImeEvent::Commit(_) => {
            *composing = false;
            true
        }
        _ => true,
    }
}

/// A rounded tab: its label, a count in a soft badge, the colour when chosen.
fn pill(ui: &mut Ui, label: &str, count: Option<&str>, color: Color32, active: bool) -> egui::Response {
    let font = medium(12.5);
    let g = ui.painter().layout_no_wrap(label.to_string(), font, theme::TEXT);
    let cg = count.map(|c| ui.painter().layout_no_wrap(c.to_string(), FontId::monospace(11.0), color));
    let w = 24.0 + g.size().x + cg.as_ref().map_or(0.0, |c| c.size().x + 16.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 28.0), Sense::click());
    let h = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.1);
    let painter = ui.painter();
    let fill = if active { color.gamma_multiply(0.16) } else { theme::HOVER.gamma_multiply(h) };
    let stroke = if active { Stroke::new(1.0, color.gamma_multiply(0.55)) } else { Stroke::NONE };
    painter.rect(rect, 14.0, fill, stroke, egui::StrokeKind::Inside);
    let text_color = if active { theme::TEXT } else { theme::mix(theme::TEXT_DIM, theme::TEXT, h) };
    painter.galley(pos2(rect.min.x + 12.0, rect.center().y - g.size().y / 2.0), g, text_color);
    if let Some(cg) = cg {
        let br = egui::Rect::from_min_size(pos2(rect.max.x - cg.size().x - 20.0, rect.center().y - 9.0), vec2(cg.size().x + 10.0, 18.0));
        painter.rect_filled(br, 9.0, color.gamma_multiply(if active { 0.25 } else { 0.12 }));
        painter.galley(pos2(br.min.x + 5.0, br.center().y - cg.size().y / 2.0), cg, color);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A colour per connection, always the same: from where it leads, not from its name, so that
/// renaming or moving it to another group keeps it.
fn connection_color(c: &Connection) -> Color32 {
    let to = match &c.sqlite {
        Some(f) => f.path.clone(),
        None => c.summary(),
    };
    theme::stable(&format!("{to}/{}", c.database.as_deref().unwrap_or_default()))
}

fn storage_color(a: &tenet_db::config::S3Account) -> Color32 {
    theme::stable(&format!("{}@{}", a.access_key, a.summary()))
}

/// What the log asks for: the AI on a failed statement, or what its card asks.
enum LogAction {
    AskAi(Arc<crate::aifix::Failed>),
    Fix(crate::aifix::FixAction),
}

/// The log, newest first; under a failed statement asked about, the AI's card.
fn log_view(ui: &mut Ui, s: &mut Session, font_size: f32) -> Option<LogAction> {
    use crate::host::t;
    let mut action = None;
    let ai_failed = s.ai.as_ref().map(|f| f.failed.clone());
    let ai_listed = ai_failed.as_ref().is_some_and(|a| s.log.iter().any(|l| l.failed.as_ref().is_some_and(|f| Arc::ptr_eq(f, a))));
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        ui.add_space(10.0);
        if s.log.is_empty() {
            ui.horizontal(|ui| {
                ui.add_space(16.0);
                ui.label(RichText::new("Ctrl-Entrée exécute la requête sous le curseur, Ctrl-Maj-Entrée tout le script.").color(theme::FAINT));
            });
        }
        // Its statement no longer in the log (cleared): the card on top.
        if !ai_listed && let Some(fix) = s.ai.as_mut() {
            action = crate::aifix::show(ui, fix, font_size).map(LogAction::Fix);
        }
        // Right click on a failed statement's texts: the AI, or copy.
        let menu = |resp: egui::Response, failed: &Arc<crate::aifix::Failed>, action: &mut Option<LogAction>| {
            resp.context_menu(|ui| {
                if ui.button(t("Corriger avec l'IA")).clicked() {
                    *action = Some(LogAction::AskAi(failed.clone()));
                    ui.close();
                }
                if ui.button(t("Copier l'erreur")).clicked() {
                    ui.ctx().copy_text(failed.error.clone());
                    ui.close();
                }
                if ui.button(t("Copier la requête")).clicked() {
                    ui.ctx().copy_text(failed.sql.clone());
                    ui.close();
                }
            });
        };
        for l in s.log.iter().rev().take(300) {
            let color = if l.ok { theme::GREEN } else { theme::ERROR };
            Frame::new().fill(color.gamma_multiply(0.05)).stroke(Stroke::new(1.0, color.gamma_multiply(0.2))).corner_radius(10).inner_margin(Margin::symmetric(12, 8)).outer_margin(Margin { left: 14, right: 14, top: 0, bottom: 6 }).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                    icons::paint(ui.painter(), if l.ok { Icon::Check } else { Icon::Warning }, r, color);
                    // « Corriger avec l'IA » on the right of a failed statement.
                    let asked = l.failed.as_ref().is_some_and(|f| ai_failed.as_ref().is_some_and(|a| Arc::ptr_eq(f, a)));
                    if let Some(failed) = l.failed.as_ref().filter(|_| !asked) {
                        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                            if labeled_button(ui, Icon::Sparkles, t("Corriger avec l'IA"), false).on_hover_text(t("La requête, l'erreur, la version du serveur et la structure des tables citées (jamais de données) partent à l'IA · Alt-Entrée")).clicked() {
                                action = Some(LogAction::AskAi(failed.clone()));
                            }
                            ui.with_layout(Layout::left_to_right(Align::Min), |ui| {
                                let r = ui.add(egui::Label::new(RichText::new(&l.text).color(theme::ERROR)).wrap().sense(Sense::click()));
                                menu(r, failed, &mut action);
                            });
                        });
                    } else {
                        let r = ui.add(egui::Label::new(RichText::new(&l.text).color(if l.ok { theme::TEXT } else { theme::ERROR })).wrap().sense(Sense::click()));
                        if let Some(failed) = &l.failed {
                            menu(r, failed, &mut action);
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.add_space(24.0);
                    let r = ui.add(egui::Label::new(RichText::new(&l.sql).font(FontId::monospace(12.0)).color(theme::TEXT_DIM)).truncate().sense(Sense::click()));
                    if let Some(failed) = &l.failed {
                        menu(r, failed, &mut action);
                    }
                });
            });
            if let Some(failed) = &l.failed {
                if ai_listed
                    && ai_failed.as_ref().is_some_and(|a| Arc::ptr_eq(failed, a))
                    && let Some(fix) = s.ai.as_mut()
                    && let Some(a) = crate::aifix::show(ui, fix, font_size)
                {
                    action = Some(LogAction::Fix(a));
                }
            }
        }
    });
    action
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The empty preedits of an idle input method are dropped; those of a composition are kept.
    #[test]
    fn idle_preedits_are_dropped() {
        let preedit = |text: &str| egui::ImeEvent::Preedit { text: text.to_owned(), active_range_chars: None };
        let mut composing = false;
        assert!(!ime_event_counts(&mut composing, &preedit("")));
        assert!(!ime_event_counts(&mut composing, &preedit("")));
        assert!(ime_event_counts(&mut composing, &preedit("ni")));
        assert!(composing);
        // The composition is cancelled: this empty preedit clears what the field shows.
        assert!(ime_event_counts(&mut composing, &preedit("")));
        assert!(!ime_event_counts(&mut composing, &preedit("")));
        assert!(ime_event_counts(&mut composing, &preedit("ni")));
        assert!(ime_event_counts(&mut composing, &egui::ImeEvent::Commit("你".to_owned())));
        assert!(!composing);
        assert!(!ime_event_counts(&mut composing, &preedit("")));
    }
}

#[cfg(test)]
mod bench {
    use super::*;

    /// Time of a whole frame of the window, without a screen: the pointer moving over it.
    /// `XDG_CONFIG_HOME=… [BIODB_OPEN=… BIODB_RUN=… BIODB_MULTI=… BIODB_BENCH_SCRIPT=3000] cargo test --release -p tenet-dbui bench_window -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn bench_window() {
        crate::tune_allocator();
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx);
        let size = vec2(1300.0, 860.0);
        let frame = |app: &mut App, n: usize, events: Vec<egui::Event>| {
            let mut input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)), events, time: Some(n as f64 / 120.0), focused: true, ..Default::default() };
            input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(2.0);
            eframe::App::raw_input_hook(app, &ctx, &mut input);
            let t = Instant::now();
            let mut out = ctx.run_ui(input, |ui| app.root(ui));
            let prims = ctx.tessellate(std::mem::take(&mut out.shapes), out.pixels_per_point);
            let d = t.elapsed();
            out.textures_delta.clear();
            (d, prims.len())
        };
        // Until the vault, the connection, the results and the run on several bases have settled.
        let wait = if std::env::var_os("BIODB_OPEN").is_some() { 400 } else { 60 };
        for n in 0..wait {
            frame(&mut app, n, Vec::new());
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        // A long script in the editor, scrolled to its middle.
        let mut scroll = Vec::new();
        if let Some(count) = std::env::var("BIODB_BENCH_SCRIPT").ok().and_then(|v| v.parse::<usize>().ok()) {
            let script: String = (0..count).map(|k| format!("UPDATE clients SET nom = 'client {k}', ca = ca + {k} WHERE id = {k};\n")).collect();
            app.sessions[0].editor.replace_all(&ctx, script);
            scroll = vec![egui::Event::PointerMoved(pos2(700.0, 200.0)), egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, -8000.0), modifiers: Default::default(), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Unknown }];
        }
        for n in 0..5 {
            frame(&mut app, wait + n, scroll.clone());
        }
        let mut times = Vec::new();
        // One draw call per primitive: as much as the time above once on a screen.
        let mut draws = 0;
        for n in 0..600 {
            let k = n as f32;
            let pos = pos2(100.0 + (k * 1.9) % 1100.0, 60.0 + (k * 1.3) % 760.0);
            let (time, primitives) = frame(&mut app, wait + 5 + n, vec![egui::Event::PointerMoved(pos)]);
            times.push(time);
            draws = draws.max(primitives);
        }
        times.sort();
        let total: std::time::Duration = times.iter().sum();
        eprintln!("frame fenêtre ({} session(s), multi {}) : médiane {:?}, p95 {:?}, max {:?}, moyenne {:?}, {draws} primitives", app.sessions.len(), app.multi.is_some(), times[300], times[570], times[599], total / 600);
    }
}
