//! A live server: the tunnel if any, a pool for side work (schema, kills, dumps), and query
//! execution that streams rows in chunks, pausing after the row limit until asked for more.

use std::sync::Arc;
use std::time::{Duration, Instant};

use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Opts, OptsBuilder, Pool, PoolConstraints, PoolOpts, Row, SslOpts, Value};
use mysql_async::consts::{ColumnFlags, ColumnType};
use tokio::sync::{Mutex, mpsc};

use crate::catalog::{Column, Table};
use crate::config::{Connection, Tls};
use crate::ssh::{self, SshSecrets, Tunnel};

pub type Result<T> = std::result::Result<T, String>;

fn e(err: impl std::fmt::Display) -> String {
    err.to_string()
}

pub struct Server {
    pub opts: Opts,
    pool: Pool,
    _tunnel: Option<Tunnel>,
    pub version: String,
    pub is_mariadb: bool,
}

impl Drop for Server {
    fn drop(&mut self) {
        let pool = self.pool.clone();
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move {
                let _ = pool.disconnect().await;
            });
        }
    }
}

pub fn opts_for(conn: &Connection, password: Option<&str>, host: &str, port: u16) -> Opts {
    let mut b = OptsBuilder::default()
        .ip_or_hostname(host)
        .tcp_port(port)
        .user(Some(conn.user.clone()))
        .pass(password.map(str::to_string))
        .db_name(conn.database.clone())
        .prefer_socket(false)
        .tcp_nodelay(true)
        .stmt_cache_size(0)
        .wait_timeout(Some(28_800))
        .init(vec!["SET NAMES utf8mb4"]);
    b = match conn.tls {
        Tls::Off => b.ssl_opts(None::<SslOpts>),
        Tls::Required => b.ssl_opts(Some(SslOpts::default())),
        Tls::Unverified => b.ssl_opts(Some(SslOpts::default().with_danger_accept_invalid_certs(true).with_danger_skip_domain_validation(true))),
    };
    b.into()
}

impl Server {
    pub async fn connect(conn: &Connection, password: Option<String>, ssh_secrets: SshSecrets) -> Result<Self> {
        let (tunnel, host, port) = match &conn.ssh {
            Some(s) => {
                let t = ssh::open(s, &ssh_secrets, &conn.host, conn.port).await?;
                let p = t.local_port;
                (Some(t), "127.0.0.1".to_string(), p)
            }
            None => (None, conn.host.clone(), conn.port),
        };
        let opts = opts_for(conn, password.as_deref(), &host, port);
        let mut first = tokio::time::timeout(Duration::from_secs(20), Conn::new(opts.clone()))
            .await
            .map_err(|_| format!("{}:{} : délai de connexion dépassé", conn.host, conn.port))?
            .map_err(e)?;
        let version: String = first.query_first("SELECT VERSION()").await.map_err(e)?.unwrap_or_default();
        let is_mariadb = version.to_lowercase().contains("mariadb");
        let pool_opts = PoolOpts::default().with_constraints(PoolConstraints::new(0, 32).unwrap()).with_inactive_connection_ttl(Duration::from_secs(120));
        let pool = Pool::new(OptsBuilder::from_opts(opts.clone()).pool_opts(pool_opts));
        drop(first);
        Ok(Self { opts, pool, _tunnel: tunnel, version, is_mariadb })
    }

    /// A connection of its own (the editor's, a dump worker's).
    pub async fn new_conn(&self) -> Result<Conn> {
        Conn::new(self.opts.clone()).await.map_err(e)
    }

    pub async fn pooled(&self) -> Result<Conn> {
        self.pool.get_conn().await.map_err(e)
    }

    pub async fn databases(&self) -> Result<Vec<String>> {
        let mut c = self.pooled().await?;
        c.query("SHOW DATABASES").await.map_err(e)
    }

