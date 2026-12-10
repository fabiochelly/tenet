//! Dumps in mysqldump's format, fast: tables are spread over parallel connections, each table
//! is written (and compressed) by its own thread while rows arrive, into a part file; the parts
//! are then joined in name order. A compressed output is a chain of zstd frames or gzip members,
//! one per part, which every zstd or gzip reader takes as one stream.
//!
//! Each connection reads in a consistent snapshot of its own; with one worker, the whole dump
//! is one snapshot.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use flate2::Compression;
use flate2::write::GzEncoder;
use mysql_async::Value;
use mysql_async::prelude::Queryable;

use crate::db::{Server, is_binary, is_numeric};
use crate::sql::complete::quote_ident;

#[derive(Clone, Debug)]
pub struct DumpOptions {
    pub database: String,
    /// None: every table and view.
    pub tables: Option<Vec<String>>,
    pub structure: bool,
    pub data: bool,
    /// DROP … IF EXISTS before each CREATE.
    pub drop: bool,
    pub views: bool,
    pub triggers: bool,
    pub routines: bool,
    /// CREATE DATABASE and USE at the top.
    pub create_database: bool,
    /// DEFINER=… removed from views, triggers and routines.
    pub strip_definer: bool,
    pub workers: usize,
    pub insert_rows: usize,
    pub insert_bytes: usize,
    pub compression: Compress,
}

impl DumpOptions {
    pub fn new(database: &str) -> Self {
        Self {
            database: database.to_string(),
            tables: None,
            structure: true,
            data: true,
            drop: true,
            views: true,
            triggers: true,
            routines: true,
            create_database: false,
            strip_definer: true,
            workers: 6,
            insert_rows: 1000,
            insert_bytes: 1 << 20,
            compression: Compress::Zstd(3),
        }
    }
}

/// How a dump is compressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compress {
    None,
    /// Level 1–9.
    Gzip(u32),
    /// Level 1–19; 3 compresses better than gzip -6, several times faster.
    Zstd(i32),
}

impl Compress {
    /// The file name's ending: `.sql.zst`, `.sql.gz`, `.sql`.
    pub fn extension(self) -> &'static str {
        match self {
            Compress::None => ".sql",
            Compress::Gzip(_) => ".sql.gz",
            Compress::Zstd(_) => ".sql.zst",
        }
    }
}

#[derive(Debug, Default)]
pub struct Progress {
    pub tables_total: AtomicUsize,
    pub tables_done: AtomicUsize,
    pub rows: AtomicU64,
    /// Rows expected, from the server's estimates.
    pub rows_estimate: AtomicU64,
    /// SQL bytes produced (before compression).
    pub bytes: AtomicU64,
    pub current: Mutex<Vec<String>>,
}

#[derive(Debug, Clone)]
pub struct DumpReport {
    pub tables: usize,
    pub rows: u64,
    pub sql_bytes: u64,
    pub file_bytes: u64,
    pub elapsed: Duration,
}

/// `s` as a MySQL string literal body, escaped as mysqldump does.
pub fn escape_into(out: &mut Vec<u8>, s: &[u8]) {
    out.reserve(s.len() + 2);
    let mut last = 0;
    for (i, &b) in s.iter().enumerate() {
        let rep: &[u8] = match b {
            0 => b"\\0",
            b'\n' => b"\\n",
            b'\r' => b"\\r",
            b'\\' => b"\\\\",
            b'\'' => b"\\'",
            b'"' => b"\\\"",
            0x1a => b"\\Z",
            _ => continue,
        };
        out.extend_from_slice(&s[last..i]);
        out.extend_from_slice(rep);
        last = i + 1;
    }
    out.extend_from_slice(&s[last..]);
}

const HEX: &[u8; 16] = b"0123456789ABCDEF";

