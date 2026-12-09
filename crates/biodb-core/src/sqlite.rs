//! SQLite files, opened like a server: one thread per file owns the connection (SQLite is
//! synchronous) and takes its work from a queue. Statements report the same `db::Event`s as
//! MySQL, in the same `Cells`, so the grid, the export and the history need nothing new.
//! While a result is paused, the thread keeps serving the queue (schema, cell edits…): the
//! same connection, so ATTACHed files and TEMP tables are seen everywhere.

use std::collections::{HashSet, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use rusqlite::fallible_iterator::FallibleIterator;
use rusqlite::types::ValueRef;
use rusqlite::{Batch, ErrorCode, InterruptHandle, OpenFlags};
use tokio::sync::{mpsc, oneshot};

use crate::catalog::{Catalog, Column, Table};
use crate::db::{CELL_MAX, Cells, ColumnInfo, Control, Event, Result};

/// The extensions offered by the file picker.
pub const EXTENSIONS: &[&str] = &["db", "sqlite", "sqlite3", "db3", "s3db", "sl3"];

/// Whether `path` starts like a SQLite 3 database (an empty file counts: SQLite opens it).
pub fn is_sqlite_file(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(path) else { return false };
    let mut head = [0u8; 16];
    match f.read(&mut head) {
        Ok(0) => true,
        Ok(16) => &head == b"SQLite format 3\0",
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenMode {
    /// The file must exist.
    ReadWrite,
    /// The file must exist; any write fails (SQLITE_READONLY), whatever the session says.
    ReadOnly,
    /// Created empty if missing.
    Create,
}

/// A table or view with what the tree shows beyond the catalog: indexes, foreign keys,
/// triggers and the CREATE statement as stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SqliteTable {
    pub table: Table,
    /// The CREATE statement kept in sqlite_schema.
    pub sql: String,
    pub without_rowid: bool,
    /// CREATE VIRTUAL TABLE (fts5, rtree…).
    pub is_virtual: bool,
    pub indexes: Vec<Index>,
    pub foreign_keys: Vec<ForeignKey>,
    /// Trigger name and CREATE TRIGGER statement.
    pub triggers: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Index {
    pub name: String,
    pub unique: bool,
    /// `c` CREATE INDEX, `u` UNIQUE constraint, `pk` PRIMARY KEY.
    pub origin: String,
    /// WHERE clause.
    pub partial: bool,
    /// Column names; an expression shows as `<expr>`.
    pub columns: Vec<String>,
    /// CREATE INDEX statement (None for automatic ones).
    pub sql: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForeignKey {
    pub id: i64,
    /// The parent table.
    pub table: String,
    pub from: Vec<String>,
    /// Parent columns; empty when the key refers to the parent's primary key.
    pub to: Vec<String>,
    pub on_update: String,
    pub on_delete: String,
}

/// A database of the connection: `main`, `temp` or an ATTACH alias.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Schema {
    /// The name in SQL (`main`, the alias): the name in the `Catalog`.
    pub name: String,
    /// What the tree shows: the file name for `main`, the alias otherwise.
    pub label: String,
    /// The file; empty for `temp` and in-memory databases.
    pub file: String,
}

type Job = Box<dyn FnOnce(&rusqlite::Connection) + Send>;

struct RunJob {
    sql: String,
    limit: usize,
    events: mpsc::UnboundedSender<Event>,
    control: mpsc::UnboundedReceiver<Control>,
    notify: Box<dyn Fn() + Send>,
    done: oneshot::Sender<()>,
}

enum Msg {
    Call(Job),
    Run(RunJob),
}

/// An open SQLite file. Dropping it stops what runs and closes the file.
pub struct Sqlite {
    tx: mpsc::UnboundedSender<Msg>,
    interrupt: Arc<InterruptHandle>,
    pub path: PathBuf,
    pub read_only: bool,
    /// sqlite_version().
    pub version: String,
}

impl Drop for Sqlite {
    fn drop(&mut self) {
        self.interrupt.interrupt();
    }
}

fn e(err: impl std::fmt::Display) -> String {
    err.to_string()
}

fn is_interrupt(err: &rusqlite::Error) -> bool {
    err.sqlite_error_code() == Some(ErrorCode::OperationInterrupted)
}

impl Sqlite {
    /// Opens `path` with foreign keys enforced and a 5 s busy timeout, and starts its thread.
    pub fn open(path: impl AsRef<Path>, mode: OpenMode) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let base = OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let flags = match mode {
            OpenMode::ReadOnly => base | OpenFlags::SQLITE_OPEN_READ_ONLY,
            OpenMode::ReadWrite => base | OpenFlags::SQLITE_OPEN_READ_WRITE,
            OpenMode::Create => base | OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
        };
        let conn = rusqlite::Connection::open_with_flags(&path, flags).map_err(|err| format!("{} : {err}", path.display()))?;
        conn.busy_timeout(Duration::from_secs(5)).map_err(e)?;
        conn.pragma_update(None, "foreign_keys", true).map_err(e)?;
        // Reads the header now: a file that is not a database fails here, not at the first query.
        conn.query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(())).map_err(|err| format!("{} : {err}", path.display()))?;
        let version: String = conn.query_row("SELECT sqlite_version()", [], |r| r.get(0)).map_err(e)?;
        let interrupt = Arc::new(conn.get_interrupt_handle());
        let (tx, rx) = mpsc::unbounded_channel();
        std::thread::Builder::new().name("biodb-sqlite".into()).spawn(move || worker(conn, rx)).map_err(e)?;
        Ok(Self { tx, interrupt, path, read_only: mode == OpenMode::ReadOnly, version })
    }

    /// The name of `main` in the tree: the file name.
    pub fn label(&self) -> String {
        self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| self.path.display().to_string())
    }

    /// Runs `sql` (one statement or several), like `db::run`. The work is queued at once; the
    /// future ends with it (it may be spawned or dropped: the work goes on).
    pub fn run(&self, sql: String, limit: usize, events: mpsc::UnboundedSender<Event>, control: mpsc::UnboundedReceiver<Control>, notify: impl Fn() + Send + 'static) -> impl Future<Output = ()> + Send + 'static {
        let (done, wait) = oneshot::channel();
        let job = RunJob { sql, limit, events, control, notify: Box::new(notify), done };
        if let Err(mpsc::error::SendError(Msg::Run(job))) = self.tx.send(Msg::Run(job)) {
            let _ = job.events.send(Event::Error("base SQLite fermée".into()));
            let _ = job.events.send(Event::Finished { elapsed: Duration::ZERO, cancelled: false });
            (job.notify)();
        }
        async move {
            let _ = wait.await;
        }
    }

    /// Stops the statement running now (the KILL QUERY of SQLite); a paused one is stopped by
    /// `Control::Stop`.
    pub fn interrupt(&self) {
        self.interrupt.interrupt();
    }

    /// Any work on the connection, in its thread, after what is queued (or during a pause).
    pub async fn call<T: Send + 'static>(&self, f: impl FnOnce(&rusqlite::Connection) -> Result<T> + Send + 'static) -> Result<T> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(Msg::Call(Box::new(move |c| {
                let _ = tx.send(f(c));
            })))
            .map_err(|_| "base SQLite fermée".to_string())?;
        rx.await.map_err(|_| "base SQLite fermée".to_string())?
    }

    /// Restricts the connection to reads (PRAGMA query_only), for a read-only connection that
    /// the session may unlock: off again with `false`.
    pub async fn set_query_only(&self, on: bool) -> Result<()> {
        self.call(move |c| c.pragma_update(None, "query_only", on).map_err(e)).await
    }

    /// `main`, the attached files, and `temp` if it holds anything.
    pub async fn schemas(&self) -> Result<Vec<Schema>> {
        let label = self.label();
        self.call(move |c| schemas(c, &label)).await
    }

    /// Tables and views of `schema`, with indexes, foreign keys and triggers.
    pub async fn objects(&self, schema: &str) -> Result<Vec<SqliteTable>> {
        let schema = schema.to_string();
        self.call(move |c| objects(c, &schema)).await
    }

    /// The tables of `schema` for the catalog (as `Server::tables`).
    pub async fn tables(&self, schema: &str) -> Result<Vec<Table>> {
        Ok(self.objects(schema).await?.into_iter().map(|t| t.table).collect())
    }

    /// The whole catalog, `main` current, every schema loaded.
    pub async fn catalog(&self) -> Result<Catalog> {
        self.call(|c| {
            let mut cat = Catalog::default();
            let schemas = schemas(c, "")?;
            cat.set_databases(schemas.iter().map(|s| s.name.clone()).collect());
            for s in &schemas {
                cat.set_tables(&s.name, objects(c, &s.name)?.into_iter().map(|t| t.table).collect());
            }
            cat.current = Some("main".into());
            Ok(cat)
        })
        .await
    }
}

