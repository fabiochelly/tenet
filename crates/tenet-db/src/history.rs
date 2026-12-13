//! Query history, one JSON-lines file per connection: `config_dir()/history/<conn_id>.jsonl`.
//! Appending is one line; loading gives the newest first and rewrites a file grown past the cap.
//! Passwords never reach the disk: literals after IDENTIFIED BY, PASSWORD(…), PASSWORD = … are
//! masked as '***' before writing (in the SQL and in the error message).

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::config_dir;

/// Entries kept per connection.
pub const MAX_ENTRIES: usize = 5000;

/// One statement run.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Entry {
    pub sql: String,
    /// Current database when it ran.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub db: Option<String>,
    /// Start, in Unix milliseconds.
    pub started_at: i64,
    pub elapsed_ms: u64,
    /// Rows returned (SELECT…).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rows: Option<u64>,
    /// Rows changed (UPDATE…).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub affected: Option<u64>,
    /// The server's error; None when it succeeded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Entry {
    pub fn ok(&self) -> bool {
        self.error.is_none()
    }
}

/// Now, in Unix milliseconds.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// The history files of every connection.
#[derive(Clone, Debug)]
pub struct History {
    dir: PathBuf,
    cap: usize,
}

impl Default for History {
    fn default() -> Self {
        Self::new(config_dir().join("history"))
    }
}

impl History {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into(), cap: MAX_ENTRIES }
    }

    /// Another cap than `MAX_ENTRIES` (tests).
    pub fn with_cap(mut self, cap: usize) -> Self {
        self.cap = cap.max(1);
        self
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The file of a connection; the id is reduced to safe characters.
    pub fn path(&self, conn_id: &str) -> PathBuf {
        let safe: String = conn_id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
        let safe = if safe.is_empty() { "_".to_string() } else { safe };
        self.dir.join(format!("{safe}.jsonl"))
    }

    /// Appends an entry, its secrets masked first.
    pub fn append(&self, conn_id: &str, entry: &Entry) -> Result<(), String> {
        let entry = sanitize(entry);
        let mut line = serde_json::to_string(&entry).map_err(|e| e.to_string())?;
        line.push('\n');
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("{} : {e}", self.dir.display()))?;
        let path = self.path(conn_id);
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&path).map_err(|e| format!("{} : {e}", path.display()))?;
        f.write_all(line.as_bytes()).map_err(|e| format!("{} : {e}", path.display()))
    }

    /// Entries, newest first. Unreadable lines are skipped; a file past the cap is rewritten
    /// with the newest `cap` entries.
    pub fn load(&self, conn_id: &str) -> Result<Vec<Entry>, String> {
        let path = self.path(conn_id);
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(format!("{} : {e}", path.display())),
        };
        let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        let mut entries: Vec<Entry> = lines.iter().filter_map(|l| serde_json::from_str(l).ok()).collect();
        let bad = lines.len() - entries.len();
        if entries.len() > self.cap {
            entries.drain(..entries.len() - self.cap);
            self.rewrite(&path, &entries)?;
        } else if bad > 0 && bad * 10 > lines.len() {
            self.rewrite(&path, &entries)?;
        }
        entries.reverse();
        Ok(entries)
    }

    fn rewrite(&self, path: &Path, oldest_first: &[Entry]) -> Result<(), String> {
        let mut out = String::new();
        for e in oldest_first {
            if let Ok(l) = serde_json::to_string(e) {
                out.push_str(&l);
                out.push('\n');
            }
        }
        let tmp = path.with_extension("jsonl.tmp");
        std::fs::write(&tmp, out).map_err(|e| format!("{} : {e}", tmp.display()))?;
        std::fs::rename(&tmp, path).map_err(|e| format!("{} : {e}", path.display()))
    }

    /// Forgets a connection's history.
    pub fn clear(&self, conn_id: &str) -> Result<(), String> {
        match std::fs::remove_file(self.path(conn_id)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        }
    }

    /// Removes the entries at the given indexes of a `load` result (newest first).
    pub fn remove(&self, conn_id: &str, newest_first_indexes: &[usize]) -> Result<(), String> {
        let mut entries = self.load(conn_id)?;
        let mut idx: Vec<usize> = newest_first_indexes.iter().copied().filter(|&i| i < entries.len()).collect();
        idx.sort_unstable();
        idx.dedup();
        for i in idx.into_iter().rev() {
            entries.remove(i);
        }
        entries.reverse();
        std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        self.rewrite(&self.path(conn_id), &entries)
    }
}

