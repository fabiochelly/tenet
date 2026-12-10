//! What the dump map does to a dump beyond deleting sections (`sqlmap` finds them): lines
//! rewritten to load in another server (MariaDB, MySQL 8, MySQL 5.7) or anywhere (DEFINER and
//! GTID state out, existing tables kept), a sample of each table's rows, and a table's rows taken out as a table and put back.
//!
//! Each works on lines as `line(pos)` gives them and answers with what to change: lines to
//! rewrite, lines to delete, lines to insert. The app makes it one undo step.

use crate::sqlmap::{self, is_line_comment, Map, Part, What};
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};

/// What to do to the dump's lines: positions as the map has them.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Edit {
    /// Lines rewritten: (line, its new text).
    pub changes: Vec<(usize, String)>,
    /// Lines deleted, sorted, apart.
    pub gone: Vec<Range<usize>>,
    /// Lines inserted before line `.0` (as it is before anything is deleted).
    pub insert: Option<(usize, Vec<String>)>,
}

impl Edit {
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty() && self.gone.is_empty() && self.insert.as_ref().is_none_or(|i| i.1.is_empty())
    }
}

fn is_word_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c >= 0x80
}

/// The end of the quoted text opening at `i` (its closing quote included), backslash escapes
/// and doubled quotes passed; the line's end if it stays open.
fn quoted_end(b: &[u8], i: usize) -> usize {
    let q = b[i];
    let mut j = i + 1;
    while j < b.len() {
        if b[j] == b'\\' && q != b'`' { j += 2; continue; }
        if b[j] == q {
            if b.get(j + 1) == Some(&q) { j += 2; continue; }
            return j + 1;
        }
        j += 1;
    }
    b.len()
}

/// Every section but data: where DEFINER clauses, collations and types stand.
fn code_sections(map: &Map) -> impl Iterator<Item = Range<usize>> + '_ {
    map.sections.iter().filter(|s| !matches!(s.what, What::Table(_, Part::Data))).map(|s| s.first..s.end)
}

fn code_lines(map: &Map) -> impl Iterator<Item = usize> + '_ {
    code_sections(map).flatten()
}

fn rewrite_lines(map: &Map, mut line: impl FnMut(usize) -> String, word: &[u8], f: impl Fn(&str) -> Option<String>) -> Edit {
    let mut e = Edit::default();
    for pos in code_lines(map) {
        let l = line(pos);
        if !l.as_bytes().windows(word.len()).any(|w| w.eq_ignore_ascii_case(word)) { continue; }
        if let Some(n) = f(&l) { e.changes.push((pos, n)); }
    }
    e
}

// ---- DEFINER ------------------------------------------------------------------------

/// `line` without its `DEFINER = user@host` clauses (triggers, views, routines, events): the
/// objects are then made by whoever loads the dump. A `/*!50017 */` left empty goes too;
/// `SQL SECURITY DEFINER` stays. None when there is none.
pub fn without_definer(line: &str) -> Option<String> {
    const KW: &[u8] = b"DEFINER";
    let b = line.as_bytes();
    let mut out = String::new();
    let (mut i, mut last) = (0, 0);
    while i < b.len() {
        match b[i] {
            b'\'' | b'"' | b'`' => i = quoted_end(b, i),
            b'#' => break,
            b'-' if is_line_comment(b, i) => break,
            b'D' | b'd' if b[i..].len() >= KW.len() && b[i..i + KW.len()].eq_ignore_ascii_case(KW) && (i == 0 || !is_word_byte(b[i - 1])) => {
                let mut j = i + KW.len();
                while j < b.len() && b[j] == b' ' { j += 1; }
                if j >= b.len() || b[j] != b'=' { i += KW.len(); continue; }
                j += 1;
                while j < b.len() && b[j] == b' ' { j += 1; }
                // The user: quoted or a word; CURRENT_USER, with or without its ().
                let user = j;
                j = if j < b.len() && matches!(b[j], b'\'' | b'"' | b'`') { quoted_end(b, j) } else {
                    let mut k = j;
                    while k < b.len() && (is_word_byte(b[k]) || b[k] == b'.' || b[k] == b'-') { k += 1; }
                    k
                };
                if j == user { i += KW.len(); continue; }
                if line[user..j].eq_ignore_ascii_case("CURRENT_USER") {
                    if line[j..].starts_with("()") { j += 2; }
                } else if b.get(j) == Some(&b'@') {
                    j += 1;
                    j = if j < b.len() && matches!(b[j], b'\'' | b'"' | b'`') { quoted_end(b, j) } else {
                        let mut k = j;
                        while k < b.len() && (is_word_byte(b[k]) || matches!(b[k], b'.' | b'-' | b'%' | b':')) { k += 1; }
                        k
                    };
                }
                while j < b.len() && b[j] == b' ' { j += 1; }
                out.push_str(&line[last..i]);
                last = j;
                i = j;
            }
            _ => i += 1,
        }
    }
    if last == 0 { return None; }
    out.push_str(&line[last..]);
    Some(drop_empty_conditionals(&out))
}

/// `/*!50017 */` and the like, left empty: gone with the space after them.
fn drop_empty_conditionals(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(k) = rest.find("/*!") {
        let after = &rest[k + 3..];
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        let tail = after[digits..].trim_start_matches(' ');
        if let Some(t) = tail.strip_prefix("*/") {
            out.push_str(rest[..k].trim_end_matches(' '));
            let t2 = t.trim_start_matches(' ');
            if !out.is_empty() && !t2.is_empty() && !t2.starts_with(';') && !out.ends_with(' ') { out.push(' '); }
            rest = t2;
        } else {
            out.push_str(&rest[..k + 3]);
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// Every DEFINER clause out of the dump (its data never read).
pub fn definers(map: &Map, line: impl FnMut(usize) -> String) -> Edit {
    rewrite_lines(map, line, b"DEFINER", without_definer)
}

// ---- Another server ---------------------------------------------------------------------

/// The server a dump is made to load in: what it would not read is rewritten, whichever
/// server wrote it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// MariaDB 10.6 and later (from MySQL 8).
    MariaDb,
    /// MySQL 8.0 and 8.4 (from MariaDB).
    MySql8,
    /// MySQL 5.7 (from MySQL 8 or MariaDB).
    MySql57,
}

impl Target {
    pub const ALL: [Target; 3] = [Target::MariaDb, Target::MySql8, Target::MySql57];

    pub fn label(self) -> &'static str {
        match self {
            Target::MariaDb => "MariaDB",
            Target::MySql8 => "MySQL 8",
            Target::MySql57 => "MySQL 5.7",
        }
    }

    fn is_mysql(self) -> bool {
        self != Target::MariaDb
    }
}

/// A collation's name as `to` knows it; None when it knows it already (or `w` is none).
/// MySQL 8's `…0900…` for MariaDB and MySQL 5.7; MariaDB's `…uca1400…` and `…nopad…` for MySQL;
/// `utf8mb3_…` as `utf8_…` for MySQL 5.7. Case- and accent-sensitive ones as `_bin` where the
/// server has no match.
fn collation_for(w: &str, to: Target) -> Option<String> {
    let lw = w.to_ascii_lowercase();
    let (cs, rest) = lw.split_once('_')?;
    if !(rest == "bin" || rest.ends_with("_bin") || rest.ends_with("_ci") || rest.ends_with("_cs")) || !cs.bytes().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    let bin = rest == "bin" || rest.ends_with("_bin");
    let sensitive = bin || rest.ends_with("_cs");
    let unicode = |cs: &str| if sensitive { format!("{cs}_bin") } else { format!("{cs}_unicode_ci") };
    let n = if rest.contains("0900") && to != Target::MySql8 {
        unicode(cs)
    } else if rest.contains("uca1400") && to.is_mysql() {
        if to == Target::MySql8 && cs == "utf8mb4" {
            let s = if bin { "bin" } else if sensitive { "as_cs" } else if rest.ends_with("_as_ci") { "as_ci" } else { "ai_ci" };
            format!("utf8mb4_0900_{s}")
        } else {
            unicode(if cs == "utf8" { "utf8mb3" } else { cs })
        }
    } else if rest.contains("nopad") && to.is_mysql() {
        format!("{cs}_{}", rest.replace("nopad_", "").replace("_nopad", ""))
    } else {
        lw.clone()
    };
    let n = match n.strip_prefix("utf8mb3_") {
        Some(r) if to == Target::MySql57 => format!("utf8_{r}"),
        _ => n,
    };
    (n != lw).then_some(n)
}

/// MariaDB's own column types as MySQL stores their values (MariaDB dumps them as text).
fn mysql_type(w: &str) -> Option<&'static str> {
    match w.to_ascii_lowercase().as_str() {
        "uuid" => Some("char(36)"),
        "inet6" => Some("varchar(39)"),
        "inet4" => Some("varchar(15)"),
        _ => None,
    }
}