    /// Tables, views and their columns, in two queries.
    pub async fn tables(&self, db: &str) -> Result<Vec<Table>> {
        let mut c = self.pooled().await?;
        let tables: Vec<(String, String, Option<u64>)> = c
            .exec("SELECT TABLE_NAME, TABLE_TYPE, TABLE_ROWS FROM information_schema.TABLES WHERE TABLE_SCHEMA = ? ORDER BY TABLE_NAME", (db,))
            .await
            .map_err(e)?;
        let cols: Vec<(String, String, String, String, String, String, Option<String>, String)> = c
            .exec(
                "SELECT TABLE_NAME, COLUMN_NAME, COLUMN_TYPE, COLUMN_KEY, IS_NULLABLE, COLUMN_COMMENT, COLUMN_DEFAULT, EXTRA FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = ? ORDER BY TABLE_NAME, ORDINAL_POSITION",
                (db,),
            )
            .await
            .map_err(e)?;
        let mut out: Vec<Table> = tables
            .into_iter()
            .map(|(name, kind, rows)| Table { name, is_view: kind.contains("VIEW"), rows_estimate: rows, columns: Vec::new() })
            .collect();
        let index: std::collections::HashMap<String, usize> = out.iter().enumerate().map(|(i, t)| (t.name.clone(), i)).collect();
        for (table, name, column_type, key, nullable, comment, default, extra) in cols {
            if let Some(&i) = index.get(&table) {
                out[i].columns.push(Column { name, column_type, key, nullable: nullable == "YES", comment, default, extra });
            }
        }
        Ok(out)
    }

    /// Stops what `conn_id` is running (KILL QUERY), from another connection.
    pub async fn kill_query(&self, conn_id: u32) -> Result<()> {
        let mut c = self.pooled().await?;
        c.query_drop(format!("KILL QUERY {conn_id}")).await.map_err(e)
    }
}

/// A column of a result.
#[derive(Clone, Debug, Default)]
pub struct ColumnInfo {
    pub name: String,
    pub table: String,
    /// The column's own name in its table (`name` may be an alias); empty for an expression.
    pub org_name: String,
    /// The database of `table`.
    pub schema: String,
    pub type_name: &'static str,
    /// Right-aligned, unquoted in SQL.
    pub numeric: bool,
    pub binary: bool,
    pub primary: bool,
}

fn type_name(t: ColumnType, binary: bool) -> &'static str {
    use ColumnType::*;
    match t {
        MYSQL_TYPE_TINY => "tinyint",
        MYSQL_TYPE_SHORT => "smallint",
        MYSQL_TYPE_INT24 => "mediumint",
        MYSQL_TYPE_LONG => "int",
        MYSQL_TYPE_LONGLONG => "bigint",
        MYSQL_TYPE_DECIMAL | MYSQL_TYPE_NEWDECIMAL => "decimal",
        MYSQL_TYPE_FLOAT => "float",
        MYSQL_TYPE_DOUBLE => "double",
        MYSQL_TYPE_YEAR => "year",
        MYSQL_TYPE_DATE | MYSQL_TYPE_NEWDATE => "date",
        MYSQL_TYPE_TIME | MYSQL_TYPE_TIME2 => "time",
        MYSQL_TYPE_DATETIME | MYSQL_TYPE_DATETIME2 => "datetime",
        MYSQL_TYPE_TIMESTAMP | MYSQL_TYPE_TIMESTAMP2 => "timestamp",
        MYSQL_TYPE_BIT => "bit",
        MYSQL_TYPE_JSON => "json",
        MYSQL_TYPE_ENUM => "enum",
        MYSQL_TYPE_SET => "set",
        MYSQL_TYPE_GEOMETRY => "geometry",
        MYSQL_TYPE_TINY_BLOB | MYSQL_TYPE_MEDIUM_BLOB | MYSQL_TYPE_LONG_BLOB | MYSQL_TYPE_BLOB => {
            if binary {
                "blob"
            } else {
                "text"
            }
        }
        MYSQL_TYPE_VAR_STRING | MYSQL_TYPE_VARCHAR => {
            if binary {
                "varbinary"
            } else {
                "varchar"
            }
        }
        MYSQL_TYPE_STRING => {
            if binary {
                "binary"
            } else {
                "char"
            }
        }
        MYSQL_TYPE_NULL => "null",
        _ => "?",
    }
}

