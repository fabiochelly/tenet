//! Loads a SQL file (plain, gzip or zstd, any size) as the `mariadb` client would, but in parallel:
//! a reader thread splits statements as it reads; each table belongs to one worker connection,
//! which runs that table's DROP / CREATE / ALTER / INSERT in file order. Session settings (SET,
//! USE) go to every worker; statements tied to no table (views, routines…) wait for all
//! workers, then run alone.
//!
//! Parallelism starts only once the file turns FOREIGN_KEY_CHECKS off, as dumps do: without it,
//! rows of one table may need rows of another, and the file runs on one worker.

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use flate2::read::MultiGzDecoder;
use mysql_async::prelude::Queryable;
use tokio::sync::mpsc;

use crate::db::Server;
use crate::sql::lexer::{Kind, significant, unquote};
use crate::sql::split::{Event, Scanner};

#[derive(Clone, Debug)]
pub struct LoadOptions {
    /// USE'd before the file runs.
    pub database: Option<String>,
    pub workers: usize,
    pub stop_on_error: bool,
    /// Statements between COMMITs on a worker.
    pub commit_every: usize,
}

impl Default for LoadOptions {
    fn default() -> Self {
        Self { database: None, workers: 6, stop_on_error: true, commit_every: 32 }
    }
}

#[derive(Debug, Default)]
pub struct Progress {
    pub file_bytes: AtomicU64,
    /// Bytes of the file read so far (compressed bytes for a .gz).
    pub read: AtomicU64,
    pub statements: AtomicU64,
    pub errors: Mutex<Vec<String>>,
    pub current: Mutex<String>,
}

#[derive(Debug, Clone)]
pub struct LoadReport {
    pub statements: u64,
    pub errors: Vec<String>,
    pub elapsed: Duration,
}

/// A file's compression, from its first bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Plain,
    Gzip,
    Zstd,
}