/// A name in double quotes, for SQLite.
pub fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn schemas(c: &rusqlite::Connection, main_label: &str) -> Result<Vec<Schema>> {
    let mut st = c.prepare("SELECT name, file FROM pragma_database_list ORDER BY seq").map_err(e)?;
    let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?.unwrap_or_default()))).map_err(e)?;
    let mut out = Vec::new();
    for row in rows {
        let (name, file) = row.map_err(e)?;
        if name == "temp" {
            let used: i64 = c.query_row("SELECT count(*) FROM temp.sqlite_schema", [], |r| r.get(0)).map_err(e)?;
            if used == 0 {
                continue;
            }
        }
        let label = if name == "main" && !main_label.is_empty() { main_label.to_string() } else { name.clone() };
        out.push(Schema { name, label, file });
    }
    Ok(out)
}

fn objects(c: &rusqlite::Connection, schema: &str) -> Result<Vec<SqliteTable>> {
    let q = quote_ident(schema);
    let mut st = c
        .prepare(&format!("SELECT type, name, tbl_name, coalesce(sql, '') FROM {q}.sqlite_schema WHERE type IN ('table', 'view', 'trigger') AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY name COLLATE NOCASE"))
        .map_err(e)?;
    let rows: Vec<(String, String, String, String)> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).map_err(e)?.collect::<rusqlite::Result<_>>().map_err(e)?;
    let mut out = Vec::new();
    for (kind, name, _, sql) in rows.iter().filter(|r| r.0 != "trigger") {
        let is_view = kind == "view";
        let upper = sql.to_ascii_uppercase();
        let is_virtual = upper.starts_with("CREATE VIRTUAL");
        let without_rowid = upper.split_whitespace().collect::<Vec<_>>().windows(2).any(|w| w[0] == "WITHOUT" && w[1].starts_with("ROWID"));
        let indexes = if is_view { Vec::new() } else { indexes(c, schema, name)? };
        let foreign_keys = if is_view { Vec::new() } else { foreign_keys(c, schema, name)? };
        // A broken view (missing table) has no columns rather than failing the whole schema.
        let columns = columns(c, schema, name, &indexes, &foreign_keys).unwrap_or_default();
        let triggers = rows.iter().filter(|t| t.0 == "trigger" && t.2.eq_ignore_ascii_case(name)).map(|t| (t.1.clone(), t.3.clone())).collect();
        out.push(SqliteTable { table: Table { name: name.clone(), is_view, rows_estimate: None, columns }, sql: sql.clone(), without_rowid, is_virtual, indexes, foreign_keys, triggers });
    }
    Ok(out)
}