pub fn is_numeric(t: ColumnType) -> bool {
    use ColumnType::*;
    matches!(t, MYSQL_TYPE_TINY | MYSQL_TYPE_SHORT | MYSQL_TYPE_INT24 | MYSQL_TYPE_LONG | MYSQL_TYPE_LONGLONG | MYSQL_TYPE_DECIMAL | MYSQL_TYPE_NEWDECIMAL | MYSQL_TYPE_FLOAT | MYSQL_TYPE_DOUBLE | MYSQL_TYPE_YEAR)
}

/// Binary data: the binary character set, except JSON (MySQL gives it charset 63 too).
pub fn is_binary(c: &mysql_async::Column) -> bool {
    c.character_set() == 63 && !matches!(c.column_type(), ColumnType::MYSQL_TYPE_JSON) && !is_numeric(c.column_type()) && !matches!(c.column_type(), ColumnType::MYSQL_TYPE_DATE | ColumnType::MYSQL_TYPE_DATETIME | ColumnType::MYSQL_TYPE_DATETIME2 | ColumnType::MYSQL_TYPE_TIMESTAMP | ColumnType::MYSQL_TYPE_TIMESTAMP2 | ColumnType::MYSQL_TYPE_TIME | ColumnType::MYSQL_TYPE_TIME2 | ColumnType::MYSQL_TYPE_NEWDATE)
}

pub fn column_info(c: &mysql_async::Column) -> ColumnInfo {
    let binary = is_binary(c) || c.column_type() == ColumnType::MYSQL_TYPE_BIT;
    ColumnInfo {
        name: c.name_str().into_owned(),
        table: c.org_table_str().into_owned(),
        org_name: c.org_name_str().into_owned(),
        schema: c.schema_str().into_owned(),
        type_name: type_name(c.column_type(), binary),
        numeric: is_numeric(c.column_type()),
        binary,
        primary: c.flags().contains(ColumnFlags::PRI_KEY_FLAG),
    }
}

/// Rows as one text buffer and cell boundaries: 4 bytes per cell besides the text itself.
#[derive(Clone, Debug, Default)]
pub struct Cells {
    pub width: usize,
    text: String,
    /// End of each cell in `text`; a NULL is an empty cell with its bit set.
    ends: Vec<u32>,
    nulls: Vec<u64>,
}

/// Longest text kept per cell.
pub const CELL_MAX: usize = 64 * 1024;

impl Cells {
    pub fn new(width: usize) -> Self {
        Self { width, ..Default::default() }
    }

    pub fn rows(&self) -> usize {
        if self.width == 0 { 0 } else { self.ends.len() / self.width }
    }

    pub fn get(&self, row: usize, col: usize) -> Option<&str> {
        let i = row * self.width + col;
        if self.nulls.get(i / 64).is_some_and(|w| w >> (i % 64) & 1 == 1) {
            return None;
        }
        let start = if i == 0 { 0 } else { self.ends[i - 1] as usize };
        Some(&self.text[start..self.ends[i] as usize])
    }

    pub fn push_null(&mut self) {
        let i = self.ends.len();
        if self.nulls.len() <= i / 64 {
            self.nulls.resize(i / 64 + 1, 0);
        }
        self.nulls[i / 64] |= 1 << (i % 64);
        self.ends.push(self.text.len() as u32);
    }

    pub fn push_text(&mut self, s: &str) {
        let cut = if s.len() > CELL_MAX {
            let mut k = CELL_MAX;
            while !s.is_char_boundary(k) {
                k -= 1;
            }
            &s[..k]
        } else {
            s
        };
        self.text.push_str(cut);
        if cut.len() < s.len() {
            self.text.push('…');
        }
        if self.nulls.len() <= self.ends.len() / 64 {
            self.nulls.resize(self.ends.len() / 64 + 1, 0);
        }
        self.ends.push(self.text.len() as u32);
    }

    /// A value in full, past CELL_MAX: for exports that stream a whole result.
    pub fn push_value_full(&mut self, v: &Value, binary: bool) {
        match v {
            Value::Bytes(b) if !binary => match std::str::from_utf8(b) {
                Ok(s) => self.push_untruncated(s),
                Err(_) => self.push_value(v, binary),
            },
            Value::Bytes(b) => {
                let mut s = String::with_capacity(2 + b.len() * 2);
                s.push_str("0x");
                for byte in b {
                    use std::fmt::Write;
                    let _ = write!(s, "{byte:02X}");
                }
                self.push_untruncated(&s);
            }
            other => self.push_value(other, binary),
        }
    }