/// Characters of the SQL the search looks at (beyond, a huge statement would cost too much).
const SEARCH_SPAN: usize = 2000;

/// Entries containing `query` (case ignored; in the SQL, else the database name): indexes into
/// `entries` and match positions in the SQL, SQL matches first, in order.
/// An empty query keeps everything in order.
pub fn search(entries: &[Entry], query: &str) -> Vec<(usize, Vec<usize>)> {
    if query.trim().is_empty() {
        return (0..entries.len()).map(|i| (i, Vec::new())).collect();
    }
    let mut hits: Vec<(i32, usize, Vec<usize>)> = entries
        .iter()
        .enumerate()
        .filter_map(|(i, e)| {
            let end = e.sql.char_indices().nth(SEARCH_SPAN).map_or(e.sql.len(), |(k, _)| k);
            let q = query.trim().to_lowercase();
            if let Some(pos) = crate::fuzzy::contains_at(&q, &e.sql[..end]) {
                return Some((0, i, pos));
            }
            let db = e.db.as_deref()?;
            crate::fuzzy::contains_at(&q, db).map(|_| (-1, i, Vec::new()))
        })
        .collect();
    hits.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    hits.into_iter().map(|(_, i, pos)| (i, pos)).collect()
}

/// The entry with secrets masked in the SQL and in the error message.
pub fn sanitize(entry: &Entry) -> Entry {
    let (sql, secrets) = mask_secrets_with(&entry.sql);
    let error = entry.error.as_ref().map(|err| {
        let mut err = err.clone();
        for s in secrets.iter().filter(|s| !s.is_empty()) {
            err = err.replace(s.as_str(), "***");
        }
        err
    });
    Entry { sql, error, ..entry.clone() }
}

/// The SQL with password literals replaced by '***'.
pub fn mask_secrets(sql: &str) -> String {
    mask_secrets_with(sql).0
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    None,
    /// After a word ending in PASSWORD: a literal after the next `=` or `(` is a secret.
    PwWord,
    /// SET PASSWORD FOR user: the user may be quoted, the `=` comes after.
    PwFor,
    PwValue,
    /// After IDENTIFIED: the plugin may follow, then BY or AS.
    Identified,
    IdValue,
    /// After an IDENTIFIED BY literal: REPLACE 'current' is a secret too.
    AfterSecret,
}