fn columns(c: &rusqlite::Connection, schema: &str, table: &str, indexes: &[Index], fks: &[ForeignKey]) -> Result<Vec<Column>> {
    let mut st = c.prepare("SELECT name, type, \"notnull\", dflt_value, pk, hidden FROM pragma_table_xinfo(?1, ?2) ORDER BY cid").map_err(e)?;
    let rows = st
        .query_map([table, schema], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, Option<String>>(3)?, r.get::<_, i64>(4)?, r.get::<_, i64>(5)?)))
        .map_err(e)?;
    let mut out = Vec::new();
    for row in rows {
        let (name, decl, notnull, default, pk, hidden) = row.map_err(e)?;
        // 1: hidden column of a virtual table; 2, 3: generated columns, shown.
        if hidden == 1 {
            continue;
        }
        let key = if pk > 0 {
            "PRI"
        } else if indexes.iter().any(|i| i.unique && i.columns.len() == 1 && i.columns[0] == name) {
            "UNI"
        } else if indexes.iter().any(|i| i.columns.first() == Some(&name)) || fks.iter().any(|f| f.from.first() == Some(&name)) {
            "MUL"
        } else {
            ""
        };
        let mut comment = String::new();
        let column_default = default.clone();
        let extra = if hidden >= 2 {
            if hidden == 2 { "VIRTUAL GENERATED" } else { "STORED GENERATED" }.to_string()
        } else if pk == 1 && decl.eq_ignore_ascii_case("integer") {
            "auto_increment".to_string() // INTEGER PRIMARY KEY: the rowid.
        } else {
            String::new()
        };
        if hidden >= 2 {
            comment.push_str(if hidden == 2 { "GENERATED VIRTUAL" } else { "GENERATED STORED" });
        } else if let Some(d) = default {
            comment = format!("DEFAULT {d}");
        }
        out.push(Column { name, column_type: decl, key: key.into(), nullable: notnull == 0 && pk == 0, comment, default: column_default, extra });
    }
    Ok(out)
}

fn indexes(c: &rusqlite::Connection, schema: &str, table: &str) -> Result<Vec<Index>> {
    let mut st = c.prepare("SELECT name, \"unique\", origin, partial FROM pragma_index_list(?1, ?2) ORDER BY seq DESC").map_err(e)?;
    let list: Vec<(String, bool, String, bool)> = st.query_map([table, schema], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).map_err(e)?.collect::<rusqlite::Result<_>>().map_err(e)?;
    let mut cols = c.prepare("SELECT name FROM pragma_index_info(?1, ?2) ORDER BY seqno").map_err(e)?;
    let q = quote_ident(schema);
    let mut sql = c.prepare(&format!("SELECT sql FROM {q}.sqlite_schema WHERE type = 'index' AND name = ?1")).map_err(e)?;
    let mut out = Vec::new();
    for (name, unique, origin, partial) in list {
        let columns = cols.query_map(rusqlite::params![name, schema], |r| Ok(r.get::<_, Option<String>>(0)?.unwrap_or_else(|| "<expr>".into()))).map_err(e)?.collect::<rusqlite::Result<_>>().map_err(e)?;
        let create: Option<String> = sql.query_row([&name], |r| r.get(0)).ok().flatten();
        out.push(Index { name, unique, origin, partial, columns, sql: create });
    }
    Ok(out)
}

fn foreign_keys(c: &rusqlite::Connection, schema: &str, table: &str) -> Result<Vec<ForeignKey>> {
    let mut st = c.prepare("SELECT id, \"table\", \"from\", \"to\", on_update, on_delete FROM pragma_foreign_key_list(?1, ?2) ORDER BY id, seq").map_err(e)?;
    let rows = st
        .query_map([table, schema], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?, r.get::<_, String>(4)?, r.get::<_, String>(5)?)))
        .map_err(e)?;
    let mut out: Vec<ForeignKey> = Vec::new();
    for row in rows {
        let (id, parent, from, to, on_update, on_delete) = row.map_err(e)?;
        if out.last().is_none_or(|f| f.id != id) {
            out.push(ForeignKey { id, table: parent, from: Vec::new(), to: Vec::new(), on_update, on_delete });
        }
        let f = out.last_mut().expect("pushed");
        f.from.push(from);
        if let Some(to) = to {
            f.to.push(to);
        }
    }
    Ok(out)
}