    fn push_untruncated(&mut self, s: &str) {
        self.text.push_str(s);
        if self.nulls.len() <= self.ends.len() / 64 {
            self.nulls.resize(self.ends.len() / 64 + 1, 0);
        }
        self.ends.push(self.text.len() as u32);
    }

    /// Keeps the first `rows` rows (rows added for editing, given up).
    pub fn truncate_rows(&mut self, rows: usize) {
        let n = rows * self.width;
        if n >= self.ends.len() {
            return;
        }
        self.text.truncate(if n == 0 { 0 } else { self.ends[n - 1] as usize });
        self.ends.truncate(n);
        self.nulls.truncate(n.div_ceil(64));
        if let Some(last) = self.nulls.last_mut().filter(|_| n % 64 != 0) {
            *last &= (1u64 << (n % 64)) - 1;
        }
    }

    /// Whether a cell's text was cut at CELL_MAX (or a binary value shortened).
    pub fn is_cut(&self, row: usize, col: usize) -> bool {
        self.get(row, col).is_some_and(|s| s.len() >= CELL_MAX / 2 && s.ends_with('…'))
    }

    pub fn push_value(&mut self, v: &Value, binary: bool) {
        match v {
            Value::NULL => self.push_null(),
            Value::Bytes(b) => match std::str::from_utf8(b) {
                Ok(s) if !binary => self.push_text(s),
                _ => {
                    let shown = b.len().min(CELL_MAX / 2 - 2);
                    let mut s = String::with_capacity(2 + shown * 2);
                    s.push_str("0x");
                    for byte in &b[..shown] {
                        use std::fmt::Write;
                        let _ = write!(s, "{byte:02X}");
                    }
                    if shown < b.len() {
                        s.push('…');
                    }
                    self.push_text(&s);
                }
            },
            other => self.push_text(&other.as_sql(true).trim_matches('\'').to_string()),
        }
    }

    /// Appends another chunk of the same width.
    pub fn extend(&mut self, other: Cells) {
        let base = self.text.len() as u32;
        let first = self.ends.len();
        self.text.push_str(&other.text);
        self.ends.extend(other.ends.iter().map(|e| e + base));
        let total = self.ends.len();
        self.nulls.resize(total.div_ceil(64), 0);
        for j in 0..(total - first) {
            if other.nulls.get(j / 64).is_some_and(|w| w >> (j % 64) & 1 == 1) {
                let i = first + j;
                self.nulls[i / 64] |= 1 << (i % 64);
            }
        }
    }

    pub fn bytes(&self) -> usize {
        self.text.len() + self.ends.len() * 4
    }
}