fn hex_into(out: &mut Vec<u8>, s: &[u8]) {
    if s.is_empty() {
        out.extend_from_slice(b"''");
        return;
    }
    out.reserve(2 + s.len() * 2);
    out.extend_from_slice(b"0x");
    for &b in s {
        out.push(HEX[(b >> 4) as usize]);
        out.push(HEX[(b & 15) as usize]);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Literal {
    Number,
    Text,
    Hex,
}

fn value_into(out: &mut Vec<u8>, v: &Value, kind: Literal) {
    match v {
        Value::NULL => out.extend_from_slice(b"NULL"),
        Value::Bytes(b) => match kind {
            Literal::Number => out.extend_from_slice(b),
            Literal::Hex => hex_into(out, b),
            Literal::Text => {
                out.push(b'\'');
                escape_into(out, b);
                out.push(b'\'');
            }
        },
        other => out.extend_from_slice(other.as_sql(false).as_bytes()),
    }
}

/// Removes `DEFINER=`u`@`h`` (and the `SQL SECURITY DEFINER` stays, harmlessly).
pub fn strip_definer(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut rest = sql;
    while let Some(at) = rest.find("DEFINER=") {
        out.push_str(&rest[..at]);
        let mut tail = &rest[at + "DEFINER=".len()..];
        // user@host, each part quoted or bare.
        for part in 0..2 {
            if let Some(q) = tail.chars().next().filter(|c| matches!(c, '`' | '\'' | '"')) {
                let end = tail[1..].find(q).map_or(tail.len(), |k| k + 2);
                tail = &tail[end..];
            } else {
                let end = tail.find(|c: char| c == '@' || c.is_whitespace()).unwrap_or(tail.len());
                tail = &tail[end..];
            }
            if part == 0 {
                tail = tail.strip_prefix('@').unwrap_or(tail);
            }
        }
        rest = tail.trim_start();
    }
    out.push_str(rest);
    out
}

/// A part file being written by its own thread: bytes go through a bounded channel, so a
/// slow disk or a busy compressor slows the reader instead of filling memory.
struct PartWriter {
    tx: Option<std::sync::mpsc::SyncSender<Vec<u8>>>,
    thread: Option<std::thread::JoinHandle<std::io::Result<()>>>,
}

impl PartWriter {
    fn create(path: &Path, compression: Compress) -> std::io::Result<Self> {
        let file = File::create(path)?;
        let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(16);
        let thread = std::thread::spawn(move || -> std::io::Result<()> {
            let buf = BufWriter::with_capacity(1 << 20, file);
            match compression {
                Compress::Zstd(level) => {
                    let mut z = zstd::stream::write::Encoder::new(buf, level)?;
                    for chunk in rx {
                        z.write_all(&chunk)?;
                    }
                    z.finish()?.flush()
                }
                Compress::Gzip(level) => {
                    let mut gz = GzEncoder::new(buf, Compression::new(level));
                    for chunk in rx {
                        gz.write_all(&chunk)?;
                    }
                    gz.finish()?.flush()
                }
                Compress::None => {
                    let mut w = buf;
                    for chunk in rx {
                        w.write_all(&chunk)?;
                    }
                    w.flush()
                }
            }
        });
        Ok(Self { tx: Some(tx), thread: Some(thread) })
    }

    fn send(&self, chunk: Vec<u8>) -> Result<(), String> {
        self.tx.as_ref().unwrap().send(chunk).map_err(|_| "écriture interrompue".to_string())
    }

    fn finish(mut self) -> Result<(), String> {
        drop(self.tx.take());
        self.thread.take().unwrap().join().map_err(|_| "écriture : panique".to_string())?.map_err(|e| e.to_string())
    }
}

#[derive(Clone, Debug)]
struct TableJob {
    index: usize,
    name: String,
    size: u64,
}

fn header(server: &Server, opts: &DumpOptions) -> String {
    let mut h = String::new();
    h.push_str(&format!("-- Tenet {} — dump de {}\n-- Serveur : {}\n-- Date : {}\n\n", env!("CARGO_PKG_VERSION"), quote_ident(&opts.database), server.version, now_text()));
    h.push_str(
        "/*!40101 SET @OLD_CHARACTER_SET_CLIENT=@@CHARACTER_SET_CLIENT */;\n\
         /*!40101 SET @OLD_CHARACTER_SET_RESULTS=@@CHARACTER_SET_RESULTS */;\n\
         /*!40101 SET @OLD_COLLATION_CONNECTION=@@COLLATION_CONNECTION */;\n\
         /*!40101 SET NAMES utf8mb4 */;\n\
         /*!40103 SET @OLD_TIME_ZONE=@@TIME_ZONE */;\n\
         /*!40103 SET TIME_ZONE='+00:00' */;\n\
         /*!40014 SET @OLD_UNIQUE_CHECKS=@@UNIQUE_CHECKS, UNIQUE_CHECKS=0 */;\n\
         /*!40014 SET @OLD_FOREIGN_KEY_CHECKS=@@FOREIGN_KEY_CHECKS, FOREIGN_KEY_CHECKS=0 */;\n\
         /*!40101 SET @OLD_SQL_MODE=@@SQL_MODE, SQL_MODE='NO_AUTO_VALUE_ON_ZERO' */;\n\
         /*!40111 SET @OLD_SQL_NOTES=@@SQL_NOTES, SQL_NOTES=0 */;\n\n",
    );
    if opts.create_database {
        let db = quote_ident(&opts.database);
        h.push_str(&format!("CREATE DATABASE /*!32312 IF NOT EXISTS*/ {db};\nUSE {db};\n\n"));
    }
    h
}

const FOOTER: &str = "\n/*!40103 SET TIME_ZONE=@OLD_TIME_ZONE */;\n\
/*!40101 SET SQL_MODE=@OLD_SQL_MODE */;\n\
/*!40014 SET FOREIGN_KEY_CHECKS=@OLD_FOREIGN_KEY_CHECKS */;\n\
/*!40014 SET UNIQUE_CHECKS=@OLD_UNIQUE_CHECKS */;\n\
/*!40101 SET CHARACTER_SET_CLIENT=@OLD_CHARACTER_SET_CLIENT */;\n\
/*!40101 SET CHARACTER_SET_RESULTS=@OLD_CHARACTER_SET_RESULTS */;\n\
/*!40101 SET COLLATION_CONNECTION=@OLD_COLLATION_CONNECTION */;\n\
/*!40111 SET SQL_NOTES=@OLD_SQL_NOTES */;\n\n-- Dump terminé\n";

fn now_text() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    // Civil date from days since 1970 (UTC), without a date crate.
    let days = (secs / 86_400) as i64;
    let (h, m, s) = ((secs % 86_400) / 3600, (secs % 3600) / 60, secs % 60);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(mo <= 2);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{m:02}:{s:02} UTC")
}

async fn session_setup(conn: &mut mysql_async::Conn) -> Result<(), String> {
    for q in [
        "SET SESSION TIME_ZONE='+00:00'",
        "SET SESSION net_write_timeout=3600",
        "SET SESSION net_read_timeout=3600",
        "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ",
        "START TRANSACTION WITH CONSISTENT SNAPSHOT",
    ] {
        conn.query_drop(q).await.map_err(|e| format!("{q} : {e}"))?;
    }
    Ok(())
}

/// One table's part: structure then rows.
async fn dump_table(conn: &mut mysql_async::Conn, opts: &DumpOptions, job: &TableJob, part: &Path, progress: &Progress, cancel: &AtomicBool) -> Result<(), String> {
    let db = quote_ident(&opts.database);
    let t = quote_ident(&job.name);
    let writer = PartWriter::create(part, opts.compression).map_err(|e| e.to_string())?;
    let mut out: Vec<u8> = Vec::with_capacity(opts.insert_bytes + 64 * 1024);
    let result = async {
        if opts.structure {
            let row: Option<(String, String)> = conn.query_first(format!("SHOW CREATE TABLE {db}.{t}")).await.map_err(|e| format!("{} : {e}", job.name))?;
            let (_, create) = row.ok_or_else(|| format!("{} : SHOW CREATE TABLE vide", job.name))?;
            out.extend_from_slice(format!("--\n-- Table {t}\n--\n\n").as_bytes());
            if opts.drop {
                out.extend_from_slice(format!("DROP TABLE IF EXISTS {t};\n").as_bytes());
            }
            out.extend_from_slice(create.as_bytes());
            out.extend_from_slice(b";\n\n");
        }
        if opts.data {
            // Generated columns cannot be inserted: list the others.
            let cols: Vec<(String, String)> = conn
                .exec("SELECT COLUMN_NAME, EXTRA FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? ORDER BY ORDINAL_POSITION", (&opts.database, &job.name))
                .await
                .map_err(|e| e.to_string())?;
            let generated = cols.iter().any(|(_, extra)| extra.to_ascii_uppercase().contains("GENERATED"));
            let (select, insert_head) = if generated {
                let list: Vec<String> = cols.iter().filter(|(_, x)| !x.to_ascii_uppercase().contains("GENERATED")).map(|(c, _)| quote_ident(c)).collect();
                let list = list.join(",");
                (format!("SELECT {list} FROM {db}.{t}"), format!("INSERT INTO {t} ({list}) VALUES "))
            } else {
                (format!("SELECT * FROM {db}.{t}"), format!("INSERT INTO {t} VALUES "))
            };
            out.extend_from_slice(format!("/*!40000 ALTER TABLE {t} DISABLE KEYS */;\n").as_bytes());
            let mut result = conn.query_iter(select).await.map_err(|e| format!("{} : {e}", job.name))?;
            let kinds: Vec<Literal> = result
                .columns()
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .map(|c| {
                    if is_numeric(c.column_type()) {
                        Literal::Number
                    } else if is_binary(c) || c.column_type() == mysql_async::consts::ColumnType::MYSQL_TYPE_BIT {
                        Literal::Hex
                    } else {
                        Literal::Text
                    }
                })
                .collect();
            let mut in_statement = 0usize;
            let mut statement_start = out.len();
            let mut rows_here = 0u64;
            while let Some(row) = result.next().await.map_err(|e| format!("{} : {e}", job.name))? {
                if in_statement == 0 {
                    statement_start = out.len();
                    out.extend_from_slice(insert_head.as_bytes());
                } else {
                    out.push(b',');
                }
                out.push(b'(');
                for (i, kind) in kinds.iter().enumerate() {
                    if i > 0 {
                        out.push(b',');
                    }
                    value_into(&mut out, row.as_ref(i).unwrap_or(&Value::NULL), *kind);
                }
                out.push(b')');
                in_statement += 1;
                rows_here += 1;
                if in_statement >= opts.insert_rows || out.len() - statement_start >= opts.insert_bytes {
                    out.extend_from_slice(b";\n");
                    in_statement = 0;
                    progress.rows.fetch_add(rows_here, Ordering::Relaxed);
                    rows_here = 0;
                    progress.bytes.fetch_add(out.len() as u64, Ordering::Relaxed);
                    writer.send(std::mem::replace(&mut out, Vec::with_capacity(opts.insert_bytes + 64 * 1024)))?;
                    if cancel.load(Ordering::Relaxed) {
                        return Err("annulé".to_string());
                    }
                }
            }
            if in_statement > 0 {
                out.extend_from_slice(b";\n");
            }
            progress.rows.fetch_add(rows_here, Ordering::Relaxed);
            out.extend_from_slice(format!("/*!40000 ALTER TABLE {t} ENABLE KEYS */;\n\n").as_bytes());
        }
        Ok(())
    }
    .await;
    progress.bytes.fetch_add(out.len() as u64, Ordering::Relaxed);
    let sent = writer.send(out);
    let finished = writer.finish();
    result?;
    sent?;
    finished
}

/// Views (dependencies first), triggers and routines: one part, written last.
async fn dump_objects(server: &Server, opts: &DumpOptions, views: &[String], part: &Path) -> Result<(), String> {
    let mut conn = server.new_conn().await?;
    let db = quote_ident(&opts.database);
    let mut out = String::new();
    let fix = |s: String| if opts.strip_definer { strip_definer(&s) } else { s };
    if opts.views && opts.structure && !views.is_empty() {
        let mut defs: Vec<(String, String)> = Vec::new();
        for v in views {
            let row: Option<(String, String, String, String)> = conn.query_first(format!("SHOW CREATE VIEW {db}.{}", quote_ident(v))).await.map_err(|e| format!("{v} : {e}"))?;
            if let Some((_, create, _, _)) = row {
                defs.push((v.clone(), fix(create)));
            }
        }
        // A view after the views it names.
        let mut ordered: Vec<(String, String)> = Vec::new();
        let mut left = defs;
        while !left.is_empty() {
            let before = left.len();
            let mut i = 0;
            while i < left.len() {
                let deps_ready = left.iter().enumerate().all(|(j, (other, _))| j == i || !left[i].1.contains(&format!("`{other}`")));
                if deps_ready {
                    ordered.push(left.remove(i));
                } else {
                    i += 1;
                }
            }
            if left.len() == before {
                ordered.append(&mut left);
            }
        }
        out.push_str("--\n-- Vues\n--\n\n");
        for (v, create) in ordered {
            if opts.drop {
                out.push_str(&format!("DROP TABLE IF EXISTS {0};\nDROP VIEW IF EXISTS {0};\n", quote_ident(&v)));
            }
            out.push_str(&create);
            out.push_str(";\n\n");
        }
    }
    if opts.triggers && opts.structure {
        let names: Vec<String> = conn
            .exec("SELECT TRIGGER_NAME FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = ? ORDER BY EVENT_OBJECT_TABLE, ACTION_ORDER", (&opts.database,))
            .await
            .map_err(|e| e.to_string())?;
        if !names.is_empty() {
            out.push_str("--\n-- Déclencheurs\n--\n\nDELIMITER ;;\n");
            for n in names {
                let row: Option<mysql_async::Row> = conn.query_first(format!("SHOW CREATE TRIGGER {db}.{}", quote_ident(&n))).await.map_err(|e| format!("{n} : {e}"))?;
                if let Some(row) = row {
                    let create: Option<String> = row.get(2);
                    if let Some(c) = create {
                        if opts.drop {
                            out.push_str(&format!("DROP TRIGGER IF EXISTS {} ;;\n", quote_ident(&n)));
                        }
                        out.push_str(&fix(c));
                        out.push_str(" ;;\n");
                    }
                }
            }
            out.push_str("DELIMITER ;\n\n");
        }
    }
    if opts.routines && opts.structure {
        let routines: Vec<(String, String)> = conn
            .exec("SELECT ROUTINE_NAME, ROUTINE_TYPE FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = ? ORDER BY ROUTINE_TYPE, ROUTINE_NAME", (&opts.database,))
            .await
            .map_err(|e| e.to_string())?;
        if !routines.is_empty() {
            out.push_str("--\n-- Procédures et fonctions\n--\n\nDELIMITER ;;\n");
            for (name, kind) in routines {
                let row: Option<mysql_async::Row> = conn.query_first(format!("SHOW CREATE {kind} {db}.{}", quote_ident(&name))).await.map_err(|e| format!("{name} : {e}"))?;
                if let Some(row) = row {
                    let create: Option<String> = row.get(2);
                    if let Some(c) = create {
                        if opts.drop {
                            out.push_str(&format!("DROP {kind} IF EXISTS {} ;;\n", quote_ident(&name)));
                        }
                        out.push_str(&fix(c));
                        out.push_str(" ;;\n");
                    }
                }
            }
            out.push_str("DELIMITER ;\n\n");
        }
    }
    out.push_str(FOOTER);
    let w = PartWriter::create(part, opts.compression).map_err(|e| e.to_string())?;
    w.send(out.into_bytes())?;
    w.finish()
}

pub async fn dump(server: Arc<Server>, opts: DumpOptions, output: PathBuf, progress: Arc<Progress>, cancel: Arc<AtomicBool>) -> Result<DumpReport, String> {
    let started = Instant::now();
    let mut meta = server.new_conn().await?;
    let list: Vec<(String, String, Option<u64>, Option<u64>)> = meta
        .exec("SELECT TABLE_NAME, TABLE_TYPE, DATA_LENGTH, TABLE_ROWS FROM information_schema.TABLES WHERE TABLE_SCHEMA = ? ORDER BY TABLE_NAME", (&opts.database,))
        .await
        .map_err(|e| e.to_string())?;
    drop(meta);
    let wanted = |n: &str| opts.tables.as_ref().is_none_or(|t| t.iter().any(|x| x == n));
    let mut jobs: Vec<TableJob> = Vec::new();
    let mut views = Vec::new();
    let mut estimate = 0u64;
    for (name, kind, size, rows) in list {
        if !wanted(&name) {
            continue;
        }
        if kind.contains("VIEW") {
            views.push(name);
        } else {
            estimate += rows.unwrap_or(0);
            jobs.push(TableJob { index: jobs.len(), name, size: size.unwrap_or(0) });
        }
    }
    progress.tables_total.store(jobs.len(), Ordering::Relaxed);
    progress.rows_estimate.store(estimate, Ordering::Relaxed);

    let parts = output.with_extension("tenet-parts");
    std::fs::create_dir_all(&parts).map_err(|e| format!("{} : {e}", parts.display()))?;
    let cleanup = |r: Result<DumpReport, String>| {
        let _ = std::fs::remove_dir_all(&parts);
        r
    };
    let part_path = |i: usize| parts.join(format!("{i:06}.part"));

    // Biggest first, so the longest table starts at once.
    let mut queue = jobs.clone();
    queue.sort_by(|a, b| b.size.cmp(&a.size));
    let queue = Arc::new(Mutex::new(std::collections::VecDeque::from(queue)));
    let workers = opts.workers.clamp(1, 32).min(jobs.len().max(1));
    let mut handles = Vec::new();
    for _ in 0..workers {
        let server = server.clone();
        let opts = opts.clone();
        let queue = queue.clone();
        let progress = progress.clone();
        let cancel = cancel.clone();
        let parts = parts.clone();
        handles.push(tokio::spawn(async move {
            let mut conn = server.new_conn().await?;
            session_setup(&mut conn).await?;
            loop {
                if cancel.load(Ordering::Relaxed) {
                    return Err("annulé".to_string());
                }
                let Some(job) = queue.lock().unwrap().pop_front() else { break };
                progress.current.lock().unwrap().push(job.name.clone());
                let r = dump_table(&mut conn, &opts, &job, &parts.join(format!("{:06}.part", job.index + 1)), &progress, &cancel).await;
                progress.current.lock().unwrap().retain(|n| n != &job.name);
                r?;
                progress.tables_done.fetch_add(1, Ordering::Relaxed);
            }
            let _ = conn.query_drop("COMMIT").await;
            Ok::<(), String>(())
        }));
    }
    let objects = {
        let server = server.clone();
        let opts = opts.clone();
        let part = part_path(jobs.len() + 1);
        tokio::spawn(async move { dump_objects(&server, &opts, &views, &part).await })
    };
    let mut first_error = None;
    for h in handles {
        match h.await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                cancel.store(true, Ordering::Relaxed);
                first_error.get_or_insert(e);
            }
            Err(e) => {
                first_error.get_or_insert(e.to_string());
            }
        }
    }
    match objects.await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            first_error.get_or_insert(e);
        }
        Err(e) => {
            first_error.get_or_insert(e.to_string());
        }
    }
    if let Some(e) = first_error {
        return cleanup(Err(e));
    }
    // Header, tables in name order, objects and footer.
    let head = part_path(0);
    let w = PartWriter::create(&head, opts.compression).map_err(|e| e.to_string())?;
    w.send(header(&server, &opts).into_bytes())?;
    w.finish()?;
    let joined = (|| -> std::io::Result<u64> {
        let tmp = output.with_extension("tenet-tmp");
        let mut out = File::create(&tmp)?;
        let mut total = 0;
        for i in 0..=jobs.len() + 1 {
            let mut part = File::open(part_path(i))?;
            // File to file: the kernel copies (copy_file_range), nothing goes through here.
            total += std::io::copy(&mut part, &mut out)?;
        }
        out.sync_all()?;
        std::fs::rename(&tmp, &output)?;
        Ok(total)
    })();
    let file_bytes = match joined {
        Ok(n) => n,
        Err(e) => return cleanup(Err(format!("{} : {e}", output.display()))),
    };
    cleanup(Ok(DumpReport { tables: jobs.len(), rows: progress.rows.load(Ordering::Relaxed), sql_bytes: progress.bytes.load(Ordering::Relaxed), file_bytes, elapsed: started.elapsed() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_like_mysqldump() {
        let mut out = Vec::new();
        escape_into(&mut out, b"a'b\"c\\d\ne\r\0\x1a");
        assert_eq!(out, b"a\\'b\\\"c\\\\d\\ne\\r\\0\\Z");
        let mut out = Vec::new();
        hex_into(&mut out, &[0, 0xab]);
        assert_eq!(out, b"0x00AB");
    }

    #[test]
    fn definer_removed() {
        assert_eq!(strip_definer("CREATE ALGORITHM=UNDEFINED DEFINER=`root`@`%` SQL SECURITY DEFINER VIEW `v` AS select 1"), "CREATE ALGORITHM=UNDEFINED SQL SECURITY DEFINER VIEW `v` AS select 1");
        assert_eq!(strip_definer("CREATE DEFINER=root@localhost TRIGGER t"), "CREATE TRIGGER t");
    }

    #[test]
    fn date_text() {
        assert!(now_text().ends_with("UTC"));
    }
}
