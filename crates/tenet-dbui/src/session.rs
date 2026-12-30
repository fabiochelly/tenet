//! One open connection: its server, the editor's own connection, the schema seen so far, the
//! statement running and its results. Everything slow runs on the tokio runtime and comes back
//! as messages, read at each frame.

use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use mysql_async::Conn;
use mysql_async::prelude::Queryable;
use tokio::runtime::Handle;
use tokio::sync::{Mutex, mpsc};

use tenet_db::catalog::{Catalog, Table};
use tenet_db::config::{Connection, SshAuth};
use tenet_db::db::{self, Cells, ColumnInfo, Control, Event, Server};
use tenet_db::ssh::SshSecrets;
use tenet_db::sql::paging::{Paged, parse};
use tenet_db::vault::Vault;

use crate::editor::Editor;

enum Msg {
    Connected(Result<(Arc<Server>, Arc<Mutex<Conn>>, u32), String>),
    Databases(Result<Vec<String>, String>),
    Tables(String, Result<Vec<Table>, String>),
    Used(String, Result<(), String>),
    Count(u64, Result<u64, String>),
    History(Result<Vec<tenet_db::history::Entry>, String>),
    /// The key found (or not) for a result: (results epoch, result index, outcome).
    Key(u64, usize, Result<crate::edit::Target, String>),
    Plan(u64, Result<tenet_db::explain::Plan, String>),
    Applied(Result<String, String>),
    /// The structure for « Corriger avec l'IA »: (its epoch, outcome).
    AiSchema(u64, Result<crate::aifix::Schema, String>),
}

/// A SELECT the grid can sort and page: the statement split, and the page shown.
#[derive(Clone, Debug)]
pub struct PagedQuery {
    pub paged: Paged,
    /// (column position from 0, descending)
    pub sort: Option<(usize, bool)>,
    pub offset: u64,
    pub count: u64,
}

impl PagedQuery {
    pub fn sql(&self) -> String {
        let order = self.sort.map(|(c, desc)| format!("{} {}", c + 1, if desc { "DESC" } else { "ASC" }));
        self.paged.render(order.as_deref(), self.offset, self.count)
    }
}

/// A schema against the tree filter: the schema alone, and its tables (best first).
pub type FilterHit = (Option<(i32, Vec<usize>)>, Vec<(usize, tenet_db::fuzzy::SchemaTableMatch)>);

/// Rows a statement may stream before pausing, when no LIMIT bounds it.
const SAFETY_ROWS: usize = 100_000;

/// SQL to send, its paging, and the statement as typed (for the history; None for a new page).
type Planned = (String, Option<PagedQuery>, Option<String>);

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Connecting,
    Ready,
    Failed(String),
}

pub struct ResultSet {
    pub columns: Vec<ColumnInfo>,
    pub cells: Cells,
    pub done: bool,
    pub widths: Vec<f32>,
    /// Set when the result comes from a SELECT that can be sorted and paged.
    pub query: Option<PagedQuery>,
    /// COUNT(*) of the whole query, once asked for.
    pub total: Option<Result<u64, String>>,
    /// Sort and filters done here, without the server.
    pub view: crate::view::LocalView,
    pub editable: crate::edit::Editable,
    /// Changes not applied yet.
    pub edits: Option<crate::edit::Edits>,
}

impl ResultSet {
    pub fn new(columns: Vec<ColumnInfo>, cells: Cells, query: Option<PagedQuery>) -> Self {
        Self { columns, cells, done: false, widths: Vec::new(), query, total: None, view: Default::default(), editable: Default::default(), edits: None }
    }

    pub fn has_edits(&self) -> bool {
        self.edits.as_ref().is_some_and(|e| !e.is_empty(self.cells.rows()))
    }
}