/// What a running statement reports, in order.
#[derive(Debug)]
pub enum Event {
    /// A result set begins.
    Columns(Vec<ColumnInfo>),
    Rows(Cells),
    /// The row limit is reached: more may follow on `Control::More`.
    Paused { rows: usize },
    /// A result (set or count) is complete.
    ResultDone { affected: u64, last_insert_id: Option<u64>, info: String, warnings: u16 },
    Error(String),
    /// The statement is over.
    Finished { elapsed: Duration, cancelled: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    /// Another `limit` rows.
    More,
    /// Everything that is left.
    All,
    /// Stop: the rest is thrown away (KILL QUERY sent by the caller for speed).
    Stop,
}

/// Runs `sql` on `conn`, streaming rows by chunks of `chunk`, pausing every `limit` rows.
pub async fn run(conn: Arc<Mutex<Conn>>, sql: String, limit: usize, events: mpsc::UnboundedSender<Event>, mut control: mpsc::UnboundedReceiver<Control>, notify: impl Fn() + Send + 'static) {
    let started = Instant::now();
    let send = |ev: Event| {
        let _ = events.send(ev);
        notify();
    };
    let mut guard = conn.lock().await;
    let mut cancelled = false;
    let mut result = match guard.query_iter(sql).await {
        Ok(r) => r,
        Err(err) => {
            send(Event::Error(err.to_string()));
            send(Event::Finished { elapsed: started.elapsed(), cancelled });
            return;
        }
    };
    let mut unlimited = limit == 0;
    // One pass per result set: `columns()` is the pending set's, None when all are read.
    'sets: while let Some(columns) = result.columns() {
        if columns.is_empty() {
            // An OK packet (UPDATE, SET…): its counts are the connection's last ones.
            send(Event::ResultDone { affected: result.affected_rows(), last_insert_id: result.last_insert_id(), info: result.info().into_owned(), warnings: result.warnings() });
            if let Err(err) = result.next().await {
                send(Event::Error(err.to_string()));
                break;
            }
            continue;
        }
        let infos: Vec<ColumnInfo> = columns.iter().map(column_info).collect();
        let binary: Vec<bool> = infos.iter().map(|c| c.binary).collect();
        send(Event::Columns(infos));
        let mut cells = Cells::new(binary.len());
        let mut count = 0usize;
        let mut last_flush = Instant::now();
        let mut skipping = false;
        loop {
            // At the end of a set, `next` also steps to the following one.
            let row: Option<Row> = match result.next().await {
                Ok(r) => r,
                Err(err) => {
                    if !skipping {
                        send(Event::Error(err.to_string()));
                    }
                    break 'sets;
                }
            };
            let Some(row) = row else { break };
            if skipping {
                continue;
            }
            for (i, b) in binary.iter().enumerate() {
                cells.push_value(row.as_ref(i).unwrap_or(&Value::NULL), *b);
            }
            count += 1;
            // Chunks: the first rows fast, then by size or time.
            if cells.rows() >= 2000 || (count <= 200 && cells.rows() >= 50) || last_flush.elapsed() > Duration::from_millis(100) {
                send(Event::Rows(std::mem::replace(&mut cells, Cells::new(binary.len()))));
                last_flush = Instant::now();
            }
            if !unlimited && count % limit == 0 {
                if cells.rows() > 0 {
                    send(Event::Rows(std::mem::replace(&mut cells, Cells::new(binary.len()))));
                }
                send(Event::Paused { rows: count });
                match control.recv().await {
                    Some(Control::More) => {}
                    Some(Control::All) => unlimited = true,
                    Some(Control::Stop) | None => {
                        cancelled = true;
                        skipping = true;
                    }
                }
            }
        }
        if cells.rows() > 0 {
            send(Event::Rows(cells));
        }
        send(Event::ResultDone { affected: 0, last_insert_id: None, info: String::new(), warnings: 0 });
    }
    drop(result);
    send(Event::Finished { elapsed: started.elapsed(), cancelled });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_store_and_extend() {
        let mut a = Cells::new(2);
        a.push_text("1");
        a.push_null();
        a.push_text("été");
        a.push_text("");
        let mut b = Cells::new(2);
        b.push_null();
        b.push_text("x");
        a.extend(b);
        assert_eq!(a.rows(), 3);
        assert_eq!(a.get(0, 0), Some("1"));
        assert_eq!(a.get(0, 1), None);
        assert_eq!(a.get(1, 0), Some("été"));
        assert_eq!(a.get(1, 1), Some(""));
        assert_eq!(a.get(2, 0), None);
        assert_eq!(a.get(2, 1), Some("x"));
    }

    #[test]
    fn truncate_rows_keeps_nulls() {
        let mut a = Cells::new(2);
        for i in 0..70 {
            a.push_text(&i.to_string());
            a.push_null();
        }
        a.truncate_rows(40);
        assert_eq!(a.rows(), 40);
        assert_eq!(a.get(39, 0), Some("39"));
        assert_eq!(a.get(39, 1), None);
        a.push_text("x");
        a.push_text("y");
        assert_eq!(a.get(40, 1), Some("y"));
    }

    #[test]
    fn binary_as_hex() {
        let mut c = Cells::new(1);
        c.push_value(&Value::Bytes(vec![0xff, 0x00]), true);
        assert_eq!(c.get(0, 0), Some("0xFF00"));
    }
}