/// The thread of a connection: its queue, until the `Sqlite` is dropped.
fn worker(conn: rusqlite::Connection, mut rx: mpsc::UnboundedReceiver<Msg>) {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread().build() else { return };
    let mut deferred: VecDeque<Msg> = VecDeque::new();
    loop {
        let msg = match deferred.pop_front() {
            Some(m) => m,
            None => match rt.block_on(rx.recv()) {
                Some(m) => m,
                None => break,
            },
        };
        match msg {
            Msg::Call(f) => f(&conn),
            Msg::Run(job) => execute(&conn, job, &rt, &mut rx, &mut deferred),
        }
    }
}

/// The type of a value, for a column without declared type.
fn storage_class(v: ValueRef<'_>) -> &'static str {
    match v {
        ValueRef::Null => "null",
        ValueRef::Integer(_) => "integer",
        ValueRef::Real(_) => "real",
        ValueRef::Text(_) => "text",
        ValueRef::Blob(_) => "blob",
    }
}

/// Declared types as `&'static str` (what `ColumnInfo` holds): each distinct one leaked once.
fn intern(s: &str) -> &'static str {
    static SEEN: OnceLock<Mutex<HashSet<&'static str>>> = OnceLock::new();
    let lower = s.to_ascii_lowercase();
    let mut seen = SEEN.get_or_init(Default::default).lock().unwrap_or_else(|p| p.into_inner());
    if let Some(&k) = seen.get(lower.as_str()) {
        return k;
    }
    let k: &'static str = Box::leak(lower.into_boxed_str());
    seen.insert(k);
    k
}

/// The affinity rules of SQLite (§3.1 of "Datatypes In SQLite"): numeric, binary.
fn affinity(decl: &str) -> (bool, bool) {
    let d = decl.to_ascii_uppercase();
    if d.contains("INT") {
        (true, false)
    } else if d.contains("CHAR") || d.contains("CLOB") || d.contains("TEXT") {
        (false, false)
    } else if d.contains("BLOB") {
        (false, true)
    } else if d.is_empty() {
        (false, false)
    } else {
        // REAL, FLOA, DOUB, NUMERIC, DECIMAL, BOOLEAN, DATE…: numeric affinity.
        let numeric = d.contains("REAL") || d.contains("FLOA") || d.contains("DOUB") || d.contains("NUM") || d.contains("DEC");
        (numeric, false)
    }
}

/// A REAL as SQLite's shell writes it: always with a dot or an exponent.
pub(crate) fn real_text(f: f64) -> String {
    // Debug: shortest round-trip digits, `3.0`, and an exponent past 1e16.
    format!("{f:?}")
}

fn push_cell(cells: &mut Cells, v: ValueRef<'_>) {
    match v {
        ValueRef::Null => cells.push_null(),
        ValueRef::Integer(i) => cells.push_text(&i.to_string()),
        ValueRef::Real(f) => cells.push_text(&real_text(f)),
        ValueRef::Text(t) => match std::str::from_utf8(t) {
            Ok(s) => cells.push_text(s),
            Err(_) => cells.push_text(&String::from_utf8_lossy(t)),
        },
        ValueRef::Blob(b) => {
            // As db.rs shows MySQL binaries: 0x… cut to fit CELL_MAX.
            let shown = b.len().min(CELL_MAX / 2 - 2);
            let mut s = String::with_capacity(2 + shown * 2 + 3);
            s.push_str("0x");
            for byte in &b[..shown] {
                use std::fmt::Write;
                let _ = write!(s, "{byte:02X}");
            }
            if shown < b.len() {
                s.push('…');
            }
            cells.push_text(&s);
        }
    }
}