/// Masked SQL and the secrets found (unescaped content as written between the quotes).
fn mask_secrets_with(sql: &str) -> (String, Vec<String>) {
    let b = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut secrets = Vec::new();
    let mut state = State::None;
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        // Comments are copied untouched and do not change the state.
        if c == b'#' || (c == b'-' && b.get(i + 1) == Some(&b'-') && b.get(i + 2).is_none_or(|x| x.is_ascii_whitespace())) {
            let end = sql[i..].find('\n').map_or(b.len(), |k| i + k);
            out.push_str(&sql[i..end]);
            i = end;
            continue;
        }
        if c == b'/' && b.get(i + 1) == Some(&b'*') {
            let end = sql[i + 2..].find("*/").map_or(b.len(), |k| i + 2 + k + 2);
            out.push_str(&sql[i..end]);
            i = end;
            continue;
        }
        if c == b'\'' || c == b'"' {
            // The literal, backslash escapes and doubled quotes included.
            let mut j = i + 1;
            while j < b.len() {
                if b[j] == b'\\' {
                    j += 2;
                    continue;
                }
                if b[j] == c {
                    if b.get(j + 1) == Some(&c) {
                        j += 2;
                        continue;
                    }
                    break;
                }
                j += 1;
            }
            let end = (j + 1).min(b.len());
            let inner_end = j.min(b.len());
            let secret = matches!(state, State::PwValue | State::IdValue);
            if secret {
                secrets.push(sql[i + 1..inner_end].to_string());
                out.push_str("'***'");
                state = if state == State::IdValue { State::AfterSecret } else { State::None };
            } else {
                out.push_str(&sql[i..end]);
                // A quoted user or plugin name keeps the state.
                if !matches!(state, State::PwFor | State::Identified) {
                    state = State::None;
                }
            }
            i = end;
            continue;
        }
        if c == b'`' {
            let end = sql[i + 1..].find('`').map_or(b.len(), |k| i + 1 + k + 1);
            out.push_str(&sql[i..end]);
            i = end;
            if !matches!(state, State::PwFor | State::Identified) {
                state = State::None;
            }
            continue;
        }
        if c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c >= 0x80 {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'$' || b[i] >= 0x80) {
                i += 1;
            }
            let word = &sql[start..i];
            out.push_str(word);
            let upper = word.to_ascii_uppercase();
            state = if upper.ends_with("PASSWORD") {
                match state {
                    // IDENTIFIED BY PASSWORD 'hash'
                    State::IdValue => State::IdValue,
                    // IDENTIFIED WITH caching_sha2_password BY …: a plugin name.
                    State::Identified => State::Identified,
                    _ => State::PwWord,
                }
            } else if upper == "IDENTIFIED" {
                State::Identified
            } else {
                match state {
                    State::Identified if upper == "BY" || upper == "AS" => State::IdValue,
                    State::AfterSecret if upper == "REPLACE" => State::IdValue,
                    State::PwWord if upper == "FOR" => State::PwFor,
                    // Charset introducers: PASSWORD = _utf8mb4'x'.
                    State::PwValue | State::IdValue if upper.starts_with('_') || upper == "N" => state,
                    State::PwFor | State::Identified => state,
                    _ => State::None,
                }
            };
            continue;
        }
        // Any other character: one byte, or a whole UTF-8 sequence (already handled above).
        out.push(c as char);
        i += 1;
        state = match (state, c) {
            (State::PwWord | State::PwValue, b'=' | b'(') | (State::PwFor, b'=') => State::PwValue,
            (_, b';') => State::None,
            (s, b' ' | b'\t' | b'\n' | b'\r') => s,
            (State::PwFor, b'@' | b'.' | b'%') => state,
            _ => State::None,
        };
    }
    (out, secrets)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tenet-db-history-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn entry(sql: &str, t: i64) -> Entry {
        Entry { sql: sql.into(), db: Some("shop".into()), started_at: t, elapsed_ms: 3, rows: Some(1), affected: None, error: None }
    }

    #[test]
    fn append_and_load_newest_first() {
        let dir = temp_dir("load");
        let h = History::new(&dir);
        assert!(h.load("abc").unwrap().is_empty());
        h.append("abc", &entry("SELECT 1", 1)).unwrap();
        h.append("abc", &Entry { error: Some("Table 'x' doesn't exist".into()), ..entry("SELECT * FROM x\n-- été", 2) }).unwrap();
        h.append("other", &entry("SELECT 3", 3)).unwrap();
        let got = h.load("abc").unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].sql, "SELECT * FROM x\n-- été");
        assert!(!got[0].ok());
        assert!(got[1].ok());
        assert_eq!(got[1], entry("SELECT 1", 1));
        // A broken line is skipped.
        std::fs::OpenOptions::new().append(true).open(h.path("abc")).unwrap().write_all(b"{oops\n").unwrap();
        assert_eq!(h.load("abc").unwrap().len(), 2);
        h.remove("abc", &[0]).unwrap();
        assert_eq!(h.load("abc").unwrap(), vec![entry("SELECT 1", 1)]);
        h.clear("abc").unwrap();
        assert!(h.load("abc").unwrap().is_empty());
        assert_eq!(h.load("other").unwrap().len(), 1);
        assert!(h.path("../../etc/passwd").starts_with(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn compacts_past_cap() {
        let dir = temp_dir("cap");
        let h = History::new(&dir).with_cap(10);
        for t in 0..25 {
            h.append("c", &entry(&format!("SELECT {t}"), t)).unwrap();
        }
        let got = h.load("c").unwrap();
        assert_eq!(got.len(), 10);
        assert_eq!(got[0].sql, "SELECT 24");
        assert_eq!(got[9].sql, "SELECT 15");
        let lines = std::fs::read_to_string(h.path("c")).unwrap().lines().count();
        assert_eq!(lines, 10);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn masks_passwords() {
        let cases = [
            ("CREATE USER 'bob'@'%' IDENTIFIED BY 's3cr€t'", "CREATE USER 'bob'@'%' IDENTIFIED BY '***'"),
            ("alter user bob identified with caching_sha2_password by \"p'w\" REPLACE 'old'", "alter user bob identified with caching_sha2_password by '***' REPLACE '***'"),
            ("ALTER USER x IDENTIFIED WITH 'mysql_native_password' AS '*ABCDEF'", "ALTER USER x IDENTIFIED WITH 'mysql_native_password' AS '***'"),
            ("GRANT ALL ON *.* TO u IDENTIFIED BY PASSWORD '*94BDCEBE'", "GRANT ALL ON *.* TO u IDENTIFIED BY PASSWORD '***'"),
            ("SET PASSWORD FOR 'bob'@'localhost' = PASSWORD('it''s')", "SET PASSWORD FOR 'bob'@'localhost' = PASSWORD('***')"),
            ("SET PASSWORD = 'a\\'b'; SELECT 'visible'", "SET PASSWORD = '***'; SELECT 'visible'"),
            ("CHANGE MASTER TO MASTER_USER='r', MASTER_PASSWORD = 'pw'", "CHANGE MASTER TO MASTER_USER='r', MASTER_PASSWORD = '***'"),
            ("SELECT OLD_PASSWORD('x'), 'password'", "SELECT OLD_PASSWORD('***'), 'password'"),
            ("SELECT * FROM users WHERE password = 'clear'", "SELECT * FROM users WHERE password = '***'"),
            ("SELECT password FROM users WHERE name = 'bob'", "SELECT password FROM users WHERE name = 'bob'"),
            ("SET PASSWORD FOR bob@localhost = _utf8mb4'pw'", "SET PASSWORD FOR bob@localhost = _utf8mb4'***'"),
            ("-- IDENTIFIED BY 'c'\nSELECT 'kept' /* PASSWORD('z') */", "-- IDENTIFIED BY 'c'\nSELECT 'kept' /* PASSWORD('z') */"),
            ("SELECT 'été', `password` FROM t", "SELECT 'été', `password` FROM t"),
            ("CREATE USER a IDENTIFIED BY 'x', b IDENTIFIED BY 'y'", "CREATE USER a IDENTIFIED BY '***', b IDENTIFIED BY '***'"),
        ];
        for (sql, want) in cases {
            assert_eq!(mask_secrets(sql), want, "{sql}");
        }
    }

    #[test]
    fn secrets_never_written() {
        let dir = temp_dir("secret");
        let h = History::new(&dir);
        let e = Entry {
            error: Some("You have an error in your SQL syntax near 'hunter2'' at line 1".into()),
            ..entry("CREATE USER u IDENTIFIED BY 'hunter2' oops", 1)
        };
        h.append("c", &e).unwrap();
        let raw = std::fs::read_to_string(h.path("c")).unwrap();
        assert!(!raw.contains("hunter2"), "{raw}");
        let got = h.load("c").unwrap();
        assert_eq!(got[0].sql, "CREATE USER u IDENTIFIED BY '***' oops");
        assert_eq!(got[0].error.as_deref(), Some("You have an error in your SQL syntax near '***'' at line 1"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn substring_search() {
        let entries = vec![entry("SELECT * FROM clients WHERE id = 1", 3), entry("UPDATE commandes SET etat = 2", 2), Entry { db: Some("compta".into()), ..entry("SELECT 1", 1) }];
        let hits = search(&entries, "from CLI");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0], (0, (9..17).collect()));
        // Plus de recherche floue : des lettres éparses ne suffisent plus.
        assert!(search(&entries, "selcli").is_empty());
        assert_eq!(search(&entries, "commandes").first().map(|h| h.0), Some(1));
        assert_eq!(search(&entries, "compta").first().map(|h| h.0), Some(2));
        assert!(search(&entries, "zzzz").is_empty());
        assert_eq!(search(&entries, "  ").len(), 3);
    }
}