impl Format {
    pub fn sniff(head: &[u8]) -> Self {
        if head.starts_with(&[0x1f, 0x8b]) {
            Format::Gzip
        } else if head.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
            Format::Zstd
        } else {
            Format::Plain
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Route {
    /// Runs on the worker owning this table.
    Table(String),
    /// Runs on every worker (and is remembered for those that start later).
    Session,
    /// Not run (LOCK TABLES, which would block other connections).
    Skip,
    /// Waits for all workers, then runs alone.
    Alone,
}

/// The code inside `/*!40101 … */`, or the statement itself.
fn executable(stmt: &str) -> &str {
    // Past plain comments: `-- …` lines, `# …` lines and `/* … */` that are not `/*!`.
    let mut s = stmt.trim();
    loop {
        if s.starts_with("--") || s.starts_with('#') {
            s = s.find('\n').map_or("", |k| s[k + 1..].trim_start());
        } else if s.starts_with("/*") && !s.starts_with("/*!") && !s.starts_with("/*M!") {
            s = s.find("*/").map_or("", |k| s[k + 2..].trim_start());
        } else {
            break;
        }
    }
    if let Some(rest) = s.strip_prefix("/*!").or_else(|| s.strip_prefix("/*M!"))
        && let Some(body) = rest.strip_suffix("*/")
    {
        let digits = body.bytes().take_while(u8::is_ascii_digit).count();
        return body[digits..].trim();
    }
    s
}

fn route(stmt: &str) -> Route {
    let code = executable(stmt);
    let toks = significant(code);
    let word = |i: usize| toks.get(i).map(|t| t.text(code).to_ascii_uppercase()).unwrap_or_default();
    // The table name starting at token i (db.t kept whole): Some((name, next index)).
    let name_at = |i: usize| -> Option<(String, usize)> {
        let t = toks.get(i)?;
        if !matches!(t.kind, Kind::Ident | Kind::QuotedIdent | Kind::Keyword | Kind::Function | Kind::Type) {
            return None;
        }
        let mut name = unquote(t.text(code)).into_owned();
        let mut next = i + 1;
        if toks.get(next).is_some_and(|d| d.text(code) == ".")
            && let Some(t2) = toks.get(next + 1)
        {
            name = format!("{name}.{}", unquote(t2.text(code)));
            next += 2;
        }
        Some((name, next))
    };
    let skip_words = |mut i: usize, words: &[&str]| {
        while words.contains(&word(i).as_str()) {
            i += 1;
        }
        i
    };
    match word(0).as_str() {
        "SET" | "USE" => Route::Session,
        "LOCK" | "UNLOCK" => Route::Skip,
        "INSERT" | "REPLACE" => {
            let i = skip_words(1, &["LOW_PRIORITY", "DELAYED", "HIGH_PRIORITY", "IGNORE", "INTO"]);
            name_at(i).map_or(Route::Alone, |(n, _)| Route::Table(n))
        }
        "DROP" if word(1) == "TABLE" => {
            let i = skip_words(2, &["IF", "EXISTS"]);
            match name_at(i) {
                // One table only: several would touch several workers.
                Some((n, next)) if toks.get(next).is_none_or(|t| t.text(code) != ",") => Route::Table(n),
                _ => Route::Alone,
            }
        }
        "CREATE" if word(1) == "TABLE" || (word(1) == "TEMPORARY" && word(2) == "TABLE") => {
            let i = skip_words(1, &["TEMPORARY", "TABLE", "IF", "NOT", "EXISTS"]);
            match name_at(i) {
                // CREATE TABLE … LIKE / AS SELECT reads another table: alone.
                Some((n, next)) if !toks[next..].iter().any(|t| matches!(t.text(code).to_ascii_uppercase().as_str(), "LIKE" | "SELECT")) => Route::Table(n),
                _ => Route::Alone,
            }
        }
        "ALTER" if word(1) == "TABLE" => {
            let i = skip_words(2, &["ONLINE", "IGNORE"]);
            match name_at(i) {
                // Foreign keys point at other tables: alone.
                Some((n, _)) if !toks.iter().any(|t| t.text(code).eq_ignore_ascii_case("REFERENCES")) => Route::Table(n),
                _ => Route::Alone,
            }
        }
        "TRUNCATE" => {
            let i = skip_words(1, &["TABLE"]);
            name_at(i).map_or(Route::Alone, |(n, _)| Route::Table(n))
        }
        "" => Route::Skip,
        _ => Route::Alone,
    }
}

/// FOREIGN_KEY_CHECKS turned off by this statement?
fn disables_fk(stmt: &str) -> bool {
    let up = executable(stmt).to_ascii_uppercase().replace(' ', "");
    up.contains("FOREIGN_KEY_CHECKS=0")
}

/// Statements from the reader thread.
enum Item {
    Statement(String),
    Error(String),
}

fn reader(path: PathBuf, tx: mpsc::Sender<Item>, progress: Arc<Progress>, cancel: Arc<AtomicBool>) {
    struct Counting<R> {
        inner: R,
        progress: Arc<Progress>,
    }
    impl<R: Read> Read for Counting<R> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.inner.read(buf)?;
            self.progress.read.fetch_add(n as u64, Ordering::Relaxed);
            Ok(n)
        }
    }
    let run = || -> Result<(), String> {
        let mut file = File::open(&path).map_err(|e| format!("{} : {e}", path.display()))?;
        progress.file_bytes.store(file.metadata().map(|m| m.len()).unwrap_or(0), Ordering::Relaxed);
        let mut magic = [0u8; 4];
        let n = file.read(&mut magic).unwrap_or(0);
        let format = Format::sniff(&magic[..n]);
        let file = File::open(&path).map_err(|e| e.to_string())?;
        let counted = Counting { inner: BufReader::with_capacity(1 << 20, file), progress: progress.clone() };
        let mut input: Box<dyn Read> = match format {
            Format::Gzip => Box::new(MultiGzDecoder::new(counted)),
            Format::Zstd => Box::new(zstd::stream::read::Decoder::new(counted).map_err(|e| e.to_string())?),
            Format::Plain => Box::new(counted),
        };
        let mut buf: Vec<u8> = Vec::with_capacity(8 << 20);
        let mut chunk = vec![0u8; 4 << 20];
        let mut scanner = Scanner::new();
        let mut eof = false;
        loop {
            match scanner.next(&buf, eof) {
                Some(Event::Statement(r)) => {
                    let text = String::from_utf8_lossy(&buf[r]).into_owned();
                    if tx.blocking_send(Item::Statement(text)).is_err() {
                        return Ok(());
                    }
                }
                Some(Event::Delimiter(_)) => {}
                None if eof => return Ok(()),
                None => {
                    if cancel.load(Ordering::Relaxed) {
                        return Ok(());
                    }
                    let done = scanner.consumed();
                    buf.drain(..done);
                    scanner.shift(done);
                    let n = input.read(&mut chunk).map_err(|e| e.to_string())?;
                    if n == 0 {
                        eof = true;
                    } else {
                        buf.extend_from_slice(&chunk[..n]);
                    }
                }
            }
        }
    };
    if let Err(e) = run() {
        let _ = tx.blocking_send(Item::Error(e));
    }
}