/// Runs a script in the connection's thread: one statement after the other, each one's
/// result streamed as in `db::run`.
fn execute(conn: &rusqlite::Connection, job: RunJob, rt: &tokio::runtime::Runtime, rx: &mut mpsc::UnboundedReceiver<Msg>, deferred: &mut VecDeque<Msg>) {
    let RunJob { sql, limit, events, mut control, notify, done } = job;
    let started = Instant::now();
    let send = |ev: Event| {
        let _ = events.send(ev);
        notify();
    };
    let mut cancelled = false;
    let mut unlimited = limit == 0;
    // A More/All sent while not paused: applies at the next pause, as with MySQL.
    let mut early: Option<Control> = None;
    // Waits for the next order while paused, serving the queue meanwhile.
    let mut wait = |control: &mut mpsc::UnboundedReceiver<Control>, early: &mut Option<Control>| -> Option<Control> {
        if let Some(c) = early.take() {
            return Some(c);
        }
        loop {
            let got = rt.block_on(async {
                tokio::select! {
                    c = control.recv() => Err(c),
                    m = rx.recv() => Ok(m),
                }
            });
            match got {
                Err(c) => return c,
                Ok(Some(Msg::Call(f))) => f(conn),
                Ok(Some(run @ Msg::Run(_))) => deferred.push_back(run),
                // The `Sqlite` is gone.
                Ok(None) => return None,
            }
        }
    };
    let mut batch = Batch::new(conn, &sql);
    'statements: loop {
        match control.try_recv() {
            Ok(Control::Stop) => {
                cancelled = true;
                break;
            }
            Ok(c) => early = Some(c),
            Err(_) => {}
        }
        let mut stmt = match batch.next() {
            Ok(Some(s)) => s,
            Ok(None) => break,
            Err(err) => {
                if is_interrupt(&err) {
                    cancelled = true;
                } else {
                    send(Event::Error(err.to_string()));
                }
                break;
            }
        };
        let total_before = conn.total_changes();
        let rowid_before = conn.last_insert_rowid();
        let width = stmt.column_count();
        let mut infos: Vec<ColumnInfo> = Vec::with_capacity(width);
        let mut declared: Vec<bool> = Vec::with_capacity(width);
        for (i, col) in stmt.columns().enumerate() {
            let decl = col.decl_type().unwrap_or("");
            let (numeric, binary) = affinity(decl);
            let meta = stmt.column_metadata(i).ok().flatten();
            let table = meta.as_ref().map(|m| m.1.to_string_lossy().into_owned()).unwrap_or_default();
            let primary = meta.as_ref().is_some_and(|m| m.6);
            declared.push(!decl.is_empty());
            infos.push(ColumnInfo { name: col.name().to_string(), table, type_name: if decl.is_empty() { "" } else { intern(decl) }, numeric, binary, primary, ..Default::default() });
        }
        let mut rows = stmt.raw_query();
        let counts = |conn: &rusqlite::Connection| {
            let wrote = conn.total_changes() != total_before;
            let affected = if wrote { conn.changes() } else { 0 };
            let rowid = conn.last_insert_rowid();
            let last = (wrote && rowid != rowid_before && rowid > 0).then_some(rowid as u64);
            (affected, last)
        };
        if width == 0 {
            loop {
                match rows.next() {
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(err) => {
                        if is_interrupt(&err) {
                            cancelled = true;
                        } else {
                            send(Event::Error(err.to_string()));
                        }
                        break 'statements;
                    }
                }
            }
            drop(rows);
            let (affected, last_insert_id) = counts(conn);
            send(Event::ResultDone { affected, last_insert_id, info: String::new(), warnings: 0 });
            continue;
        }
        // The first row decides the type of the columns without a declared one.
        let first = match rows.next() {
            Ok(r) => r,
            Err(err) => {
                if is_interrupt(&err) {
                    cancelled = true;
                } else {
                    send(Event::Error(err.to_string()));
                }
                break;
            }
        };
        let mut cells = Cells::new(width);
        if let Some(row) = first {
            for (i, info) in infos.iter_mut().enumerate() {
                let v = row.get_ref(i).unwrap_or(ValueRef::Null);
                if !declared[i] {
                    info.type_name = storage_class(v);
                    info.numeric = matches!(v, ValueRef::Integer(_) | ValueRef::Real(_));
                    info.binary = matches!(v, ValueRef::Blob(_));
                }
                push_cell(&mut cells, v);
            }
        }
        let had_first = cells.rows() == 1;
        send(Event::Columns(infos));
        let mut count = usize::from(had_first);
        let mut last_flush = Instant::now();
        let mut stopped = false;
        if had_first {
            loop {
                if !unlimited && count % limit == 0 {
                    if cells.rows() > 0 {
                        send(Event::Rows(std::mem::replace(&mut cells, Cells::new(width))));
                    }
                    send(Event::Paused { rows: count });
                    match wait(&mut control, &mut early) {
                        Some(Control::More) => {}
                        Some(Control::All) => unlimited = true,
                        Some(Control::Stop) | None => {
                            stopped = true;
                            break;
                        }
                    }
                }
                if count % 256 == 0 {
                    match control.try_recv() {
                        Ok(Control::Stop) => {
                            stopped = true;
                            break;
                        }
                        Ok(c) => early = Some(c),
                        Err(_) => {}
                    }
                }
                let row = match rows.next() {
                    Ok(Some(r)) => r,
                    Ok(None) => break,
                    Err(err) => {
                        if cells.rows() > 0 {
                            send(Event::Rows(std::mem::replace(&mut cells, Cells::new(width))));
                        }
                        if is_interrupt(&err) {
                            cancelled = true;
                        } else {
                            send(Event::Error(err.to_string()));
                        }
                        break 'statements;
                    }
                };
                for i in 0..width {
                    push_cell(&mut cells, row.get_ref(i).unwrap_or(ValueRef::Null));
                }
                count += 1;
                if cells.rows() >= 2000 || (count <= 200 && cells.rows() >= 50) || last_flush.elapsed() > Duration::from_millis(100) {
                    send(Event::Rows(std::mem::replace(&mut cells, Cells::new(width))));
                    last_flush = Instant::now();
                }
            }
        }
        if cells.rows() > 0 {
            send(Event::Rows(cells));
        }
        drop(rows);
        if stopped {
            cancelled = true;
            break;
        }
        // INSERT … RETURNING: rows and a count.
        let (affected, last_insert_id) = counts(conn);
        send(Event::ResultDone { affected, last_insert_id, info: String::new(), warnings: 0 });
    }
    drop(batch);
    send(Event::Finished { elapsed: started.elapsed(), cancelled });
    let _ = done.send(());
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempFile(PathBuf);

    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn temp_db() -> (TempFile, Sqlite) {
        let path = std::env::temp_dir().join(format!("biodb-sqlite-{}.db", crate::config::new_id()));
        let db = Sqlite::open(&path, OpenMode::Create).unwrap();
        (TempFile(path), db)
    }

    const SCHEMA: &str = "
        CREATE TABLE artists (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE, born DATE DEFAULT '1900-01-01');
        CREATE TABLE albums (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            artist_id INTEGER NOT NULL REFERENCES artists(id) ON DELETE CASCADE,
            title TEXT,
            cover BLOB,
            price REAL,
            total INTEGER GENERATED ALWAYS AS (price * 100) VIRTUAL
        );
        CREATE INDEX albums_title ON albums(title COLLATE NOCASE);
        CREATE TABLE log (msg TEXT);
        CREATE VIEW v_albums AS SELECT a.name, b.title FROM albums b JOIN artists a ON a.id = b.artist_id;
        CREATE TRIGGER albums_ai AFTER INSERT ON albums
        BEGIN
            INSERT INTO log VALUES (CASE WHEN new.title IS NULL THEN 'sans titre;' ELSE new.title END);
        END;
        INSERT INTO artists (id, name) VALUES (1, 'Björk'), (2, '坂本龍一');
        INSERT INTO albums (artist_id, title, cover, price) VALUES (1, 'Homogenic', x'00FF10', 9.5), (2, NULL, NULL, 12);
    ";

    /// Runs `sql` to the end (`More` at each pause), and returns its events.
    async fn run_all(db: &Sqlite, sql: &str, limit: usize) -> Vec<Event> {
        let (etx, mut erx) = mpsc::unbounded_channel();
        let (ctx, crx) = mpsc::unbounded_channel();
        let fut = db.run(sql.to_string(), limit, etx, crx, || {});
        let mut out = Vec::new();
        let mut ran = false;
        tokio::pin!(fut);
        loop {
            tokio::select! {
                ev = erx.recv() => match ev {
                    Some(ev) => {
                        if matches!(ev, Event::Paused { .. }) {
                            let _ = ctx.send(Control::More);
                        }
                        let end = matches!(ev, Event::Finished { .. });
                        out.push(ev);
                        if end { break; }
                    }
                    None => break,
                },
                _ = &mut fut, if !ran => ran = true,
            }
        }
        out
    }

    fn rows_of(events: &[Event]) -> (Vec<ColumnInfo>, Vec<Vec<Option<String>>>) {
        let mut cols = Vec::new();
        let mut rows = Vec::new();
        for ev in events {
            match ev {
                Event::Columns(c) => cols = c.clone(),
                Event::Rows(c) => {
                    for r in 0..c.rows() {
                        rows.push((0..c.width).map(|i| c.get(r, i).map(String::from)).collect());
                    }
                }
                _ => {}
            }
        }
        (cols, rows)
    }

    fn errors(events: &[Event]) -> Vec<String> {
        events.iter().filter_map(|e| if let Event::Error(s) = e { Some(s.clone()) } else { None }).collect()
    }

    fn done(events: &[Event]) -> Vec<(u64, Option<u64>)> {
        events.iter().filter_map(|e| if let Event::ResultDone { affected, last_insert_id, .. } = e { Some((*affected, *last_insert_id)) } else { None }).collect()
    }

    #[tokio::test]
    async fn script_select_and_types() {
        let (_f, db) = temp_db();
        let ev = run_all(&db, SCHEMA, 0).await;
        assert!(errors(&ev).is_empty(), "{:?}", errors(&ev));
        assert!(matches!(ev.last(), Some(Event::Finished { cancelled: false, .. })));
        assert!(is_sqlite_file(&db.path));

        let ev = run_all(&db, "SELECT b.id, a.name, b.title, b.cover, b.price, b.total, NULL AS n, 1 + 1 AS two, 'x' || 'y' FROM albums b JOIN artists a ON a.id = b.artist_id ORDER BY b.id", 0).await;
        assert!(errors(&ev).is_empty(), "{:?}", errors(&ev));
        let (cols, rows) = rows_of(&ev);
        let names: Vec<&str> = cols.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["id", "name", "title", "cover", "price", "total", "n", "two", "'x' || 'y'"]);
        let types: Vec<&str> = cols.iter().map(|c| c.type_name).collect();
        assert_eq!(types, ["integer", "text", "text", "blob", "real", "integer", "null", "integer", "text"]);
        assert!(cols[0].primary && cols[0].numeric && cols[0].table == "albums");
        assert!(!cols[1].primary && cols[1].table == "artists");
        assert!(cols[3].binary && cols[4].numeric && cols[7].numeric && !cols[8].numeric);
        let s = |v: &str| Some(v.to_string());
        assert_eq!(rows[0], vec![s("1"), s("Björk"), s("Homogenic"), s("0x00FF10"), s("9.5"), s("950"), None, s("2"), s("xy")]);
        assert_eq!(rows[1], vec![s("2"), s("坂本龍一"), None, None, s("12.0"), s("1200"), None, s("2"), s("xy")]);
        // The trigger ran, its CASE … END; inside the body included.
        let (_, log) = rows_of(&run_all(&db, "SELECT msg FROM log ORDER BY rowid", 0).await);
        assert_eq!(log, vec![vec![s("Homogenic")], vec![s("sans titre;")]]);
    }

    #[tokio::test]
    async fn writes_counts_and_foreign_keys() {
        let (_f, db) = temp_db();
        run_all(&db, SCHEMA, 0).await;
        let ev = run_all(&db, "INSERT INTO artists (name) VALUES ('Ägypten'); UPDATE albums SET price = price + 1; CREATE TABLE t(a); DELETE FROM albums WHERE id = 99", 0).await;
        assert!(errors(&ev).is_empty(), "{:?}", errors(&ev));
        assert_eq!(done(&ev), vec![(1, Some(3)), (2, None), (0, None), (0, None)]);
        // RETURNING: rows, then the count.
        let ev = run_all(&db, "INSERT INTO artists (name) VALUES ('Moondog') RETURNING id, name", 0).await;
        let (_, rows) = rows_of(&ev);
        assert_eq!(rows, vec![vec![Some("4".into()), Some("Moondog".into())]]);
        assert_eq!(done(&ev), vec![(1, Some(4))]);
        // foreign_keys=ON: refused, and the error stops the script.
        let ev = run_all(&db, "INSERT INTO albums (artist_id, title) VALUES (42, 'x'); SELECT 1", 0).await;
        assert_eq!(errors(&ev).len(), 1);
        assert!(errors(&ev)[0].contains("FOREIGN KEY"), "{:?}", errors(&ev));
        assert!(rows_of(&ev).1.is_empty());
        // ON DELETE CASCADE.
        run_all(&db, "DELETE FROM artists WHERE id = 1", 0).await;
        let (_, rows) = rows_of(&run_all(&db, "SELECT count(*) FROM albums", 0).await);
        assert_eq!(rows, vec![vec![Some("1".into())]]);
    }

    #[tokio::test]
    async fn pages_and_side_work_while_paused() {
        let (_f, db) = temp_db();
        let sql = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 10) SELECT x FROM c";
        let ev = run_all(&db, sql, 4).await;
        let pauses: Vec<usize> = ev.iter().filter_map(|e| if let Event::Paused { rows } = e { Some(*rows) } else { None }).collect();
        assert_eq!(pauses, [4, 8]);
        assert_eq!(rows_of(&ev).1.len(), 10);

        // Paused: the queue is still served, then Stop ends it.
        let (etx, mut erx) = mpsc::unbounded_channel();
        let (ctx, crx) = mpsc::unbounded_channel();
        let fut = tokio::spawn(db.run(sql.to_string(), 3, etx, crx, || {}));
        loop {
            if let Some(Event::Paused { rows }) = erx.recv().await {
                assert_eq!(rows, 3);
                break;
            }
        }
        let n = tokio::time::timeout(Duration::from_secs(2), db.call(|c| c.query_row("SELECT 40 + 2", [], |r| r.get::<_, i64>(0)).map_err(e))).await.unwrap().unwrap();
        assert_eq!(n, 42);
        ctx.send(Control::Stop).unwrap();
        fut.await.unwrap();
        let mut last = None;
        while let Ok(ev) = erx.try_recv() {
            last = Some(ev);
        }
        assert!(matches!(last, Some(Event::Finished { cancelled: true, .. })), "{last:?}");
    }

    #[tokio::test]
    async fn interrupt_stops_a_long_query() {
        let (_f, db) = temp_db();
        let (etx, mut erx) = mpsc::unbounded_channel();
        let (_ctx, crx) = mpsc::unbounded_channel();
        let started = Instant::now();
        let fut = tokio::spawn(db.run("WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT count(*) FROM c".into(), 0, etx, crx, || {}));
        tokio::time::sleep(Duration::from_millis(200)).await;
        db.interrupt();
        tokio::time::timeout(Duration::from_secs(5), fut).await.unwrap().unwrap();
        assert!(started.elapsed() < Duration::from_secs(5));
        let mut evs = Vec::new();
        while let Ok(ev) = erx.try_recv() {
            evs.push(ev);
        }
        assert!(errors(&evs).is_empty(), "{:?}", errors(&evs));
        assert!(matches!(evs.last(), Some(Event::Finished { cancelled: true, .. })), "{evs:?}");
        // The connection still works afterwards.
        let (_, rows) = rows_of(&run_all(&db, "SELECT 1", 0).await);
        assert_eq!(rows.len(), 1);
    }

    #[tokio::test]
    async fn catalog_and_objects() {
        let (_f, db) = temp_db();
        run_all(&db, SCHEMA, 0).await;
        run_all(&db, "ATTACH ':memory:' AS aux; CREATE TABLE aux.notes (id INTEGER PRIMARY KEY, body TEXT) WITHOUT ROWID", 0).await;
        let schemas = db.schemas().await.unwrap();
        let names: Vec<&str> = schemas.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["main", "aux"]);
        assert_eq!(schemas[0].label, db.label());
        assert!(schemas[0].label.ends_with(".db"));

        let cat = db.catalog().await.unwrap();
        assert_eq!(cat.current.as_deref(), Some("main"));
        let names: Vec<&str> = cat.tables_of(None).iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["albums", "artists", "log", "v_albums"]);
        assert!(cat.table(None, "V_ALBUMS").unwrap().is_view);
        assert_eq!(cat.table(None, "v_albums").unwrap().columns.len(), 2);
        assert!(cat.table(Some("aux"), "notes").is_some());
        let artists = cat.table(None, "artists").unwrap();
        let keys: Vec<(&str, &str, bool)> = artists.columns.iter().map(|c| (c.name.as_str(), c.key.as_str(), c.nullable)).collect();
        assert_eq!(keys, [("id", "PRI", false), ("name", "UNI", false), ("born", "", true)]);
        assert_eq!(artists.columns[2].column_type, "DATE");
        assert_eq!(artists.columns[2].comment, "DEFAULT '1900-01-01'");

        let objs = db.objects("main").await.unwrap();
        let albums = objs.iter().find(|t| t.table.name == "albums").unwrap();
        let cols: Vec<(&str, &str)> = albums.table.columns.iter().map(|c| (c.name.as_str(), c.key.as_str())).collect();
        assert_eq!(cols, [("id", "PRI"), ("artist_id", "MUL"), ("title", "MUL"), ("cover", ""), ("price", ""), ("total", "")]);
        assert_eq!(albums.table.columns[5].comment, "GENERATED VIRTUAL");
        assert_eq!(albums.indexes.len(), 1);
        assert_eq!(albums.indexes[0].name, "albums_title");
        assert_eq!(albums.indexes[0].columns, ["title"]);
        assert!(albums.indexes[0].sql.as_deref().unwrap().starts_with("CREATE INDEX"));
        assert_eq!(albums.foreign_keys, [ForeignKey { id: 0, table: "artists".into(), from: vec!["artist_id".into()], to: vec!["id".into()], on_update: "NO ACTION".into(), on_delete: "CASCADE".into() }]);
        assert_eq!(albums.triggers.len(), 1);
        assert_eq!(albums.triggers[0].0, "albums_ai");
        let artists = objs.iter().find(|t| t.table.name == "artists").unwrap();
        assert!(artists.indexes.iter().any(|i| i.unique && i.origin == "u" && i.columns == ["name"] && i.sql.is_none()));
        let notes = db.objects("aux").await.unwrap();
        assert!(notes[0].without_rowid);
    }

    #[tokio::test]
    async fn read_only_modes() {
        let (f, db) = temp_db();
        run_all(&db, SCHEMA, 0).await;
        drop(db);
        let ro = Sqlite::open(&f.0, OpenMode::ReadOnly).unwrap();
        assert!(ro.read_only);
        let ev = run_all(&ro, "INSERT INTO log VALUES ('x')", 0).await;
        assert!(errors(&ev)[0].contains("readonly"), "{:?}", errors(&ev));
        assert_eq!(rows_of(&run_all(&ro, "SELECT count(*) FROM artists", 0).await).1.len(), 1);
        drop(ro);
        // query_only: refused until lifted.
        let rw = Sqlite::open(&f.0, OpenMode::ReadWrite).unwrap();
        rw.set_query_only(true).await.unwrap();
        assert_eq!(errors(&run_all(&rw, "DELETE FROM log", 0).await).len(), 1);
        rw.set_query_only(false).await.unwrap();
        assert!(errors(&run_all(&rw, "DELETE FROM log", 0).await).is_empty());
        // Missing file, not a database.
        assert!(Sqlite::open(f.0.with_extension("absent"), OpenMode::ReadWrite).is_err());
        let junk = TempFile(f.0.with_extension("txt"));
        std::fs::write(&junk.0, "pas une base de données, mais un texte assez long").unwrap();
        assert!(!is_sqlite_file(&junk.0));
        assert!(Sqlite::open(&junk.0, OpenMode::ReadWrite).is_err());
    }

    #[test]
    fn reals_and_affinity() {
        assert_eq!(real_text(3.0), "3.0");
        assert_eq!(real_text(0.1), "0.1");
        assert_eq!(real_text(-2.5e300), "-2.5e300");
        assert_eq!(affinity("VARCHAR(20)"), (false, false));
        assert_eq!(affinity("BIGINT"), (true, false));
        assert_eq!(affinity("DECIMAL(10,2)"), (true, false));
        assert_eq!(affinity("BLOB"), (false, true));
        assert_eq!(intern("Text"), intern("TEXT"));
    }
}