/// Types MySQL gives a default only as an expression in parentheses.
fn needs_expression_default(ty: &str) -> bool {
    ty.ends_with("text") || ty.ends_with("blob") || matches!(ty, "json" | "geometry" | "point" | "linestring" | "polygon" | "multipoint" | "multilinestring" | "multipolygon" | "geometrycollection")
}

/// After the `(` at `open`, past its `)`.
fn paren_end(b: &[u8], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut i = open;
    while i < b.len() {
        match b[i] {
            b'\'' | b'"' | b'`' => { i = quoted_end(b, i); continue; }
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 { return Some(i + 1); }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// After a column's `DEFAULT` (ending at `from`), the value MySQL 8 reads only in parentheses:
/// a function call MariaDB writes bare (`DEFAULT uuid()`), a literal on a TEXT/BLOB/JSON column.
fn bare_default(line: &str, from: usize, ty: &str) -> Option<Range<usize>> {
    let b = line.as_bytes();
    let j = from + b[from..].iter().take_while(|&&c| c == b' ').count();
    let &c = b.get(j).filter(|_| j > from)?;
    if c.is_ascii_alphabetic() || c == b'_' {
        let we = j + b[j..].iter().take_while(|&&c| is_word_byte(c)).count();
        if b.get(we) != Some(&b'(') { return None; }
        let f = line[j..we].to_ascii_lowercase();
        if matches!(f.as_str(), "current_timestamp" | "now" | "localtime" | "localtimestamp") { return None; }
        return Some(j..paren_end(b, we)?);
    }
    if needs_expression_default(ty) && (matches!(c, b'\'' | b'"' | b'-') || c.is_ascii_digit()) {
        let e = if matches!(c, b'\'' | b'"') { quoted_end(b, j) } else { j + b[j..].iter().take_while(|&&c| !matches!(c, b' ' | b',')).count() };
        return Some(j..e);
    }
    None
}

/// `line` as `to` reads it; None when it does already. Outside quoted text and comments:
/// - collations and charsets (`collation_for`);
/// - for MariaDB, MySQL 8's own version comments out (`/*!80016 DEFAULT ENCRYPTION='N' */`,
///   which MariaDB would run: its versions are numbered 10 and 11);
/// - for MySQL, MariaDB's six-digit version comments out (`/*!100100 … */`), its column types
///   `uuid`, `inet6`, `inet4` as `char(36)`, `varchar(39)`, `varchar(15)`, its Aria tables as
///   InnoDB (`PAGE_CHECKSUM`, `TRANSACTIONAL`, `ROW_FORMAT=PAGE` out);
/// - for MySQL 8, a default MariaDB writes bare that MySQL wants in parentheses (`bare_default`).
///
/// The line left with nothing but `;` is for the caller to delete.
pub fn for_target(line: &str, to: Target) -> Option<String> {
    let b = line.as_bytes();
    // A column of a CREATE TABLE: its type after its quoted name.
    let lead = line.len() - line.trim_start().len();
    let type_at = (b.get(lead) == Some(&b'`')).then(|| {
        let k = quoted_end(b, lead);
        k + b[k..].iter().take_while(|&&c| c == b' ').count()
    });
    let ty = type_at.map(|k| line[k..k + b[k..].iter().take_while(|&&c| is_word_byte(c)).count()].to_ascii_lowercase()).unwrap_or_default();
    let mut out = String::new();
    let (mut i, mut last, mut changed) = (0, 0, false);
    let mut put = |out: &mut String, last: &mut usize, r: Range<usize>, with: &str| {
        out.push_str(&line[*last..r.start]);
        out.push_str(with);
        *last = r.end;
        changed = true;
    };
    while i < b.len() {
        match b[i] {
            b'\'' | b'"' | b'`' => { i = quoted_end(b, i); continue; }
            b'#' => break,
            b'-' if is_line_comment(b, i) => break,
            b'/' if line[i..].starts_with("/*!") => {
                let d = b[i + 3..].iter().take_while(|c| c.is_ascii_digit()).count();
                let drop = match to {
                    Target::MariaDb => d == 5 && b[i + 3] >= b'8',
                    _ => d == 6,
                };
                if let Some(k) = line[i..].find("*/").filter(|_| drop) {
                    let from = line[..i].trim_end_matches(' ').len().max(last);
                    put(&mut out, &mut last, from..i + k + 2, "");
                    i += k + 2;
                } else {
                    i += 3 + d;
                }
                continue;
            }
            c if is_word_byte(c) && (i == 0 || !is_word_byte(b[i - 1])) => {
                let end = i + b[i..].iter().take_while(|&&c| is_word_byte(c)).count();
                let w = &line[i..end];
                if to.is_mysql() && type_at == Some(i) {
                    if let Some(t) = mysql_type(w) { put(&mut out, &mut last, i..end, t); }
                } else if to == Target::MySql8 && type_at.is_some_and(|k| i > k) && w.eq_ignore_ascii_case("DEFAULT") {
                    if let Some(r) = bare_default(line, end, &ty) {
                        put(&mut out, &mut last, r.start..r.start, "(");
                        put(&mut out, &mut last, r.end..r.end, ")");
                        i = r.end;
                        continue;
                    }
                } else if to.is_mysql() && b.get(end) == Some(&b'=') {
                    let vend = end + 1 + b[end + 1..].iter().take_while(|&&c| is_word_byte(c)).count();
                    let v = &line[end + 1..vend];
                    let up = w.to_ascii_uppercase();
                    if up == "PAGE_CHECKSUM" || up == "TRANSACTIONAL" || (up == "ROW_FORMAT" && v.eq_ignore_ascii_case("PAGE")) {
                        let from = line[..i].trim_end_matches(' ').len().max(last);
                        put(&mut out, &mut last, from..vend, "");
                        i = vend;
                        continue;
                    }
                    if up == "ENGINE" && v.eq_ignore_ascii_case("Aria") {
                        put(&mut out, &mut last, end + 1..vend, "InnoDB");
                        i = vend;
                        continue;
                    }
                } else if to == Target::MySql57 && w.eq_ignore_ascii_case("utf8mb3") {
                    put(&mut out, &mut last, i..end, "utf8");
                } else if let Some(n) = collation_for(w, to) {
                    put(&mut out, &mut last, i..end, &n);
                }
                i = end;
                continue;
            }
            _ => i += 1,
        }
    }
    if !changed { return None; }
    out.push_str(&line[last..]);
    Some(out)
}

/// A statement setting the replication state where it was dumped: MySQL's `SET
/// @@GLOBAL.GTID_PURGED` (true), MariaDB's `SET GLOBAL gtid_slave_pos` (false).
fn gtid_statement(l: &str) -> Option<bool> {
    let t = l.trim_start();
    let up = t.get(..t.len().min(32)).unwrap_or(t).to_ascii_uppercase();
    if up.starts_with("SET @@GLOBAL.GTID_PURGED") { return Some(true); }
    if up.starts_with("SET GLOBAL GTID_SLAVE_POS") || up.starts_with("SET @@GLOBAL.GTID_SLAVE_POS") { return Some(false); }
    None
}

/// The lines of the statement starting at `pos` (whose text is `first`), up to `end`.
fn statement_lines(pos: usize, end: usize, first: &str, line: &mut impl FnMut(usize) -> String) -> Range<usize> {
    let mut j = pos;
    let mut l = first.to_string();
    while j + 1 < end && !l.trim_end().ends_with(';') {
        j += 1;
        l = line(j);
    }
    pos..j + 1
}

/// The lines outside the data that `to` would not read: rewritten (`for_target`), or deleted
/// (left empty; MariaDB's `/*M!999999\- enable the sandbox mode */`, which MySQL's client stops
/// on; the other server's GTID state).
pub fn load_in(map: &Map, to: Target, mut line: impl FnMut(usize) -> String) -> Edit {
    let mut e = Edit::default();
    for r in code_sections(map) {
        let mut pos = r.start;
        while pos < r.end {
            let l = line(pos);
            if to.is_mysql() && l.trim_start().starts_with("/*M!999999\\-") {
                e.gone.push(pos..pos + 1);
            } else if gtid_statement(&l).is_some_and(|mysql| mysql != to.is_mysql()) {
                let g = statement_lines(pos, r.end, &l, &mut line);
                pos = g.end;
                e.gone.push(g);
                continue;
            } else if let Some(n) = for_target(&l, to) {
                if matches!(n.trim(), "" | ";") { e.gone.push(pos..pos + 1); } else { e.changes.push((pos, n)); }
            }
            pos += 1;
        }
    }
    e.gone = merge(e.gone);
    e
}

/// Every statement setting the GTID state out: a server that has its own refuses it.
pub fn without_gtid(map: &Map, mut line: impl FnMut(usize) -> String) -> Edit {
    let mut e = Edit::default();
    for r in code_sections(map) {
        let mut pos = r.start;
        while pos < r.end {
            let l = line(pos);
            if gtid_statement(&l).is_some() {
                let g = statement_lines(pos, r.end, &l, &mut line);
                pos = g.end;
                e.gone.push(g);
            } else {
                pos += 1;
            }
        }
    }
    e.gone = merge(e.gone);
    e
}

// ---- Existing tables kept ---------------------------------------------------------------

/// Tables already in the database stay as they are: no `DROP TABLE`, `CREATE TABLE IF NOT
/// EXISTS`. (Their rows are still inserted.)
pub fn keep_existing(map: &Map, mut line: impl FnMut(usize) -> String) -> Edit {
    let mut e = Edit::default();
    for s in &map.sections {
        let What::Table(t, Part::Structure) = s.what else { continue };
        if map.tables[t].view { continue; }
        for pos in s.first..s.end {
            let l = line(pos);
            let lt = l.trim_start();
            let up = lt.get(..lt.len().min(40)).unwrap_or(lt).to_ascii_uppercase();
            if up.starts_with("DROP TABLE ") && lt.trim_end().ends_with(';') {
                e.gone.push(pos..pos + 1);
            } else if up.starts_with("CREATE TABLE ") && !up.starts_with("CREATE TABLE IF NOT EXISTS") {
                let k = l.len() - lt.len() + "CREATE TABLE ".len();
                e.changes.push((pos, format!("{}IF NOT EXISTS {}", &l[..k], &l[k..])));
            }
        }
    }
    e.gone = merge(e.gone);
    e
}

fn merge(mut v: Vec<Range<usize>>) -> Vec<Range<usize>> {
    v.sort_by_key(|r| r.start);
    let mut out: Vec<Range<usize>> = Vec::with_capacity(v.len());
    for r in v {
        match out.last_mut() {
            Some(l) if l.end >= r.start => l.end = l.end.max(r.end),
            _ => out.push(r),
        }
    }
    out
}

// ---- Values -------------------------------------------------------------------------------

/// Where the groups of values start in an INSERT's text (after `VALUES`), and the column list
/// before it, if any (`INSERT INTO t (a, b) VALUES`).
pub fn values_start(stmt: &str) -> Option<(usize, Option<Vec<String>>)> {
    let b = stmt.as_bytes();
    let mut i = 0;
    let mut cols = None;
    while i < b.len() {
        match b[i] {
            b'\'' | b'"' => i = quoted_end(b, i),
            b'`' => i = quoted_end(b, i),
            b'(' => {
                // A column list: names between the parentheses.
                let close = group_end(b, i);
                let inner = &stmt[i + 1..close.saturating_sub(1).max(i + 1)];
                cols = Some(split_values(inner).into_iter().map(|c| unquote_name(c.trim())).collect());
                i = close;
            }
            c if is_word_byte(c) => {
                let end = i + b[i..].iter().take_while(|&&c| is_word_byte(c)).count();
                let w = &stmt[i..end];
                if (w.eq_ignore_ascii_case("VALUES") || w.eq_ignore_ascii_case("VALUE")) && (i == 0 || !is_word_byte(b[i - 1])) {
                    return Some((end, cols));
                }
                if w.eq_ignore_ascii_case("SELECT") || w.eq_ignore_ascii_case("SET") { return None; }
                i = end;
            }
            _ => i += 1,
        }
    }
    None
}

fn unquote_name(s: &str) -> String {
    match s.strip_prefix('`').and_then(|x| x.strip_suffix('`')) {
        Some(x) => x.replace("``", "`"),
        None => s.to_string(),
    }
}

/// The end of the group opening at `i` (after its closing parenthesis).
fn group_end(b: &[u8], i: usize) -> usize {
    let mut depth = 0u32;
    let mut j = i;
    while j < b.len() {
        match b[j] {
            b'\'' | b'"' | b'`' => { j = quoted_end(b, j); continue; }
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 { return j + 1; }
            }
            _ => {}
        }
        j += 1;
    }
    b.len()
}

/// The groups of values from `from` on: each `(…)`'s span, parentheses included.
pub fn tuples(stmt: &str, from: usize) -> Vec<Range<usize>> {
    let b = stmt.as_bytes();
    let mut v = Vec::new();
    let mut i = from;
    loop {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b',') { i += 1; }
        if i >= b.len() || b[i] != b'(' { return v; }
        let end = group_end(b, i);
        v.push(i..end);
        i = end;
    }
}

/// The values inside a group (its parentheses off), each trimmed.
pub fn split_values(inner: &str) -> Vec<&str> {
    let b = inner.as_bytes();
    let mut v = Vec::new();
    let (mut i, mut start, mut depth) = (0, 0, 0u32);
    while i < b.len() {
        match b[i] {
            b'\'' | b'"' | b'`' => { i = quoted_end(b, i); continue; }
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => {
                v.push(inner[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if !inner[start..].trim().is_empty() || !v.is_empty() { v.push(inner[start..].trim()); }
    v
}

/// NULL in a cell.
pub const NULL: &str = "\\N";

/// A value as a cell shows it: a string unescaped, NULL as `\N`, anything else as written
/// (numbers, `0x…`, `_binary '…'`).
pub fn display(raw: &str) -> String {
    if raw.eq_ignore_ascii_case("NULL") { return NULL.to_string(); }
    let b = raw.as_bytes();
    if b.len() >= 2 && (b[0] == b'\'' || b[0] == b'"') && b[b.len() - 1] == b[0] && quoted_end(b, 0) == b.len() {
        return unescape(&raw[1..raw.len() - 1], b[0] as char);
    }
    raw.to_string()
}

fn unescape(s: &str, q: char) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('0') => out.push('\0'),
                Some('b') => out.push('\u{8}'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('Z') => out.push('\u{1a}'),
                // MySQL keeps the backslash of \% and \_ (LIKE's escapes).
                Some(x @ ('%' | '_')) => { out.push('\\'); out.push(x); }
                Some(x) => out.push(x),
                None => out.push('\\'),
            }
        } else if c == q && it.peek() == Some(&q) {
            it.next();
            out.push(q);
        } else {
            out.push(c);
        }
    }
    out
}

/// A column's kind, from its type: how a value typed in the grid is written back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Integers, decimals, floats: a number written as it is.
    Number,
    /// Binary strings, BLOBs, BIT, spatial types: `0x…`, `X'…'`, `b'…'`, `_binary '…'` as they are.
    Binary,
    Text,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Column {
    pub name: String,
    pub kind: Kind,
}

fn kind_of(ty: &str) -> Kind {
    let t = ty.to_ascii_lowercase();
    match t.as_str() {
        "tinyint" | "smallint" | "mediumint" | "int" | "integer" | "bigint" | "decimal" | "numeric" | "dec" | "fixed" | "float" | "double" | "real" | "year" | "serial" => Kind::Number,
        "binary" | "varbinary" | "tinyblob" | "blob" | "mediumblob" | "longblob" | "bit" | "geometry" | "point" | "linestring" | "polygon" | "multipoint" | "multilinestring" | "multipolygon" | "geometrycollection" | "geomcollection" => Kind::Binary,
        _ => Kind::Text,
    }
}

/// The columns of `CREATE TABLE` lines as mysqldump writes them: one per line, quoted.
pub fn columns_of<'a>(lines: impl IntoIterator<Item = &'a str>) -> Vec<Column> {
    let mut v = Vec::new();
    let mut inside = false;
    for l in lines {
        let t = l.trim_start();
        if !inside {
            inside = t.to_ascii_uppercase().starts_with("CREATE TABLE");
            continue;
        }
        if t.starts_with(')') { break; }
        if !t.starts_with('`') { continue; }
        let b = t.as_bytes();
        let end = quoted_end(b, 0);
        let name = unquote_name(&t[..end]);
        let ty: String = t[end..].trim_start().chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
        v.push(Column { name, kind: kind_of(&ty) });
    }
    v
}

fn is_number(s: &str) -> bool {
    let s = s.strip_prefix(['-', '+']).unwrap_or(s);
    let (m, e) = match s.find(['e', 'E']) { Some(k) => (&s[..k], Some(&s[k + 1..])), None => (s, None) };
    let (a, f) = match m.split_once('.') { Some((a, f)) => (a, Some(f)), None => (m, None) };
    let digits = |x: &str| x.bytes().all(|c| c.is_ascii_digit());
    let ok_m = digits(a) && f.is_none_or(digits) && (a.len() + f.map_or(0, str::len)) > 0;
    let ok_e = e.is_none_or(|e| { let e = e.strip_prefix(['-', '+']).unwrap_or(e); !e.is_empty() && digits(e) });
    ok_m && ok_e
}

fn is_binary_literal(s: &str) -> bool {
    let hex = |x: &str| x.bytes().all(|c| c.is_ascii_hexdigit());
    if let Some(h) = s.strip_prefix("0x") { return !h.is_empty() && hex(h); }
    let quoted = |p: &str| s.len() > p.len() + 1 && s[..p.len()].eq_ignore_ascii_case(p) && s.ends_with('\'') && quoted_end(s.as_bytes(), p.len()) == s.len();
    if quoted("x'") { return hex(&s[2..s.len() - 1]); }
    if quoted("b'") { return s[2..s.len() - 1].bytes().all(|c| c == b'0' || c == b'1'); }
    quoted("_binary '") || quoted("_binary'")
}

/// A string as mysqldump writes it.
pub fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        match c {
            '\0' => out.push_str("\\0"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\u{1a}' => out.push_str("\\Z"),
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '"' => out.push_str("\\\""),
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

/// A cell written as a value of a column of `kind`.
pub fn encode(cell: &str, kind: Kind) -> String {
    if cell == NULL { return "NULL".into(); }
    match kind {
        Kind::Number if is_number(cell) => cell.to_string(),
        Kind::Binary if is_binary_literal(cell) => cell.to_string(),
        _ => quote(cell),
    }
}

/// A row's group of values: `original` (the group as the dump had it) when no cell changed,
/// else each value as it was where its cell is the same, written anew where it is not.
pub fn tuple_of(cells: &[String], original: Option<&str>, columns: &[Column]) -> String {
    let old: Option<Vec<&str>> = original.map(|o| split_values(&o[1..o.len() - 1]));
    if let (Some(o), Some(vals)) = (original, &old) {
        if vals.len() == cells.len() && vals.iter().zip(cells).all(|(v, c)| display(v) == *c) { return o.to_string(); }
    }
    let mut out = String::from("(");
    for (k, c) in cells.iter().enumerate() {
        if k > 0 { out.push(','); }
        match old.as_ref().and_then(|v| v.get(k)).filter(|v| display(v) == *c) {
            Some(v) => out.push_str(v),
            None => out.push_str(&encode(c, columns.get(k).map_or(Kind::Text, |c| c.kind))),
        }
    }
    out.push(')');
    out
}

/// Each INSERT of table `t`'s data, in order, with its lines: read a line at a time, only the
/// lines of the statement under way held. Statements sharing a line with the one before are left
/// out (lines are what changes). False when cancelled.
fn each_insert(map: &Map, t: usize, line: &mut impl FnMut(usize) -> String, cancel: &AtomicBool, mut f: impl FnMut(sqlmap::Stmt, &[String])) -> bool {
    for s in map.of(t, Some(Part::Data)) {
        let mut sc = sqlmap::Statements::new();
        let mut buf: Vec<String> = Vec::new();
        let mut buf_from = s.first;
        let mut prev_last: Option<usize> = None;
        for pos in s.first..s.end {
            if (pos - s.first) % 4096 == 0 && cancel.load(Ordering::Relaxed) { return false; }
            let l = line(pos);
            let done = sc.line(&l);
            buf.push(l);
            for x in done {
                let (first, last) = (x.first + s.first, x.last + s.first);
                let alone = prev_last.is_none_or(|p| first > p);
                prev_last = Some(last);
                if alone && x.insert && first >= buf_from {
                    f(sqlmap::Stmt { first, last, insert: true }, &buf[first - buf_from..=last - buf_from]);
                }
            }
            // Only the lines of a statement under way are kept.
            let keep_from = sc.open_from().map_or(pos + 1, |r| r + s.first);
            if keep_from > buf_from {
                let k = (keep_from - buf_from).min(buf.len());
                buf.drain(..k);
                buf_from += k;
            }
        }
    }
    true
}

/// A range of lines added to `v`, merged with the last one when they touch.
fn push_range(v: &mut Vec<Range<usize>>, r: Range<usize>) {
    match v.last_mut() {
        Some(l) if l.end >= r.start => l.end = l.end.max(r.end),
        _ => v.push(r),
    }
}

// ---- A sample --------------------------------------------------------------------------------

/// Each table's first `keep` rows kept, the others' INSERTs cut: the INSERT holding the last
/// row kept ends after it, the ones after it go (their frame stays).
pub fn sample(map: &Map, keep: u64, mut line: impl FnMut(usize) -> String, cancel: &AtomicBool) -> Option<Edit> {
    let mut e = Edit::default();
    for t in 0..map.tables.len() {
        let mut kept = 0u64;
        let ok = each_insert(map, t, &mut line, cancel, |st, lines| {
            if kept >= keep {
                push_range(&mut e.gone, st.first..st.last + 1);
                return;
            }
            let text = lines.join("\n");
            let Some((from, _)) = values_start(&text) else { return };
            let groups = tuples(&text, from);
            if kept + groups.len() as u64 <= keep {
                kept += groups.len() as u64;
                return;
            }
            let cut = groups[(keep - kept) as usize - 1].end;
            kept = keep;
            // The line the cut falls in, and where in it.
            let mut at = 0;
            for (k, l) in lines.iter().enumerate() {
                if cut <= at + l.len() {
                    let pos = st.first + k;
                    e.changes.push((pos, format!("{};", &l[..cut - at])));
                    if pos < st.last { push_range(&mut e.gone, pos + 1..st.last + 1); }
                    break;
                }
                at += l.len() + 1;
            }
        });
        if !ok { return None; }
    }
    e.gone = merge(e.gone);
    Some(e)
}

// ---- A table's rows, taken out and put back --------------------------------------------------

/// A table's rows as a table: its columns, the INSERT's start to write them back with, each
/// row's group of values as the dump had it, and the rows as CSV (titles first, every field
/// quoted, NULL as `\N`).
pub struct Extract {
    pub columns: Vec<Column>,
    pub prefix: String,
    pub tuples: Vec<String>,
    pub csv: Vec<u8>,
}

fn csv_field(out: &mut Vec<u8>, s: &str) {
    out.push(b'"');
    for &c in s.as_bytes() {
        if c == b'"' { out.push(b'"'); }
        out.push(c);
    }
    out.push(b'"');
}

/// Table `t`'s rows, from its INSERTs. Columns from its CREATE TABLE (or the INSERT's column
/// list); an error when a row has another count of values.
pub fn extract(map: &Map, t: usize, mut line: impl FnMut(usize) -> String, cancel: &AtomicBool) -> Result<Extract, String> {
    let structure: Vec<String> = map.of(t, Some(Part::Structure)).flat_map(|s| s.first..s.end).map(&mut line).collect();
    let mut columns = columns_of(structure.iter().map(String::as_str));
    let name = &map.tables[t].name;
    let mut prefix = None;
    let mut tuple_texts = Vec::new();
    let mut csv = Vec::new();
    let mut rows: Vec<Vec<String>> = Vec::new();
    let ok = each_insert(map, t, &mut line, cancel, |_, lines| {
        let text = lines.join("\n");
        let Some((from, list)) = values_start(&text) else { return };
        if prefix.is_none() {
            let mut p = text[..from].trim_end().to_string();
            p.push(' ');
            prefix = Some(p);
            if let Some(list) = list {
                // The INSERT names its columns: in its order, kinds from the CREATE.
                columns = list.iter().map(|n| Column { name: n.clone(), kind: columns.iter().find(|c| c.name == *n).map_or(Kind::Text, |c| c.kind) }).collect();
            }
        }
        for g in tuples(&text, from) {
            let raw = &text[g.clone()];
            let vals: Vec<String> = split_values(&raw[1..raw.len() - 1]).into_iter().map(display).collect();
            tuple_texts.push(raw.to_string());
            rows.push(vals);
        }
    });
    if !ok { return Err(String::new()); }
    let width = rows.first().map_or(columns.len(), Vec::len);
    if columns.len() != width {
        if columns.is_empty() {
            columns = (1..=width).map(|k| Column { name: format!("column {k}"), kind: Kind::Text }).collect();
        } else {
            return Err(format!("`{name}` has {} columns, its rows {width} values", columns.len()));
        }
    }
    if let Some(k) = rows.iter().position(|r| r.len() != width) {
        return Err(format!("row {} of `{name}` has {} values, the others {width}", k + 1, rows[k].len()));
    }
    for (k, c) in columns.iter().enumerate() {
        if k > 0 { csv.push(b','); }
        csv_field(&mut csv, &c.name);
    }
    csv.push(b'\n');
    for r in &rows {
        for (k, v) in r.iter().enumerate() {
            if k > 0 { csv.push(b','); }
            csv_field(&mut csv, v);
        }
        csv.push(b'\n');
    }
    let prefix = prefix.unwrap_or_else(|| format!("INSERT INTO `{}` VALUES ", name.replace('`', "``")));
    Ok(Extract { columns, prefix, tuples: tuple_texts, csv })
}

/// INSERTs of about this many bytes each, as mysqldump's.
const STATEMENT_BYTES: usize = 1 << 20;

/// Table `t`'s INSERTs replaced by `groups` (`tuple_of`'s), written as `prefix` starts them:
/// in place of the first INSERT; with none, before the data's closing frame (`ENABLE KEYS`,
/// `UNLOCK TABLES`); with no data at all, in a frame of their own after the structure.
pub fn put_back(map: &Map, t: usize, prefix: &str, groups: &[String], mut line: impl FnMut(usize) -> String) -> Edit {
    let mut e = Edit::default();
    let mut first_insert = None;
    let mut gone = Vec::new();
    each_insert(map, t, &mut line, &AtomicBool::new(false), |st, _| {
        first_insert.get_or_insert(st.first);
        push_range(&mut gone, st.first..st.last + 1);
    });
    e.gone = merge(gone);
    // With no INSERT: before the data's closing frame, else at its end.
    let (mut closing, mut data_end) = (None, None);
    if first_insert.is_none() {
        for s in map.of(t, Some(Part::Data)) {
            if closing.is_none() {
                closing = (s.first..s.end).find(|&pos| {
                    let u = line(pos).trim_start().to_ascii_uppercase();
                    (u.starts_with("/*!40000 ALTER TABLE") && u.contains("ENABLE KEYS")) || u.starts_with("UNLOCK TABLES")
                });
            }
            data_end = Some(s.end);
        }
    }
    let mut stmts = Vec::new();
    let mut cur = String::new();
    for g in groups {
        if !cur.is_empty() && cur.len() + g.len() + 2 > STATEMENT_BYTES {
            cur.push(';');
            stmts.push(std::mem::take(&mut cur));
        }
        if cur.is_empty() { cur.push_str(prefix); } else { cur.push(','); }
        cur.push_str(g);
    }
    if !cur.is_empty() { cur.push(';'); stmts.push(cur); }
    if stmts.is_empty() { return e; }
    let at = match (first_insert, closing, data_end) {
        (Some(a), _, _) => a,
        (None, Some(c), _) => c,
        (None, None, Some(d)) => d,
        (None, None, None) => {
            // No data: a frame of its own, after the table's last section.
            let after = map.of(t, None).map(|s| s.end).max().unwrap_or(map.lines);
            let n = format!("`{}`", map.tables[t].name.replace('`', "``"));
            let mut v = vec![String::new(), format!("LOCK TABLES {n} WRITE;"), format!("/*!40000 ALTER TABLE {n} DISABLE KEYS */;")];
            v.extend(stmts);
            v.push(format!("/*!40000 ALTER TABLE {n} ENABLE KEYS */;"));
            v.push("UNLOCK TABLES;".into());
            e.insert = Some((after, v));
            return e;
        }
    };
    e.insert = Some((at, stmts));
    e
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn definers_go() {
        let w = |s: &str| without_definer(s);
        assert_eq!(w("/*!50003 CREATE*/ /*!50017 DEFINER=`root`@`localhost`*/ /*!50003 TRIGGER `t` BEFORE INSERT ON `x` FOR EACH ROW BEGIN").as_deref(),
            Some("/*!50003 CREATE*/ /*!50003 TRIGGER `t` BEFORE INSERT ON `x` FOR EACH ROW BEGIN"));
        assert_eq!(w("/*!50013 DEFINER=`root`@`localhost` SQL SECURITY DEFINER */").as_deref(), Some("/*!50013 SQL SECURITY DEFINER */"));
        assert_eq!(w("CREATE DEFINER=`app`@`%` PROCEDURE `p`()").as_deref(), Some("CREATE PROCEDURE `p`()"));
        assert_eq!(w("CREATE DEFINER = 'app'@'10.0.%' FUNCTION f()").as_deref(), Some("CREATE FUNCTION f()"));
        assert_eq!(w("CREATE DEFINER=CURRENT_USER() VIEW v AS SELECT 1").as_deref(), Some("CREATE VIEW v AS SELECT 1"));
        assert_eq!(w("CREATE DEFINER=root@localhost EVENT e").as_deref(), Some("CREATE EVENT e"));
        assert_eq!(w("/*!50106 CREATE*/ /*!50117 DEFINER=`root`@`localhost`*/ /*!50106 EVENT `e` ON SCHEDULE").as_deref(), Some("/*!50106 CREATE*/ /*!50106 EVENT `e` ON SCHEDULE"));
        assert_eq!(w("SQL SECURITY DEFINER"), None);
        assert_eq!(w("SELECT 'DEFINER=`x`@`y`'"), None);
    }

    #[test]
    fn mariadb_reads_it() {
        let m = |s: &str| for_target(s, Target::MariaDb);
        assert_eq!(m(") ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;").as_deref(), Some(") ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;"));
        assert_eq!(m("  `n` varchar(9) COLLATE utf8mb4_0900_as_cs,").as_deref(), Some("  `n` varchar(9) COLLATE utf8mb4_bin,"));
        assert_eq!(m("CREATE DATABASE `a` /*!40100 DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci */ /*!80016 DEFAULT ENCRYPTION='N' */;").as_deref(),
            Some("CREATE DATABASE `a` /*!40100 DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci */;"));
        assert_eq!(m("/*!50003 SET collation_connection  = utf8mb4_fr_0900_ai_ci */ ;").as_deref(), Some("/*!50003 SET collation_connection  = utf8mb4_unicode_ci */ ;"));
        assert_eq!(m(") ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;"), None);
        // Quoted text and MariaDB's own forms left alone.
        assert_eq!(m("  `utf8mb4_0900_ai_ci` int COMMENT 'utf8mb4_0900_ai_ci',"), None);
        assert_eq!(m("  `id` uuid NOT NULL DEFAULT uuid(),"), None);
        assert_eq!(m("/*!80000 SET SESSION x=1 */;").as_deref(), Some(";"));
    }

    #[test]
    fn mysql_reads_it() {
        let m = |s: &str| for_target(s, Target::MySql8);
        assert_eq!(m(") ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_uca1400_ai_ci;").as_deref(), Some(") ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;"));
        assert_eq!(m("  `n` varchar(9) COLLATE utf8mb4_uca1400_french_as_cs,").as_deref(), Some("  `n` varchar(9) COLLATE utf8mb4_0900_as_cs,"));
        assert_eq!(m("  `n` varchar(9) COLLATE utf8mb3_uca1400_ai_ci,").as_deref(), Some("  `n` varchar(9) COLLATE utf8mb3_unicode_ci,"));
        assert_eq!(m("  `n` varchar(9) COLLATE utf8mb4_general_nopad_ci,").as_deref(), Some("  `n` varchar(9) COLLATE utf8mb4_general_ci,"));
        assert_eq!(m("  `n` varchar(9) COLLATE utf8mb4_nopad_bin,").as_deref(), Some("  `n` varchar(9) COLLATE utf8mb4_bin,"));
        assert_eq!(m("  `id` uuid NOT NULL DEFAULT uuid(),").as_deref(), Some("  `id` char(36) NOT NULL DEFAULT (uuid()),"));
        assert_eq!(m("  `ip` inet6 DEFAULT NULL,").as_deref(), Some("  `ip` varchar(39) DEFAULT NULL,"));
        assert_eq!(m("  `d` date DEFAULT curdate(),").as_deref(), Some("  `d` date DEFAULT (curdate()),"));
        assert_eq!(m("  `t` timestamp NOT NULL DEFAULT current_timestamp() ON UPDATE current_timestamp(),"), None);
        assert_eq!(m("  `s` text DEFAULT 'a, b',").as_deref(), Some("  `s` text DEFAULT ('a, b'),"));
        assert_eq!(m("  `j` longtext CHARACTER SET utf8mb4 COLLATE utf8mb4_bin DEFAULT NULL CHECK (json_valid(`j`)),"), None);
        assert_eq!(m("  `n` int(11) DEFAULT 0,"), None);
        assert_eq!(m(") ENGINE=Aria DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_general_ci PAGE_CHECKSUM=1 TRANSACTIONAL=1 ROW_FORMAT=PAGE;").as_deref(),
            Some(") ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_general_ci;"));
        assert_eq!(m("/*!100100 SET x=1 */;").as_deref(), Some(";"));
        assert_eq!(m("/*M!100616 SET @OLD_NOTE_VERBOSITY=@@NOTE_VERBOSITY, NOTE_VERBOSITY=0 */;"), None);
        assert_eq!(m(") ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;"), None);
        // MySQL 5.7: MySQL 8's and MariaDB's own, and utf8mb3 by its old name.
        let m = |s: &str| for_target(s, Target::MySql57);
        assert_eq!(m(") ENGINE=InnoDB DEFAULT CHARSET=utf8mb3 COLLATE=utf8mb3_general_ci;").as_deref(), Some(") ENGINE=InnoDB DEFAULT CHARSET=utf8 COLLATE=utf8_general_ci;"));
        assert_eq!(m(") ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;").as_deref(), Some(") ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;"));
        assert_eq!(m("  `n` varchar(9) COLLATE utf8mb4_uca1400_ai_ci,").as_deref(), Some("  `n` varchar(9) COLLATE utf8mb4_unicode_ci,"));
        assert_eq!(m("  `id` uuid NOT NULL DEFAULT uuid(),").as_deref(), Some("  `id` char(36) NOT NULL DEFAULT uuid(),"));
    }

    #[test]
    fn whole_dumps_for_another_server() {
        let maria = "/*M!999999\\- enable the sandbox mode */ \n-- MariaDB dump 10.19-11.4.2-MariaDB\n/*!40101 SET NAMES utf8mb4 */;\nSET GLOBAL gtid_slave_pos='0-1-42';\n\nDROP TABLE IF EXISTS `t`;\nCREATE TABLE `t` (\n  `id` uuid NOT NULL,\n  `v` text DEFAULT 'x'\n) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_uca1400_ai_ci;\n\nLOCK TABLES `t` WRITE;\nINSERT INTO `t` VALUES ('0-1','utf8mb4_uca1400_ai_ci');\nUNLOCK TABLES;\n";
        let l: Vec<String> = maria.lines().map(str::to_string).collect();
        let m = sqlmap::map_lines(l.iter().map(String::as_str));
        assert_eq!(m.tool, Some("MariaDB"));
        let e = load_in(&m, Target::MySql8, |p| l[p].clone());
        assert_eq!(e.gone, [0..1, 3..4]);
        assert_eq!(e.changes.len(), 3, "{:?}", e.changes);
        assert!(e.changes.iter().all(|(p, _)| *p < 11), "the data left alone");
        assert!(load_in(&m, Target::MariaDb, |p| l[p].clone()).is_empty());

        let mysql = "-- MySQL dump 10.13  Distrib 8.4.0\nSET @@SESSION.SQL_LOG_BIN= 0;\n\n--\n-- GTID state at the beginning of the backup \n--\n\nSET @@GLOBAL.GTID_PURGED=/*!80000 '+'*/ '3e11fa47-71ca-11e1-9e33-c80aa9429562:1-5,\n4e11fa47-71ca-11e1-9e33-c80aa9429562:1-9';\n\nCREATE TABLE `t` (\n  `id` int NOT NULL\n) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;\n";
        let l: Vec<String> = mysql.lines().map(str::to_string).collect();
        let m = sqlmap::map_lines(l.iter().map(String::as_str));
        let e = load_in(&m, Target::MariaDb, |p| l[p].clone());
        assert_eq!((e.gone.len(), e.gone[0].clone()), (1, 7..9));
        assert_eq!(e.changes.len(), 1);
        assert!(load_in(&m, Target::MySql8, |p| l[p].clone()).is_empty());
        let g = without_gtid(&m, |p| l[p].clone()).gone;
        assert_eq!((g.len(), g[0].clone()), (1, 7..9));
    }

    #[test]
    fn values_read_and_written() {
        let s = "INSERT INTO `t` VALUES (1,'a,b',NULL,'it\\'s'),(2,'(x)','l''e\\n',0x0aff),(3,_binary 'x\\0',-1.5e3,'');";
        let (from, cols) = values_start(s).unwrap();
        assert!(cols.is_none());
        let g = tuples(s, from);
        assert_eq!(g.len(), 3);
        let v: Vec<String> = split_values(&s[g[0].start + 1..g[0].end - 1]).into_iter().map(display).collect();
        assert_eq!(v, ["1", "a,b", "\\N", "it's"]);
        let v: Vec<String> = split_values(&s[g[1].start + 1..g[1].end - 1]).into_iter().map(display).collect();
        assert_eq!(v, ["2", "(x)", "l'e\n", "0x0aff"]);
        let cols = [Column { name: "id".into(), kind: Kind::Number }, Column { name: "a".into(), kind: Kind::Text }, Column { name: "b".into(), kind: Kind::Number }, Column { name: "c".into(), kind: Kind::Binary }];
        // Unchanged: the group as it was, byte for byte.
        assert_eq!(tuple_of(&v, Some(&s[g[1].clone()]), &cols), "(2,'(x)','l''e\\n',0x0aff)");
        // One cell changed: the others as they were.
        let mut w = v.clone();
        w[1] = "new 'one'".into();
        assert_eq!(tuple_of(&w, Some(&s[g[1].clone()]), &cols), "(2,'new \\'one\\'','l''e\\n',0x0aff)");
        // A new row: by the columns' kinds.
        let n = ["7".to_string(), "x".into(), "\\N".into(), "0x00".into()];
        assert_eq!(tuple_of(&n, None, &cols), "(7,'x',NULL,0x00)");
        let n = ["7a".to_string(), "5".into(), "".into(), "zz".into()];
        assert_eq!(tuple_of(&n, None, &cols), "('7a','5','','zz')");
        let (from, cols) = values_start("INSERT INTO `t` (`id`, `v`) VALUES\n(1, 'a')").unwrap();
        assert_eq!(cols.unwrap(), ["id", "v"]);
        assert_eq!(from, "INSERT INTO `t` (`id`, `v`) VALUES".len());
    }

    const DUMP: &str = "-- MySQL dump 10.13
/*!40101 SET @OLD_CHARACTER_SET_CLIENT=@@CHARACTER_SET_CLIENT */;

DROP TABLE IF EXISTS `t`;
CREATE TABLE `t` (
  `id` int NOT NULL AUTO_INCREMENT,
  `v` varchar(20) COLLATE utf8mb4_0900_ai_ci DEFAULT NULL,
  `b` blob,
  PRIMARY KEY (`id`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4;

LOCK TABLES `t` WRITE;
/*!40000 ALTER TABLE `t` DISABLE KEYS */;
INSERT INTO `t` VALUES (1,'a',NULL),(2,'b',0x00ff),(3,'c;d',NULL);
INSERT INTO `t` VALUES (4,'d',NULL),(5,'e',NULL);
/*!40000 ALTER TABLE `t` ENABLE KEYS */;
UNLOCK TABLES;

DROP TABLE IF EXISTS `u`;
CREATE TABLE `u` (
  `id` int NOT NULL
) ENGINE=InnoDB;

LOCK TABLES `u` WRITE;
INSERT INTO `u` (`id`) VALUES
(10),
(11),
(12);
UNLOCK TABLES;
/*!40101 SET CHARACTER_SET_CLIENT=@OLD_CHARACTER_SET_CLIENT */;
";

    fn lines() -> Vec<String> {
        DUMP.lines().map(str::to_string).collect()
    }

    fn apply(e: &Edit) -> Vec<String> {
        let mut l = lines();
        for (p, n) in &e.changes { l[*p] = n.clone(); }
        let mut out = Vec::new();
        for (k, x) in l.iter().enumerate() {
            if let Some((at, ins)) = &e.insert { if *at == k { out.extend(ins.iter().cloned()); } }
            if !e.gone.iter().any(|r| r.contains(&k)) { out.push(x.clone()); }
        }
        if let Some((at, ins)) = &e.insert { if *at == l.len() { out.extend(ins.iter().cloned()); } }
        out
    }

    #[test]
    fn a_sample_keeps_the_first_rows() {
        let l = lines();
        let m = sqlmap::map_lines(l.iter().map(String::as_str));
        let no = AtomicBool::new(false);
        let out = apply(&sample(&m, 2, |p| l[p].clone(), &no).unwrap());
        assert!(out.contains(&"INSERT INTO `t` VALUES (1,'a',NULL),(2,'b',0x00ff);".to_string()));
        assert!(!out.iter().any(|x| x.contains("(4,'d'")));
        assert!(out.contains(&"(11);".to_string()) && !out.contains(&"(12);".to_string()));
        assert!(out.contains(&"UNLOCK TABLES;".to_string()) && out.contains(&"/*!40000 ALTER TABLE `t` ENABLE KEYS */;".to_string()));
        let again = sqlmap::map_lines(out.iter().map(String::as_str));
        assert_eq!((again.totals(0).tuples, again.totals(1).tuples), (2, 2));
        // More than there is: nothing changes.
        assert!(sample(&m, 100, |p| l[p].clone(), &no).unwrap().is_empty());
        let out = apply(&sample(&m, 4, |p| l[p].clone(), &no).unwrap());
        assert!(out.contains(&"INSERT INTO `t` VALUES (4,'d',NULL);".to_string()));
    }

    #[test]
    fn rows_out_and_back() {
        let l = lines();
        let m = sqlmap::map_lines(l.iter().map(String::as_str));
        let no = AtomicBool::new(false);
        let x = extract(&m, 0, |p| l[p].clone(), &no).unwrap();
        assert_eq!(x.columns.iter().map(|c| (c.name.as_str(), c.kind)).collect::<Vec<_>>(), [("id", Kind::Number), ("v", Kind::Text), ("b", Kind::Binary)]);
        assert_eq!(x.prefix, "INSERT INTO `t` VALUES ");
        assert_eq!(x.tuples.len(), 5);
        assert_eq!(String::from_utf8(x.csv.clone()).unwrap().lines().take(3).collect::<Vec<_>>(), ["\"id\",\"v\",\"b\"", "\"1\",\"a\",\"\\N\"", "\"2\",\"b\",\"0x00ff\""]);
        // Back as they were: one INSERT, the same groups.
        let e = put_back(&m, 0, &x.prefix, &x.tuples, |p| l[p].clone());
        let out = apply(&e);
        assert!(out.contains(&"INSERT INTO `t` VALUES (1,'a',NULL),(2,'b',0x00ff),(3,'c;d',NULL),(4,'d',NULL),(5,'e',NULL);".to_string()));
        assert_eq!(sqlmap::map_lines(out.iter().map(String::as_str)).totals(0).tuples, 5);
        // The column list of an INSERT is kept, and its columns read from it.
        let y = extract(&m, 1, |p| l[p].clone(), &no).unwrap();
        assert_eq!(y.prefix, "INSERT INTO `u` (`id`) VALUES ");
        assert_eq!(y.tuples, ["(10)", "(11)", "(12)"]);
        let out = apply(&put_back(&m, 1, &y.prefix, &["(10)".into(), "(13)".into()], |p| l[p].clone()));
        assert!(out.contains(&"INSERT INTO `u` (`id`) VALUES (10),(13);".to_string()) && !out.contains(&"(11),".to_string()));
        // No row: the INSERTs go, the frame stays.
        let out = apply(&put_back(&m, 0, &x.prefix, &[], |p| l[p].clone()));
        assert!(!out.iter().any(|x| x.starts_with("INSERT INTO `t`")) && out.contains(&"LOCK TABLES `t` WRITE;".to_string()));
    }

    #[test]
    fn rows_into_a_table_with_no_data() {
        let l: Vec<String> = "CREATE TABLE `t` (\n  `id` int\n);\n\nCREATE TABLE `u` (\n  `id` int\n);".lines().map(str::to_string).collect();
        let m = sqlmap::map_lines(l.iter().map(String::as_str));
        let e = put_back(&m, 0, "INSERT INTO `t` VALUES ", &["(1)".into()], |p| l[p].clone());
        let (at, v) = e.insert.unwrap();
        assert_eq!(at, 3);
        assert_eq!(v, ["", "LOCK TABLES `t` WRITE;", "/*!40000 ALTER TABLE `t` DISABLE KEYS */;", "INSERT INTO `t` VALUES (1);", "/*!40000 ALTER TABLE `t` ENABLE KEYS */;", "UNLOCK TABLES;"]);
    }

    #[test]
    fn existing_tables_kept_definers_and_collations() {
        let l = lines();
        let m = sqlmap::map_lines(l.iter().map(String::as_str));
        let out = apply(&keep_existing(&m, |p| l[p].clone()));
        assert!(!out.iter().any(|x| x.starts_with("DROP TABLE")));
        assert!(out.contains(&"CREATE TABLE IF NOT EXISTS `t` (".to_string()));
        let e = load_in(&m, Target::MariaDb, |p| l[p].clone());
        assert_eq!(e.changes.len(), 1);
        assert!(e.changes[0].1.contains("COLLATE utf8mb4_unicode_ci"));
    }
}