/// The plan of a statement, asked for or shown.
pub struct PlanState {
    pub sql: String,
    pub analyze: bool,
    pub result: Option<Result<tenet_db::explain::Plan, String>>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum HistoryState {
    Loading,
    Ready,
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct LogLine {
    pub ok: bool,
    pub text: String,
    pub sql: String,
    /// A statement that failed: what « Corriger avec l'IA » sends.
    pub failed: Option<Arc<crate::aifix::Failed>>,
}

pub struct Run {
    control: mpsc::UnboundedSender<Control>,
    events: mpsc::UnboundedReceiver<Event>,
    pub started: Instant,
    pub sql: String,
    pub paused: bool,
    /// Statements of a script still to run after this one.
    queue: VecDeque<Planned>,
    paged: Option<PagedQuery>,
    pub stopping: bool,
    /// Its mark, and whether it failed.
    mark: Option<usize>,
    failed: bool,
    /// What the history will keep of it, once over.
    record: Option<tenet_db::history::Entry>,
}

pub struct Session {
    pub conn: Connection,
    pub state: State,
    pub server: Option<Arc<Server>>,
    editor_conn: Option<Arc<Mutex<Conn>>>,
    conn_id: u32,
    pub catalog: Catalog,
    loading: HashSet<String>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    pub run: Option<Run>,
    pub results: Vec<ResultSet>,
    /// The result set shown.
    pub shown: usize,
    pub log: Vec<LogLine>,
    /// The statements of the last run, for their ▶ in the editor's margin.
    pub marks: Vec<crate::editor::RunMark>,
    pub last_elapsed: Option<Duration>,
    pub editor: Editor,
    pub expanded: HashSet<String>,
    /// Its schemas hidden in the tree: a click on the active connection folds it.
    pub folded: bool,
    count_epoch: u64,
    /// Bumped whenever tables arrive.
    pub schema_epoch: u64,
    /// The tree filter's results per schema, for (filter, schema_epoch).
    pub filter_cache: std::collections::HashMap<String, FilterHit>,
    pub filter_key: (String, u64),
    pub history: Vec<tenet_db::history::Entry>,
    pub history_state: HistoryState,
    /// Bumped when `results` is replaced.
    results_epoch: u64,
    pub plan: Option<PlanState>,
    plan_epoch: u64,
    /// Changes being applied.
    pub applying: bool,
    /// « Corriger avec l'IA »: the card of the last failed statement asked about.
    pub ai: Option<crate::aifix::AiFix>,
    ai_epoch: u64,
    rt: Handle,
    ctx: egui::Context,
}

fn unseal(vault: Option<&Vault>, s: &Option<tenet_db::config::Sealed>) -> Result<Option<String>, String> {
    let Some(s) = s.as_ref().filter(|s| !s.is_empty()) else { return Ok(None) };
    vault.ok_or("trousseau indisponible : mot de passe enregistré illisible")?.unseal(s).map(Some)
}

/// The database password and the SSH secrets of `conn`, unsealed. A saved secret that cannot be
/// read is an error: going without it only gets "Access denied … using password: NO".
pub fn credentials(vault: Option<&Vault>, conn: &Connection) -> Result<(Option<String>, SshSecrets), String> {
    let password = unseal(vault, &conn.password)?;
    let secrets = match conn.ssh.as_ref().map(|s| &s.auth) {
        Some(SshAuth::Password { password }) => SshSecrets { password: unseal(vault, password)?, passphrase: None },
        Some(SshAuth::Key { passphrase, .. }) => SshSecrets { password: None, passphrase: unseal(vault, passphrase)? },
        _ => SshSecrets::default(),
    };
    Ok((password, secrets))
}

fn short(sql: &str) -> String {
    let one = sql.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > 120 { format!("{}…", one.chars().take(120).collect::<String>()) } else { one }
}

pub fn scratch_path(id: &str) -> std::path::PathBuf {
    tenet_db::config::config_dir().join("scratch").join(format!("{id}.sql"))
}

impl Session {
    pub fn open(conn: Connection, vault: Option<&Vault>, rt: Handle, ctx: egui::Context) -> Self {
        let (tx, rx) = channel();
        let text = std::fs::read_to_string(scratch_path(&conn.id)).unwrap_or_default();
        let mut s = Self {
            editor: Editor::new(&conn.id, text),
            conn,
            state: State::Connecting,
            server: None,
            editor_conn: None,
            conn_id: 0,
            catalog: Catalog::default(),
            loading: HashSet::new(),
            tx,
            rx,
            run: None,
            results: Vec::new(),
            shown: 0,
            log: Vec::new(),
            marks: Vec::new(),
            last_elapsed: None,
            expanded: HashSet::new(),
            folded: false,
            count_epoch: 0,
            schema_epoch: 0,
            filter_cache: Default::default(),
            filter_key: Default::default(),
            history: Vec::new(),
            history_state: HistoryState::Loading,
            results_epoch: 0,
            plan: None,
            plan_epoch: 0,
            applying: false,
            ai: None,
            ai_epoch: 0,
            rt,
            ctx,
        };
        s.connect(vault);
        s
    }

    pub fn connect(&mut self, vault: Option<&Vault>) {
        self.state = State::Connecting;
        let credentials = credentials(vault, &self.conn);
        let conn = self.conn.clone();
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        self.rt.spawn(async move {
            let r = async {
                let (password, secrets) = credentials?;
                let server = Arc::new(Server::connect(&conn, password, secrets).await?);
                let c = server.new_conn().await?;
                let id = c.id();
                Ok::<_, String>((server, Arc::new(Mutex::new(c)), id))
            }
            .await;
            let _ = tx.send(Msg::Connected(r));
            ctx.request_repaint();
        });
    }

    pub fn save_scratch(&self) {
        let path = scratch_path(&self.conn.id);
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, &self.editor.text);
    }

    fn spawn<F>(&self, f: F)
    where
        F: Future<Output = Msg> + Send + 'static,
    {
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        self.rt.spawn(async move {
            let _ = tx.send(f.await);
            ctx.request_repaint();
        });
    }

    pub fn refresh_databases(&mut self) {
        let Some(server) = self.server.clone() else { return };
        self.catalog.databases.iter_mut().for_each(|d| d.tables = None);
        self.loading.clear();
        self.spawn(async move { Msg::Databases(server.databases().await) });
    }

    /// After a structure change: the tables of `db` read again.
    pub fn reload_tables(&mut self, db: &str) {
        if let Some(d) = self.catalog.databases.iter_mut().find(|d| d.name == db) {
            d.tables = None;
        }
        self.loading.remove(db);
        self.load_tables(db);
    }

    pub fn load_tables(&mut self, db: &str) {
        if self.catalog.loaded(db) || !self.loading.insert(db.to_string()) {
            return;
        }
        let Some(server) = self.server.clone() else { return };
        let db = db.to_string();
        self.spawn(async move {
            let r = server.tables(&db).await;
            Msg::Tables(db, r)
        });
    }

    /// The editor's database (USE).
    pub fn use_database(&mut self, db: &str) {
        let Some(conn) = self.editor_conn.clone() else { return };
        let db = db.to_string();
        self.load_tables(&db);
        self.spawn(async move {
            let r = conn.lock().await.query_drop(format!("USE {}", tenet_db::sql::complete::quote_ident(&db))).await.map_err(|e| e.to_string());
            Msg::Used(db, r)
        });
    }

    pub fn is_running(&self) -> bool {
        self.run.is_some()
    }

    /// Runs statements one after the other; the first error stops the rest. A SELECT without
    /// LIMIT gets one of `page_size` rows; its result can then be sorted and paged.
    pub fn execute(&mut self, statements: Vec<String>, page_size: u64) {
        if self.run.is_some() || statements.is_empty() {
            return;
        }
        use crate::editor::{MarkStatus, RunMark};
        self.marks = statements.iter().map(|st| RunMark { text: st.trim().to_string(), status: MarkStatus::Queued }).collect();
        let mut queue: VecDeque<Planned> = statements
            .into_iter()
            .map(|st| match parse(&st) {
                Some(paged) => {
                    let (offset, count) = paged.limit.unwrap_or((0, page_size));
                    let q = PagedQuery { paged, sort: None, offset, count };
                    (q.sql(), Some(q), Some(st.trim().to_string()))
                }
                None => {
                    let typed = st.trim().to_string();
                    (st, None, Some(typed))
                }
            })
            .collect();
        self.results.clear();
        self.results_epoch += 1;
        self.shown = 0;
        let first = queue.pop_front().unwrap();
        self.start(first, queue, Some(0));
    }

    /// The same SELECT again, another page or another order.
    pub fn rerun(&mut self, q: PagedQuery) {
        if self.run.is_some() {
            return;
        }
        self.results.clear();
        self.results_epoch += 1;
        self.shown = 0;
        self.start((q.sql(), Some(q), None), VecDeque::new(), None);
    }

    /// COUNT(*) of the shown result's query, on a side connection.
    pub fn count_rows(&mut self) {
        let Some(set) = self.results.get_mut(self.shown) else { return };
        let Some(q) = &set.query else { return };
        let Some(server) = self.server.clone() else { return };
        set.total = Some(Err("…".into()));
        self.count_epoch += 1;
        let epoch = self.count_epoch;
        let sql = format!("SELECT COUNT(*) FROM ({}) AS tenet_count", q.paged.base);
        let db = self.catalog.current.clone();
        self.spawn(async move {
            let r = async {
                let mut c = server.pooled().await?;
                if let Some(db) = db {
                    c.query_drop(format!("USE {}", tenet_db::sql::complete::quote_ident(&db))).await.map_err(|e| e.to_string())?;
                }
                let n: Option<u64> = c.query_first(sql).await.map_err(|e| e.to_string())?;
                Ok(n.unwrap_or(0))
            }
            .await;
            Msg::Count(epoch, r)
        });
    }

    fn start(&mut self, (sql, paged, typed): Planned, queue: VecDeque<Planned>, mark: Option<usize>) {
        if let Some(m) = mark.and_then(|i| self.marks.get_mut(i)) {
            m.status = crate::editor::MarkStatus::Running;
        }
        let Some(conn) = self.editor_conn.clone() else { return };
        let (etx, erx) = mpsc::unbounded_channel();
        let (ctx_tx, crx) = mpsc::unbounded_channel();
        let ctx = self.ctx.clone();
        let limit = if paged.is_some() { 0 } else { SAFETY_ROWS };
        self.rt.spawn(db::run(conn, sql.clone(), limit, etx, crx, move || ctx.request_repaint()));
        let record = typed.map(|sql| tenet_db::history::Entry { sql, db: self.catalog.current.clone(), started_at: tenet_db::history::now_ms(), ..Default::default() });
        self.run = Some(Run { control: ctx_tx, events: erx, started: Instant::now(), sql, paused: false, queue, paged, stopping: false, mark, failed: false, record });
    }

    pub fn control(&mut self, c: Control) {
        let Some(run) = self.run.as_mut() else { return };
        let _ = run.control.send(c);
        run.paused = false;
        if c == Control::Stop {
            run.stopping = true;
            run.queue.clear();
            // Unblocks a statement the server is still computing.
            if let Some(server) = self.server.clone() {
                let id = self.conn_id;
                self.rt.spawn(async move {
                    let _ = server.kill_query(id).await;
                });
            }
        }
    }

    /// What a finished statement changes around it.
    fn after(&mut self, sql: &str) {
        let up = sql.trim_start().to_ascii_uppercase();
        // A USE in the editor changes the current database.
        if up.starts_with("USE ") {
            let db = tenet_db::sql::lexer::unquote(sql.trim()[4..].trim().trim_end_matches(';').trim()).into_owned();
            self.catalog.current = Some(db.clone());
            self.load_tables(&db);
        }
        // DDL changes the schema: reload what is loaded.
        if ["CREATE", "ALTER", "DROP", "RENAME", "TRUNCATE"].iter().any(|k| up.starts_with(k)) {
            for d in &mut self.catalog.databases {
                d.tables = None;
            }
            self.loading.clear();
            let dbs: Vec<String> = self.expanded.iter().cloned().chain(self.catalog.current.clone()).collect();
            for db in dbs {
                self.load_tables(&db);
            }
            if up.contains("DATABASE") || up.contains("SCHEMA") {
                self.refresh_databases();
            }
        }
    }

    /// Reads what arrived; returns true when something changed.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        while let Ok(msg) = self.rx.try_recv() {
            changed = true;
            match msg {
                Msg::Connected(Ok((server, conn, id))) => {
                    self.server = Some(server);
                    self.editor_conn = Some(conn);
                    self.conn_id = id;
                    self.state = State::Ready;
                    self.load_history();
                    self.catalog.current = self.conn.database.clone();
                    if let Some(db) = self.conn.database.clone() {
                        self.expanded.insert(db.clone());
                        self.load_tables(&db);
                    }
                    self.refresh_databases();
                }
                Msg::Connected(Err(e)) => {
                    crate::host::post(format!("{} : {e}", self.conn.name), true);
                    self.state = State::Failed(e);
                }
                Msg::Databases(Ok(names)) => {
                    self.catalog.set_databases(names);
                    let expanded: Vec<String> = self.expanded.iter().cloned().collect();
                    for db in expanded {
                        self.load_tables(&db);
                    }
                }
                Msg::Databases(Err(e)) => self.log.push(LogLine { failed: None, ok: false, text: e, sql: "SHOW DATABASES".into() }),
                Msg::Tables(db, r) => {
                    self.loading.remove(&db);
                    match r {
                        Ok(t) => {
                            self.catalog.set_tables(&db, t);
                            self.schema_epoch += 1;
                        }
                        Err(e) => self.log.push(LogLine { failed: None, ok: false, text: e, sql: format!("schéma de {db}") }),
                    }
                }
                Msg::Count(epoch, r) => {
                    if epoch == self.count_epoch
                        && let Some(set) = self.results.get_mut(self.shown)
                    {
                        set.total = Some(r);
                    }
                }
                Msg::History(r) => match r {
                    Ok(mut entries) => {
                        // Statements run while it loaded are already at the front.
                        self.history.append(&mut entries);
                        self.history_state = HistoryState::Ready;
                    }
                    Err(e) => self.history_state = HistoryState::Failed(e),
                },
                Msg::Key(epoch, i, r) => {
                    if epoch == self.results_epoch
                        && let Some(set) = self.results.get_mut(i)
                    {
                        set.editable = match r {
                            Ok(t) => crate::edit::Editable::Yes(t),
                            Err(e) => crate::edit::Editable::No(e),
                        };
                    }
                }
                Msg::Plan(epoch, r) => {
                    if epoch == self.plan_epoch
                        && let Some(p) = self.plan.as_mut()
                    {
                        p.result = Some(r);
                    }
                }
                Msg::Applied(r) => {
                    self.applying = false;
                    match r {
                        Ok(text) => {
                            self.log.push(LogLine { failed: None, ok: true, text, sql: "modifications de la grille".into() });
                            // Read again, as the server has it now.
                            if let Some(q) = self.results.get(self.shown).and_then(|s| s.query.clone()) {
                                self.rerun(q);
                            }
                        }
                        Err(e) => self.log.push(LogLine { failed: None, ok: false, text: format!("modifications annulées (ROLLBACK) : {e}"), sql: "modifications de la grille".into() }),
                    }
                }
                Msg::AiSchema(epoch, r) => {
                    let known = self.known_tables();
                    if let Some(fix) = self.ai.as_mut().filter(|f| f.epoch == epoch && matches!(f.stage, crate::aifix::Stage::Schema)) {
                        match r {
                            Ok(schema) => fix.ask(&self.ctx, schema, known),
                            Err(e) => fix.stage = crate::aifix::Stage::Failed(e),
                        }
                    }
                }
                Msg::Used(db, r) => match r {
                    Ok(()) => self.catalog.current = Some(db),
                    Err(e) => self.log.push(LogLine { failed: None, ok: false, text: e, sql: format!("USE {db}") }),
                },
            }
        }
        let mut next: Option<(String, VecDeque<Planned>, Option<usize>)> = None;
        let mut to_check = Vec::new();
        if let Some(run) = self.run.as_mut() {
            while let Ok(ev) = run.events.try_recv() {
                changed = true;
                match ev {
                    Event::Columns(cols) => {
                        let width = cols.len();
                        self.results.push(ResultSet::new(cols, Cells::new(width), run.paged.clone()));
                        self.shown = self.results.len() - 1;
                    }
                    Event::Rows(cells) => {
                        if let Some(rec) = run.record.as_mut() {
                            *rec.rows.get_or_insert(0) += cells.rows() as u64;
                        }
                        if let Some(r) = self.results.last_mut() {
                            r.cells.extend(cells);
                        }
                    }
                    Event::Paused { .. } => run.paused = true,
                    Event::ResultDone { affected, last_insert_id, info, warnings } => {
                        let had_set = self.results.last().is_some_and(|r| !r.done);
                        if let Some(r) = self.results.last_mut().filter(|r| !r.done) {
                            r.done = true;
                            if r.query.is_some() {
                                to_check.push(self.results.len() - 1);
                            }
                        }
                        if !had_set && let Some(rec) = run.record.as_mut() {
                            *rec.affected.get_or_insert(0) += affected;
                        }
                        if !had_set {
                            let mut text = format!("{} ligne{} affectée{}", tenet_db::sql::complete::group_digits(affected), if affected > 1 { "s" } else { "" }, if affected > 1 { "s" } else { "" });
                            if let Some(id) = last_insert_id.filter(|&i| i > 0) {
                                text.push_str(&format!(" · id inséré {id}"));
                            }
                            if !info.is_empty() {
                                text.push_str(&format!(" · {info}"));
                            }
                            if warnings > 0 {
                                text.push_str(&format!(" · {warnings} avertissement(s)"));
                            }
                            self.log.push(LogLine { failed: None, ok: true, text, sql: short(&run.sql) });
                        }
                    }
                    Event::Error(e) => {
                        run.queue.clear();
                        run.failed = true;
                        if let Some(rec) = run.record.as_mut() {
                            rec.error = Some(e.clone());
                        }
                        // The statement as typed (not with the LIMIT of a page), for the AI.
                        let typed = run.record.as_ref().map_or_else(|| run.sql.clone(), |r| r.sql.clone());
                        let failed = Arc::new(crate::aifix::Failed { sql: typed, error: e.clone(), db: self.catalog.current.clone() });
                        self.log.push(LogLine { failed: Some(failed), ok: false, text: e, sql: short(&run.sql) });
                    }
                    Event::Finished { elapsed, cancelled } => {
                        self.last_elapsed = Some(elapsed);
                        if let Some(mut rec) = run.record.take() {
                            rec.elapsed_ms = elapsed.as_millis() as u64;
                            if cancelled && rec.error.is_none() {
                                rec.error = Some("arrêté".into());
                            }
                            crate::hist::append(&self.conn.id, rec.clone());
                            self.history.insert(0, tenet_db::history::sanitize(&rec));
                        }
                        if cancelled {
                            self.log.push(LogLine { failed: None, ok: false, text: "arrêté".into(), sql: short(&run.sql) });
                        }
                        // Its ▶: green, red, or grey if stopped; those not run after it, grey.
                        if let Some(i) = run.mark {
                            use crate::editor::MarkStatus;
                            if let Some(m) = self.marks.get_mut(i) {
                                m.status = if run.failed { MarkStatus::Error } else if cancelled || run.stopping { MarkStatus::Stopped } else { MarkStatus::Ok };
                            }
                            if run.failed || cancelled || run.stopping {
                                for m in self.marks.iter_mut().skip(i + 1) {
                                    m.status = MarkStatus::Stopped;
                                }
                            }
                        }
                        next = Some((run.sql.clone(), std::mem::take(&mut run.queue), run.mark.map(|i| i + 1)));
                    }
                }
            }
        }
        for i in to_check {
            self.check_editable(i);
        }
        if let Some((sql, mut queue, mark)) = next {
            self.run = None;
            self.after(&sql);
            if let Some(p) = queue.pop_front() {
                self.start(p, queue, mark);
            }
        }
        changed
    }

    /// « Corriger avec l'IA »: reads the structure of the tables the statement names (SHOW
    /// CREATE TABLE, on a side connection), then asks the AI.
    pub fn ask_ai(&mut self, failed: Arc<crate::aifix::Failed>) {
        if let Some(old) = self.ai.as_mut() {
            old.stop();
        }
        self.ai_epoch += 1;
        let epoch = self.ai_epoch;
        self.ai = Some(crate::aifix::AiFix::new(failed.clone(), epoch));
        let Some(server) = self.server.clone() else {
            self.ai.as_mut().unwrap().stage = crate::aifix::Stage::Failed(crate::host::t("pas connecté").into());
            return;
        };
        let current = failed.db.clone().or_else(|| self.catalog.current.clone());
        // At most a dozen tables: the prompt stays short.
        let tables: Vec<(Option<String>, String)> = tenet_db::ai::referenced_tables(&failed.sql).into_iter().take(12).collect();
        self.spawn(async move {
            use tenet_db::sql::complete::quote_ident;
            let r = async {
                let mut schema = crate::aifix::Schema { version: server.version.clone(), ..Default::default() };
                if tables.is_empty() {
                    return Ok(schema);
                }
                let mut c = server.pooled().await?;
                for (db, table) in tables {
                    let Some(db) = db.or_else(|| current.clone()) else {
                        schema.missing = true;
                        continue;
                    };
                    let q = format!("SHOW CREATE TABLE {}.{}", quote_ident(&db), quote_ident(&table));
                    match c.query_first::<mysql_async::Row, _>(q).await {
                        Ok(Some(row)) => match row.get_opt::<String, usize>(1) {
                            Some(Ok(create)) => schema.ddl.push((table, create)),
                            _ => schema.missing = true,
                        },
                        _ => schema.missing = true,
                    }
                }
                Ok::<_, String>(schema)
            }
            .await;
            Msg::AiSchema(epoch, r)
        });
    }

    /// The names of the current database's tables, as the tree knows them.
    fn known_tables(&self) -> Vec<String> {
        let db = self.ai.as_ref().and_then(|f| f.failed.db.clone()).or_else(|| self.catalog.current.clone());
        self.catalog.tables_of(db.as_deref()).iter().map(|t| t.name.clone()).collect()
    }

    fn load_history(&mut self) {
        self.history_state = HistoryState::Loading;
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        crate::hist::load(&self.conn.id, move |r| {
            let _ = tx.send(Msg::History(r));
            ctx.request_repaint();
        });
    }

    /// Forgets an entry of the history (shown list and file).
    pub fn forget(&mut self, i: usize) {
        if i < self.history.len() {
            let e = self.history.remove(i);
            crate::hist::remove(&self.conn.id, e);
        }
    }

    /// Looks for the key of the result's table in information_schema: the result can be edited
    /// if it is one table's and holds its primary key, or a unique key of NOT NULL columns.
    fn check_editable(&mut self, i: usize) {
        use crate::edit::{Editable, choose_key, single_table};
        let Some(set) = self.results.get_mut(i) else { return };
        let (schema, table) = match single_table(&set.columns) {
            Ok(t) => t,
            Err(e) => {
                set.editable = Editable::No(e);
                return;
            }
        };
        let Some(server) = self.server.clone() else { return };
        set.editable = Editable::Checking;
        let columns = set.columns.clone();
        let epoch = self.results_epoch;
        self.spawn(async move {
            let r = async {
                let mut c = server.pooled().await?;
                let kind: Option<String> = c.exec_first("SELECT TABLE_TYPE FROM information_schema.TABLES WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?", (&schema, &table)).await.map_err(|e| e.to_string())?;
                match kind.as_deref() {
                    None => return Err(format!("{table} : table introuvable dans {schema}")),
                    Some(k) if k.contains("VIEW") => return Err(format!("{table} est une vue")),
                    _ => {}
                }
                let rows: Vec<(String, i64, String, String)> = c
                    .exec(
                        "SELECT INDEX_NAME, NON_UNIQUE, COLUMN_NAME, NULLABLE FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? AND COLUMN_NAME IS NOT NULL ORDER BY INDEX_NAME, SEQ_IN_INDEX",
                        (&schema, &table),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                let mut indexes: Vec<crate::edit::Index> = Vec::new();
                for (name, non_unique, col, nullable) in rows {
                    match indexes.iter_mut().find(|i| i.0 == name) {
                        Some(i) => {
                            i.2.push(col);
                            i.3 &= nullable.is_empty();
                        }
                        None => indexes.push((name, non_unique == 0, vec![col], nullable.is_empty())),
                    }
                }
                choose_key(&schema, &table, &columns, &indexes)
            }
            .await;
            Msg::Key(epoch, i, r)
        });
    }

    /// Applies statements in one transaction: all or nothing.
    pub fn apply(&mut self, statements: Vec<String>) {
        let Some(server) = self.server.clone() else { return };
        if self.applying || statements.is_empty() {
            return;
        }
        self.applying = true;
        self.spawn(async move {
            let r = async {
                let mut c = server.pooled().await?;
                c.query_drop("START TRANSACTION").await.map_err(|e| e.to_string())?;
                let mut affected = 0u64;
                for st in &statements {
                    let res = c.query_drop(st.as_str()).await.map_err(|e| e.to_string());
                    let n = c.affected_rows();
                    let check = match res {
                        Err(e) => Err(format!("{e}\n{st}")),
                        Ok(()) if n > 1 => Err(format!("{n} lignes touchées au lieu d'une : {st}")),
                        Ok(()) if n == 0 && st.starts_with("DELETE") => Err(format!("ligne introuvable (déjà supprimée ?) : {st}")),
                        Ok(()) => Ok(()),
                    };
                    if let Err(e) = check {
                        let _ = c.query_drop("ROLLBACK").await;
                        return Err(e);
                    }
                    affected += n;
                }
                c.query_drop("COMMIT").await.map_err(|e| e.to_string())?;
                Ok(format!("{} requête{} appliquée{} (transaction validée), {affected} ligne{} touchée{}", statements.len(), if statements.len() > 1 { "s" } else { "" }, if statements.len() > 1 { "s" } else { "" }, if affected > 1 { "s" } else { "" }, if affected > 1 { "s" } else { "" }))
            }
            .await;
            Msg::Applied(r)
        });
    }

    /// The plan of a statement: EXPLAIN FORMAT=JSON (tabular EXPLAIN when refused); with
    /// `analyze`, EXPLAIN ANALYZE (MySQL) or ANALYZE FORMAT=JSON (MariaDB), which run it.
    pub fn explain(&mut self, sql: String, analyze: bool) {
        let Some(server) = self.server.clone() else { return };
        self.plan_epoch += 1;
        let epoch = self.plan_epoch;
        let stmt = sql.trim().trim_end_matches(';').trim().to_string();
        self.plan = Some(PlanState { sql: stmt.clone(), analyze, result: None });
        let db = self.catalog.current.clone();
        let mariadb = server.is_mariadb;
        self.spawn(async move {
            use tenet_db::explain;
            let r = async {
                let mut c = server.pooled().await?;
                if let Some(db) = db {
                    c.query_drop(format!("USE {}", tenet_db::sql::complete::quote_ident(&db))).await.map_err(|e| e.to_string())?;
                }
                if analyze {
                    if mariadb {
                        let j: Option<String> = c.query_first(format!("ANALYZE FORMAT=JSON {stmt}")).await.map_err(|e| e.to_string())?;
                        return explain::parse_json(&j.unwrap_or_default());
                    }
                    let rows: Vec<String> = c.query(format!("EXPLAIN ANALYZE {stmt}")).await.map_err(|e| e.to_string())?;
                    return Ok(explain::parse_analyze_tree(&rows.join("\n")));
                }
                match c.query_first::<String, _>(format!("EXPLAIN FORMAT=JSON {stmt}")).await {
                    Ok(Some(j)) => explain::parse_json(&j),
                    first => {
                        // Older servers: the table.
                        let mut res = c.query_iter(format!("EXPLAIN {stmt}")).await.map_err(|e| match &first {
                            Err(f) => format!("{f} ; {e}"),
                            _ => e.to_string(),
                        })?;
                        let header: Vec<String> = res.columns().map(|cs| cs.iter().map(|c| c.name_str().into_owned()).collect()).unwrap_or_default();
                        let rows: Vec<mysql_async::Row> = res.collect().await.map_err(|e| e.to_string())?;
                        let rows: Vec<Vec<Option<String>>> = rows
                            .into_iter()
                            .map(|r| {
                                (0..r.len())
                                    .map(|i| match r.as_ref(i) {
                                        Some(mysql_async::Value::NULL) | None => None,
                                        Some(mysql_async::Value::Bytes(b)) => Some(String::from_utf8_lossy(b).into_owned()),
                                        Some(v) => Some(v.as_sql(true).trim_matches('\'').to_string()),
                                    })
                                    .collect()
                            })
                            .collect();
                        Ok(explain::from_rows(&header, &rows))
                    }
                }
            }
            .await;
            Msg::Plan(epoch, r)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unreadable_password_is_an_error() {
        let vault = Vault::from_key(&[1; 32]);
        let mut conn = Connection::new("test");
        conn.password = Some(vault.seal("abcd"));
        assert_eq!(credentials(Some(&vault), &conn).ok().unwrap().0.as_deref(), Some("abcd"));
        assert!(credentials(Some(&Vault::from_key(&[2; 32])), &conn).is_err());
        assert!(credentials(None, &conn).is_err());
        conn.password = None;
        assert!(credentials(None, &conn).ok().unwrap().0.is_none());
    }
}