enum Work {
    Run(String),
    /// Commit, then answer.
    Sync(tokio::sync::oneshot::Sender<()>),
}

fn short(stmt: &str) -> String {
    let one: String = stmt.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > 160 { format!("{}…", one.chars().take(160).collect::<String>()) } else { one }
}

async fn worker(server: Arc<Server>, mut rx: mpsc::Receiver<Work>, session: Vec<String>, opts: LoadOptions, progress: Arc<Progress>, cancel: Arc<AtomicBool>) -> Result<(), String> {
    let mut conn = server.new_conn().await?;
    conn.query_drop("SET autocommit=0").await.map_err(|e| e.to_string())?;
    for s in &session {
        conn.query_drop(s.as_str()).await.map_err(|e| format!("{} : {e}", short(s)))?;
    }
    let mut since_commit = 0;
    while let Some(work) = rx.recv().await {
        match work {
            Work::Run(stmt) => {
                if cancel.load(Ordering::Relaxed) {
                    continue;
                }
                if let Err(e) = conn.query_drop(stmt.as_str()).await {
                    let msg = format!("{e}\n  → {}", short(&stmt));
                    progress.errors.lock().unwrap().push(msg);
                    if opts.stop_on_error {
                        cancel.store(true, Ordering::Relaxed);
                    }
                }
                progress.statements.fetch_add(1, Ordering::Relaxed);
                since_commit += 1;
                if since_commit >= opts.commit_every {
                    conn.query_drop("COMMIT").await.map_err(|e| e.to_string())?;
                    since_commit = 0;
                }
            }
            Work::Sync(done) => {
                conn.query_drop("COMMIT").await.map_err(|e| e.to_string())?;
                since_commit = 0;
                let _ = done.send(());
            }
        }
    }
    conn.query_drop("COMMIT").await.map_err(|e| e.to_string())?;
    Ok(())
}

pub async fn load(server: Arc<Server>, path: PathBuf, opts: LoadOptions, progress: Arc<Progress>, cancel: Arc<AtomicBool>) -> Result<LoadReport, String> {
    let started = Instant::now();
    let (tx, mut rx) = mpsc::channel::<Item>(256);
    {
        let progress = progress.clone();
        let cancel = cancel.clone();
        std::thread::spawn(move || reader(path, tx, progress, cancel));
    }
    // Statements every new connection replays before work.
    let mut session: Vec<String> = Vec::new();
    if let Some(db) = &opts.database {
        session.push(format!("USE {}", crate::sql::complete::quote_ident(db)));
    }
    let mut main = server.new_conn().await?;
    main.query_drop("SET autocommit=1").await.map_err(|e| e.to_string())?;
    for s in &session {
        main.query_drop(s.as_str()).await.map_err(|e| e.to_string())?;
    }
    let max_workers = opts.workers.clamp(1, 32);
    let mut parallel = false;
    let mut workers: Vec<(mpsc::Sender<Work>, tokio::task::JoinHandle<Result<(), String>>)> = Vec::new();
    let mut owner: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut next_worker = 0usize;
    let mut fatal: Option<String> = None;

    let spawn = |session: &Vec<String>, server: &Arc<Server>| {
        let (wtx, wrx) = mpsc::channel::<Work>(64);
        let h = tokio::spawn(worker(server.clone(), wrx, session.clone(), opts.clone(), progress.clone(), cancel.clone()));
        (wtx, h)
    };
    // Waits for every worker to commit what it has.
    async fn sync_all(workers: &[(mpsc::Sender<Work>, tokio::task::JoinHandle<Result<(), String>>)]) {
        let mut waits = Vec::new();
        for (w, _) in workers {
            let (done, wait) = tokio::sync::oneshot::channel();
            if w.send(Work::Sync(done)).await.is_ok() {
                waits.push(wait);
            }
        }
        for w in waits {
            let _ = w.await;
        }
    }

    while let Some(item) = rx.recv().await {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let stmt = match item {
            Item::Statement(s) => s,
            Item::Error(e) => {
                fatal = Some(e);
                break;
            }
        };
        let r = route(&stmt);
        if !parallel && disables_fk(&stmt) && max_workers > 1 {
            parallel = true;
        }
        if !parallel {
            // One connection, in order: the plain client's behaviour.
            *progress.current.lock().unwrap() = short(&stmt);
            if !executable(&stmt).is_empty()
                && let Err(e) = main.query_drop(stmt.as_str()).await
            {
                progress.errors.lock().unwrap().push(format!("{e}\n  → {}", short(&stmt)));
                if opts.stop_on_error {
                    cancel.store(true, Ordering::Relaxed);
                    break;
                }
            }
            if r == Route::Session {
                session.push(stmt);
            }
            progress.statements.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        match r {
            Route::Skip => {}
            Route::Session => {
                for (w, _) in &workers {
                    let _ = w.send(Work::Run(stmt.clone())).await;
                }
                if let Err(e) = main.query_drop(stmt.as_str()).await {
                    progress.errors.lock().unwrap().push(format!("{e}\n  → {}", short(&stmt)));
                }
                session.push(stmt);
            }
            Route::Table(t) => {
                let idx = match owner.get(&t) {
                    Some(&i) => i,
                    None => {
                        if workers.len() < max_workers {
                            workers.push(spawn(&session, &server));
                        }
                        let i = next_worker % workers.len();
                        next_worker += 1;
                        owner.insert(t.clone(), i);
                        i
                    }
                };
                *progress.current.lock().unwrap() = t;
                if workers[idx].0.send(Work::Run(stmt)).await.is_err() {
                    break;
                }
            }
            Route::Alone => {
                sync_all(&workers).await;
                *progress.current.lock().unwrap() = short(&stmt);
                if let Err(e) = main.query_drop(stmt.as_str()).await {
                    progress.errors.lock().unwrap().push(format!("{e}\n  → {}", short(&stmt)));
                    if opts.stop_on_error {
                        cancel.store(true, Ordering::Relaxed);
                        break;
                    }
                }
                progress.statements.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    drop(rx);
    for (w, h) in workers {
        drop(w);
        match h.await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                fatal.get_or_insert(e);
            }
            Err(e) => {
                fatal.get_or_insert(e.to_string());
            }
        }
    }
    if let Some(e) = fatal {
        return Err(e);
    }
    Ok(LoadReport { statements: progress.statements.load(Ordering::Relaxed), errors: progress.errors.lock().unwrap().clone(), elapsed: started.elapsed() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes() {
        assert_eq!(route("INSERT INTO `t` VALUES (1)"), Route::Table("t".into()));
        assert_eq!(route("insert ignore into db.t (a) values (1)"), Route::Table("db.t".into()));
        assert_eq!(route("/*!40000 ALTER TABLE `t` DISABLE KEYS */"), Route::Table("t".into()));
        assert_eq!(route("DROP TABLE IF EXISTS `t`"), Route::Table("t".into()));
        assert_eq!(route("DROP TABLE a, b"), Route::Alone);
        assert_eq!(route("CREATE TABLE `t` (id int)"), Route::Table("t".into()));
        assert_eq!(route("CREATE TABLE t2 LIKE t"), Route::Alone);
        assert_eq!(route("ALTER TABLE t ADD CONSTRAINT fk FOREIGN KEY (a) REFERENCES u (id)"), Route::Alone);
        assert_eq!(route("/*!40101 SET NAMES utf8mb4 */"), Route::Session);
        assert_eq!(route("-- head\n-- more\n\n/*!40101 SET @OLD=@@CHARACTER_SET_CLIENT */"), Route::Session);
        assert_eq!(route("/* plain */ INSERT INTO t VALUES (1)"), Route::Table("t".into()));
        assert_eq!(route("LOCK TABLES `t` WRITE"), Route::Skip);
        assert_eq!(route("CREATE VIEW v AS SELECT 1"), Route::Alone);
        assert!(disables_fk("/*!40014 SET @OLD_FOREIGN_KEY_CHECKS=@@FOREIGN_KEY_CHECKS, FOREIGN_KEY_CHECKS=0 */"));
    }
}
