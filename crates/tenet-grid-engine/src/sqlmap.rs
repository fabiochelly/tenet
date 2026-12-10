//! The map of a MySQL or MariaDB dump (mysqldump, mariadb-dump, phpMyAdmin) read as raw text,
//! one line per row: its sections, each a run of whole lines — per table its structure, its data
//! and its triggers; around them the dump's header, its footer, databases, routines.
//!
//! A section takes the comments and blank lines before its first statement ("-- Dumping data for
//! table `t`"), and the statements that only frame it (`LOCK TABLES`, `UNLOCK TABLES`,
//! `ALTER TABLE … DISABLE KEYS`, the `SET`s around a `CREATE TABLE`): deleting one leaves a dump
//! that still loads, emptying a table's data leaves it created and empty.
//!
//! One pass over the lines, statement by statement: strings (backslash escapes, doubled quotes),
//! quoted names, `--` `#` and `/* */` comments, MySQL's `/*!50003 … */` read as the code they hold,
//! the client's `DELIMITER`. Only a statement's first bytes are kept, to tell what it is; an
//! INSERT of a megabyte goes by at memchr's speed through its strings.

use crate::table::State;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// What a statement's first bytes tell: enough for `CREATE … VIEW` after its `DEFINER` and
/// `SQL SECURITY`, never a long column list.
const HEAD_MAX: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Part {
    /// `DROP TABLE`, `CREATE TABLE`, `ALTER TABLE` (keys, constraints), `CREATE INDEX`, a view.
    Structure,
    /// `INSERT`, `REPLACE`, framed by `LOCK TABLES` and `DISABLE KEYS`.
    Data,
    /// `CREATE TRIGGER … ON` the table.
    Triggers,
}

impl Part {
    pub fn label(self) -> &'static str {
        match self { Part::Structure => "Structure", Part::Data => "Data", Part::Triggers => "Triggers" }
    }
}

/// What a section is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum What {
    /// A part of `Map::tables[i]`.
    Table(usize, Part),
    /// Before the first table: the dump's comments and its `SET`s.
    Header,
    /// After the last table: the `SET`s put back, "Dump completed".
    Footer,
    /// Between tables, and none of theirs.
    Other,
    /// `CREATE DATABASE`, `USE`: the database the tables after it go to.
    Database(String),
    /// Procedures, functions, events.
    Routines,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Section {
    pub what: What,
    /// Its lines: positions among the table's data rows, `first..end`.
    pub first: usize,
    pub end: usize,
    /// Its lines' bytes, line breaks counted (one byte each).
    pub bytes: u64,
    /// INSERT and REPLACE statements.
    pub inserts: u64,
    /// The rows they hold: their groups of values.
    pub tuples: u64,
}

impl Section {
    pub fn lines(&self) -> usize {
        self.end - self.first
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableInfo {
    /// The database it was dumped from, when the dump names one (`USE`, `db`.`t`).
    pub db: Option<String>,
    pub name: String,
    /// A view (`CREATE VIEW`), not a table.
    pub view: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Map {
    /// Every section, in the file's order, covering every line.
    pub sections: Vec<Section>,
    /// The tables and views, in the order they first come.
    pub tables: Vec<TableInfo>,
    /// The lines read.
    pub lines: usize,
    /// "MySQL", "MariaDB", "phpMyAdmin": what the first lines say wrote it.
    pub tool: Option<&'static str>,
}

/// One table's figures, its parts summed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    pub bytes: u64,
    pub data_bytes: u64,
    pub inserts: u64,
    pub tuples: u64,
    pub structure: bool,
    pub data: bool,
    pub triggers: bool,
}

impl Totals {
    fn add(&mut self, s: &Section) {
        self.bytes += s.bytes;
        self.inserts += s.inserts;
        self.tuples += s.tuples;
        match s.what {
            What::Table(_, Part::Structure) => self.structure = true,
            What::Table(_, Part::Data) => { self.data = true; self.data_bytes += s.bytes; }
            What::Table(_, Part::Triggers) => self.triggers = true,
            _ => {}
        }
    }
}

impl Map {
    /// The sections of table `t`, of `part` (None: all of them).
    pub fn of(&self, t: usize, part: Option<Part>) -> impl Iterator<Item = &Section> + '_ {
        self.sections.iter().filter(move |s| matches!(s.what, What::Table(i, p) if i == t && part.is_none_or(|q| q == p)))
    }

    pub fn totals(&self, t: usize) -> Totals {
        let mut x = Totals::default();
        for s in self.of(t, None) { x.add(s); }
        x
    }

    /// Every table's totals, in one pass.
    pub fn all_totals(&self) -> Vec<Totals> {
        let mut v = vec![Totals::default(); self.tables.len()];
        for s in &self.sections {
            if let What::Table(t, _) = s.what { v[t].add(s); }
        }
        v
    }

    /// Whether the dump names more than one database: the tables then say theirs.
    pub fn several_databases(&self) -> bool {
        let mut first = None;
        self.tables.iter().filter_map(|t| t.db.as_deref()).any(|d| *first.get_or_insert(d) != d)
    }

    /// The section holding line `pos`.
    pub fn section_at(&self, pos: usize) -> Option<usize> {
        let k = self.sections.partition_point(|s| s.end <= pos);
        (k < self.sections.len() && self.sections[k].first <= pos).then_some(k)
    }

    /// The lines of `sections` (indices), as sorted ranges, those touching merged.
    pub fn ranges(&self, sections: impl IntoIterator<Item = usize>) -> Vec<std::ops::Range<usize>> {
        let mut v: Vec<_> = sections.into_iter().map(|i| self.sections[i].first..self.sections[i].end).collect();
        v.sort_by_key(|r| r.start);
        let mut out: Vec<std::ops::Range<usize>> = Vec::with_capacity(v.len());
        for r in v {
            match out.last_mut() {
                Some(l) if l.end >= r.start => l.end = l.end.max(r.end),
                _ => out.push(r),
            }
        }
        out
    }

    /// This map once `ranges` (sorted, apart, from `ranges`) are deleted: the sections wholly in
    /// them gone, the others moved up. What the table shows at once, before a new map is read.
    pub fn without(&self, ranges: &[std::ops::Range<usize>]) -> Map {
        let gone_before = |pos: usize| -> usize { ranges.iter().map(|r| r.end.min(pos).saturating_sub(r.start)).sum() };
        let mut m = Map { sections: Vec::with_capacity(self.sections.len()), tables: self.tables.clone(), lines: self.lines - gone_before(self.lines), tool: self.tool };
        for s in &self.sections {
            let (first, end) = (s.first - gone_before(s.first), s.end - gone_before(s.end));
            if first == end { continue; }
            m.sections.push(Section { first, end, ..s.clone() });
        }
        m
    }
}

/// Whether the first lines look like a MySQL or MariaDB dump (for a file whose name says nothing).
pub fn tool_of(first_lines: &[&str]) -> Option<&'static str> {
    for l in first_lines.iter().take(12) {
        let l = l.trim_start_matches('\u{feff}');
        if l.starts_with("-- MySQL dump") { return Some("MySQL"); }
        if l.starts_with("-- MariaDB dump") || l.starts_with("/*M!999999") { return Some("MariaDB"); }
        if l.starts_with("-- phpMyAdmin SQL Dump") { return Some("phpMyAdmin"); }
    }
    None
}

/// The map of the table's lines (a raw text tab). None when cancelled. Progress: lines read.
pub fn map_of(st: &State, cancel: &AtomicBool, progress: Option<&AtomicUsize>) -> Option<Map> {
    let n = st.len();
    let mut s = Scanner::new();
    let mut tmp = Vec::new();
    let mut firsts: Vec<String> = Vec::new();
    for pos in 0..n {
        if pos % 65_536 == 0 {
            if cancel.load(Ordering::Relaxed) { return None; }
            if let Some(p) = progress { p.store(pos, Ordering::Relaxed); }
        }
        let id = st.data_id(pos);
        st.with_cell(id, 0, &mut tmp, |line| {
            if pos < 12 { firsts.push(line.to_string()); }
            s.line(line.as_bytes());
        });
    }
    let mut m = s.finish();
    m.tool = tool_of(&firsts.iter().map(String::as_str).collect::<Vec<_>>());
    Some(m)
}

/// The map of lines given one by one.
pub fn map_lines<'a>(lines: impl IntoIterator<Item = &'a str>) -> Map {
    let mut s = Scanner::new();
    let mut firsts = Vec::new();
    for l in lines {
        if firsts.len() < 12 { firsts.push(l); }
        s.line(l.as_bytes());
    }
    let mut m = s.finish();
    m.tool = tool_of(&firsts);
    m
}

// ---- Auto-increment values ----------------------------------------------------

fn is_word_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c >= 0x80
}

/// `line` without the table option `AUTO_INCREMENT=n` (a `CREATE TABLE`'s last line,
/// phpMyAdmin's `MODIFY … AUTO_INCREMENT, AUTO_INCREMENT=n`), the spaces (and a comma) before it
/// going with it; quoted text and comments left alone. The column attribute `AUTO_INCREMENT`,
/// which has no value, stays. None when there is none.
pub fn without_auto_increment(line: &str) -> Option<String> {
    const KW: &[u8] = b"AUTO_INCREMENT";
    let b = line.as_bytes();
    let mut out = String::new();
    let (mut i, mut last) = (0, 0);
    let mut quote: Option<u8> = None;
    while i < b.len() {
        let c = b[i];
        if let Some(q) = quote {
            if c == b'\\' && q != b'`' { i += 2; continue; }
            if c == q { quote = None; }
            i += 1;
            continue;
        }
        match c {
            b'\'' | b'"' | b'`' => { quote = Some(c); i += 1; }
            b'#' => break,
            b'-' if is_line_comment(b, i) => break,
            b'A' | b'a' if b[i..].len() >= KW.len() && b[i..i + KW.len()].eq_ignore_ascii_case(KW) && (i == 0 || !is_word_byte(b[i - 1])) => {
                let mut j = i + KW.len();
                while j < b.len() && b[j] == b' ' { j += 1; }
                if j < b.len() && b[j] == b'=' {
                    j += 1;
                    while j < b.len() && b[j] == b' ' { j += 1; }
                    let digits = j;
                    while j < b.len() && b[j].is_ascii_digit() { j += 1; }
                    if j > digits && (j == b.len() || !is_word_byte(b[j])) {
                        let mut s = i;
                        while s > last && b[s - 1] == b' ' { s -= 1; }
                        if s > last && b[s - 1] == b',' {
                            s -= 1;
                            while s > last && b[s - 1] == b' ' { s -= 1; }
                        }
                        out.push_str(&line[last..s]);
                        last = j;
                        i = j;
                        continue;
                    }
                }
                i += KW.len();
            }
            _ => i += 1,
        }
    }
    if last == 0 { return None; }
    out.push_str(&line[last..]);
    Some(out)
}

/// Every line of the tables' structure holding an `AUTO_INCREMENT` value: (table, line, the
/// line without it). `line(pos)` gives a line's text. Data is never read: a value in a row that
/// looks like one stays.
pub fn auto_increments(map: &Map, mut line: impl FnMut(usize) -> String) -> Vec<(usize, usize, String)> {
    let mut v = Vec::new();
    for s in &map.sections {
        let What::Table(t, Part::Structure) = s.what else { continue };
        for pos in s.first..s.end {
            let l = line(pos);
            // Cheap first: most lines hold no such word.
            if !l.as_bytes().windows(14).any(|w| w.eq_ignore_ascii_case(b"AUTO_INCREMENT")) { continue; }
            if let Some(new) = without_auto_increment(&l) { v.push((t, pos, new)); }
        }
    }
    v
}

// ---- Reading statements -----------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Lex {
    Code,
    /// In a string or a quoted name, by its quote: `'` and `"` take backslash escapes, `` ` `` not.
    Quoted(u8),
    /// In a `/* */` comment that is not code.
    Comment,
}

/// What a statement is, for the map.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Class {
    Table { db: Option<String>, name: String, part: Part, view: bool },
    Database(String),
    Routines,
    /// Nothing of its own: it goes with the section it stands in (`SET`, `COMMIT`).
    Glue,
    /// Goes with the section it stands in, and ends it (`UNLOCK TABLES`).
    Close,
    /// Ends the section it stands in, and goes with what comes next: the dump's `SET @OLD_…`,
    /// a `SET @saved_… = @@…`.
    Loose,
}

/// A section being built, before it is pushed.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Key {
    Table(usize, Part),
    Database(String),
    Routines,
    Loose,
}

struct Scanner {
    lex: Lex,
    /// In a `/*! … */` comment, read as code.
    cond: bool,
    delim: Vec<u8>,
    in_stmt: bool,
    stmt_first: usize,
    head: Vec<u8>,
    depth: u32,
    groups: u64,
    /// Lines read.
    pos: usize,
    /// The bytes of each line not yet in a section: in `pending` or in the statement under way.
    held: Vec<u64>,
    held_from: usize,
    b: Builder,
    db: Option<String>,
    /// Every statement read, when asked for (`statements`).
    stmts: Option<Vec<Stmt>>,
}

/// A statement as `statements` gives it: its lines, and whether it is an INSERT or REPLACE.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stmt {
    pub first: usize,
    pub last: usize,
    pub insert: bool,
}

/// The statements of `lines` (a section's: sections start between statements), in order. One
/// that the lines leave open is not given.
pub fn statements<'a>(lines: impl IntoIterator<Item = &'a str>) -> Vec<Stmt> {
    let mut s = Statements::new();
    let mut v = Vec::new();
    for l in lines { v.extend(s.line(l)); }
    v
}

/// `statements` a line at a time: what each line ends, and where the one under way started.
pub struct Statements(Scanner);

impl Default for Statements {
    fn default() -> Self {
        Self::new()
    }
}

impl Statements {
    pub fn new() -> Statements {
        let mut s = Scanner::new();
        s.stmts = Some(Vec::new());
        Statements(s)
    }

    /// The statements ending on this line (positions from the first line given, 0).
    pub fn line(&mut self, l: &str) -> Vec<Stmt> {
        self.0.line(l.as_bytes());
        self.0.stmts.as_mut().map(std::mem::take).unwrap_or_default()
    }

    /// The first line of the statement under way, if one is.
    pub fn open_from(&self) -> Option<usize> {
        self.0.in_stmt.then_some(self.0.stmt_first)
    }
}

/// Bytes that matter in code: quotes, comment starts, parentheses, the delimiter's first byte
/// (set per delimiter), `*` of a `*/` closing a `/*!`.
fn code_stops(delim: u8) -> [bool; 256] {
    let mut t = [false; 256];
    for &c in b"'\"`-#/()*" { t[c as usize] = true; }
    t[delim as usize] = true;
    t
}

impl Scanner {
    fn new() -> Scanner {
        Scanner { lex: Lex::Code, cond: false, delim: b";".to_vec(), in_stmt: false, stmt_first: 0, head: Vec::new(), depth: 0, groups: 0, pos: 0, held: Vec::new(), held_from: 0, b: Builder::default(), db: None, stmts: None }
    }

    fn line(&mut self, l: &[u8]) {
        let pos = self.pos;
        self.pos += 1;
        self.held.push(l.len() as u64 + 1);
        let mut i = 0;
        // Between statements: a blank line, a comment, `DELIMITER`, or a statement starting.
        if !self.in_stmt && self.lex == Lex::Code {
            while i < l.len() && l[i].is_ascii_whitespace() { i += 1; }
            if i == l.len() { return self.trivia(pos, true); }
            if is_line_comment(l, i) { return self.trivia(pos, false); }
            if l.len() - i > 10 && l[i..i + 9].eq_ignore_ascii_case(b"DELIMITER") && l[i + 9].is_ascii_whitespace() {
                let rest = l[i + 10..].trim_ascii();
                let d = rest.split(|c| c.is_ascii_whitespace()).next().unwrap_or(b";");
                if !d.is_empty() { self.delim = d.to_vec(); }
                self.stmt_first = pos;
                self.head.clear();
                return self.end_stmt(pos);
            }
            if l[i..].starts_with(b"/*") && !l[i..].starts_with(b"/*!") && !l[i..].starts_with(b"/*M!") {
                // A comment alone on its line(s): trivia, unless code follows it on the line.
                if let Some(k) = find(&l[i + 2..], b"*/") {
                    let j = i + 2 + k + 2;
                    if l[j..].trim_ascii().is_empty() { return self.trivia(pos, false); }
                } else {
                    self.lex = Lex::Comment;
                    return self.trivia(pos, false);
                }
            }
        } else if !self.in_stmt && self.lex == Lex::Comment {
            match find(l, b"*/") {
                Some(k) if l[k + 2..].trim_ascii().is_empty() => { self.lex = Lex::Code; return self.trivia(pos, false); }
                Some(k) => { self.lex = Lex::Code; i = k + 2; }
                None => return self.trivia(pos, false),
            }
        }
        self.code(l, i, pos);
        // A line that held only the end of a comment, or a statement ended and nothing after.
        if !self.in_stmt && self.held_from <= pos && self.held.len() > (pos - self.held_from) {
            // Every line ended in a statement is taken by `end_stmt`; one left here held no code.
            if self.b.next_row() <= pos { self.trivia(pos, false); }
        }
    }

    /// Reads code from `i`: statements end on the delimiter, more may start on the same line.
    fn code(&mut self, l: &[u8], mut i: usize, pos: usize) {
        let mut stops = code_stops(self.delim[0]);
        let n = l.len();
        while i < n {
            match self.lex {
                Lex::Quoted(q) => {
                    // To the closing quote, past escapes and doubled quotes. A name's bytes go
                    // to the head (a string's do not: only its quotes).
                    let found = if q == b'`' { memchr::memchr(q, &l[i..]) } else { memchr::memchr2(q, b'\\', &l[i..]) };
                    let j = found.map_or(n, |k| i + k);
                    let to = if j < n && (l[j] == b'\\' || (j + 1 < n && l[j + 1] == q)) { (j + 2).min(n) } else { j };
                    if q != b'\'' { self.keep(&l[i..to]); }
                    if j == n { break; }
                    if to > j { i = to; continue; }
                    self.keep(&[q]);
                    self.lex = Lex::Code;
                    i = j + 1;
                }
                Lex::Comment => {
                    let Some(k) = find(&l[i..], b"*/") else { break };
                    i += k + 2;
                    self.lex = Lex::Code;
                }
                Lex::Code => {
                    if !self.in_stmt {
                        while i < n && l[i].is_ascii_whitespace() { i += 1; }
                        if i == n { return; }
                        if is_line_comment(l, i) { return; }
                        self.start_stmt(pos);
                    }
                    // Up to the next byte that matters, copied to the head while it has room.
                    let from = i;
                    while i < n && !stops[l[i] as usize] { i += 1; }
                    if self.head.len() < HEAD_MAX {
                        let take = (i - from).min(HEAD_MAX - self.head.len());
                        self.head.extend_from_slice(&l[from..from + take]);
                    }
                    if i == n { break; }
                    let c = l[i];
                    if c == self.delim[0] && l[i..].starts_with(&self.delim) && !self.cond {
                        i += self.delim.len();
                        self.end_stmt(pos);
                        stops = code_stops(self.delim[0]);
                        continue;
                    }
                    match c {
                        b'\'' | b'"' | b'`' => {
                            self.keep(&[c]);
                            self.lex = Lex::Quoted(c);
                            i += 1;
                        }
                        b'#' => break,
                        b'-' if is_line_comment(l, i) => break,
                        b'/' if l[i..].starts_with(b"/*!") || l[i..].starts_with(b"/*M!") => {
                            i += if l[i + 2] == b'M' { 4 } else { 3 };
                            while i < n && l[i].is_ascii_digit() { i += 1; }
                            self.cond = true;
                            self.space();
                        }
                        b'/' if l[i..].starts_with(b"/*") => {
                            i += 2;
                            self.lex = Lex::Comment;
                            self.space();
                        }
                        b'*' if self.cond && l[i..].starts_with(b"*/") => {
                            i += 2;
                            self.cond = false;
                            self.space();
                        }
                        b'(' => {
                            if self.depth == 0 { self.groups += 1; }
                            self.depth += 1;
                            if self.head.len() < HEAD_MAX { self.head.push(c); }
                            i += 1;
                        }
                        b')' => {
                            self.depth = self.depth.saturating_sub(1);
                            if self.head.len() < HEAD_MAX { self.head.push(c); }
                            i += 1;
                        }
                        _ => {
                            if self.head.len() < HEAD_MAX { self.head.push(c); }
                            i += 1;
                        }
                    }
                }
            }
        }
        // A line break inside a statement separates words as a space does.
        if self.in_stmt { self.space(); }
    }

    /// Bytes of the statement's head, while it has room.
    fn keep(&mut self, b: &[u8]) {
        let take = b.len().min(HEAD_MAX - self.head.len().min(HEAD_MAX));
        self.head.extend_from_slice(&b[..take]);
    }

    fn space(&mut self) {
        if self.head.len() < HEAD_MAX && self.head.last() != Some(&b' ') { self.head.push(b' '); }
    }

    fn start_stmt(&mut self, pos: usize) {
        self.in_stmt = true;
        self.stmt_first = pos;
        self.head.clear();
        self.depth = 0;
        self.groups = 0;
    }

    /// What the statement is, its INSERTs and their groups of values.
    fn classify(&mut self) -> (Class, u64, u64) {
        let t = tokens(&self.head);
        let c = classify(&t, self.db.as_deref());
        if let Class::Database(d) = &c { self.db = Some(d.clone()); }
        let insert = matches!(&c, Class::Table { part: Part::Data, .. }) && matches!(t.first().map(|t| t.up.as_str()), Some("INSERT" | "REPLACE"));
        if !insert { return (c, 0, 0); }
        // `INSERT INTO t (a, b) VALUES …`: a group before VALUES names the columns.
        let values = t.iter().position(|x| !x.quoted && matches!(x.up.as_str(), "VALUES" | "VALUE" | "SELECT"));
        let paren = t.iter().position(|x| !x.quoted && x.up == "(");
        let columns = matches!((paren, values), (Some(p), Some(v)) if p < v);
        (c, 1, self.groups.saturating_sub(columns as u64))
    }

    /// A statement ended on line `pos`: its lines (those not already taken by the statement
    /// before it on its first line) go to a section.
    fn end_stmt(&mut self, pos: usize) {
        self.in_stmt = false;
        let (class, inserts, tuples) = self.classify();
        if let Some(v) = &mut self.stmts { v.push(Stmt { first: self.stmt_first, last: pos, insert: inserts > 0 }); }
        let first = self.stmt_first.max(self.b.next_row());
        if first > pos { return; }
        let bytes = self.take_held(first, pos);
        self.b.stmt(first, pos, bytes, class, inserts, tuples);
    }

    fn trivia(&mut self, pos: usize, blank: bool) {
        let bytes = self.take_held(pos, pos);
        self.b.trivia(pos, blank, bytes);
    }

    /// The bytes of lines `first..=last`, which are no longer held.
    fn take_held(&mut self, first: usize, last: usize) -> u64 {
        debug_assert!(first >= self.held_from);
        let a = first - self.held_from;
        let b = last + 1 - self.held_from;
        let bytes: u64 = self.held[a..b].iter().sum();
        self.held.drain(..b);
        self.held_from = last + 1;
        bytes
    }

    fn finish(mut self) -> Map {
        // A statement the file leaves open: its lines still go somewhere.
        if self.in_stmt {
            let (class, _, _) = self.classify();
            let last = self.pos - 1;
            let first = self.stmt_first.max(self.b.next_row());
            if first <= last {
                let bytes = self.take_held(first, last);
                self.b.stmt(first, last, bytes, class, 0, 0);
            }
        }
        self.b.finish(self.pos)
    }
}

/// `--` followed by a space, a control character or the line's end; `#`.
pub(crate) fn is_line_comment(l: &[u8], i: usize) -> bool {
    l[i] == b'#' || (l[i..].starts_with(b"--") && l.get(i + 2).is_none_or(|&c| c <= b' '))
}

fn find(h: &[u8], n: &[u8]) -> Option<usize> {
    memchr::memmem::find(h, n)
}

// ---- Telling a statement ------------------------------------------------------

#[derive(Debug)]
struct Tok {
    /// As written: a word, a quoted name without its quotes, a punctuation character.
    text: String,
    /// Upper case, to compare words with keywords.
    up: String,
    quoted: bool,
}

impl Tok {
    fn new(text: String, quoted: bool) -> Tok {
        Tok { up: text.to_ascii_uppercase(), text, quoted }
    }
}

/// The head's words, quoted names, strings (as `'`) and punctuation.
fn tokens(h: &[u8]) -> Vec<Tok> {
    let mut v = Vec::new();
    let mut i = 0;
    while i < h.len() && v.len() < 64 {
        let c = h[i];
        if c.is_ascii_whitespace() { i += 1; continue; }
        if c == b'`' || c == b'"' {
            // The head keeps a quoted name's bytes between its quotes (doubled ones as they are).
            let mut j = i + 1;
            let mut name = Vec::new();
            while j < h.len() {
                if h[j] == c {
                    if h.get(j + 1) == Some(&c) { name.push(c); j += 2; continue; }
                    break;
                }
                name.push(h[j]);
                j += 1;
            }
            v.push(Tok::new(String::from_utf8_lossy(&name).into_owned(), true));
            i = j + 1;
            continue;
        }
        if c == b'\'' {
            // A string: its content was not kept, only the quotes.
            let j = h[i + 1..].iter().position(|&x| x == b'\'').map_or(h.len(), |k| i + 1 + k);
            v.push(Tok::new("'".into(), false));
            i = j + 1;
            continue;
        }
        if c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c >= 0x80 {
            let j = h[i..].iter().position(|&x| !(x.is_ascii_alphanumeric() || x == b'_' || x == b'$' || x >= 0x80)).map_or(h.len(), |k| i + k);
            v.push(Tok::new(String::from_utf8_lossy(&h[i..j]).into_owned(), false));
            i = j;
            continue;
        }
        v.push(Tok::new((c as char).to_string(), false));
        i += 1;
    }
    v
}

/// A name at `t[i..]`: `db`.`t` or `t`, quoted or not. The name as written, and where it ends.
fn name_at(t: &[Tok], i: usize) -> Option<(Option<String>, String, usize)> {
    let ok = |x: &Tok| x.quoted || is_word(&x.text);
    let a = t.get(i).filter(|a| ok(a))?;
    if t.get(i + 1).is_some_and(|d| d.text == "." && !d.quoted) {
        let b = t.get(i + 2).filter(|b| ok(b))?;
        return Some((Some(a.text.clone()), b.text.clone(), i + 3));
    }
    Some((None, a.text.clone(), i + 1))
}

fn is_word(s: &str) -> bool {
    s.bytes().next().is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c >= 0x80)
}

fn classify(t: &[Tok], db: Option<&str>) -> Class {
    let up = |i: usize| t.get(i).filter(|x| !x.quoted).map_or("", |x| x.up.as_str());
    // The dump's own `SET`s, put aside at its start and put back at its end, and a `SET` that
    // puts a setting aside (`@saved_cs_client = @@character_set_client`): it opens a frame, of
    // what comes next, never of what came before.
    if up(0) == "SET" && (t.iter().any(|x| !x.quoted && x.up.starts_with("OLD_")) || t.windows(2).any(|w| w[0].text == "@" && w[1].text == "@")) {
        return Class::Loose;
    }
    if up(0) == "UNLOCK" { return Class::Close; }
    let table = |i: usize, part: Part, view: bool| -> Class {
        match name_at(t, i) {
            Some((d, name, _)) => Class::Table { db: d.or_else(|| db.map(str::to_string)), name, part, view },
            None => Class::Glue,
        }
    };
    let skip = |mut i: usize, words: &[&str]| { while words.contains(&up(i)) { i += 1; } i };
    match up(0) {
        "DROP" => {
            let i = skip(1, &["TEMPORARY"]);
            match up(i) {
                "TABLE" | "TABLES" => table(skip(i + 1, &["IF", "EXISTS"]), Part::Structure, false),
                "VIEW" => table(skip(i + 1, &["IF", "EXISTS"]), Part::Structure, true),
                "TRIGGER" => Class::Glue,
                "PROCEDURE" | "FUNCTION" | "EVENT" => Class::Routines,
                "DATABASE" | "SCHEMA" => Class::Glue,
                _ => Class::Glue,
            }
        }
        "CREATE" => {
            // CREATE [OR REPLACE] [ALGORITHM = x] [DEFINER = u@h] [SQL SECURITY x] [TEMPORARY] …
            let mut i = 1;
            loop {
                match up(i) {
                    "OR" | "REPLACE" | "TEMPORARY" | "UNIQUE" | "FULLTEXT" | "SPATIAL" | "AGGREGATE" | "IF" | "NOT" | "EXISTS" => i += 1,
                    "ALGORITHM" => i += 3,
                    "SQL" => i += 3,
                    "DEFINER" => {
                        // DEFINER = `u`@`h`, 'u'@'%', u@h, CURRENT_USER[()]
                        i += 3;
                        if t.get(i).is_some_and(|x| x.text == "@") { i += 2; }
                        if t.get(i).is_some_and(|x| x.text == "(") && t.get(i + 1).is_some_and(|x| x.text == ")") { i += 2; }
                    }
                    _ => break,
                }
            }
            match up(i) {
                "TABLE" => table(skip(i + 1, &["IF", "NOT", "EXISTS"]), Part::Structure, false),
                "VIEW" => table(skip(i + 1, &["IF", "NOT", "EXISTS"]), Part::Structure, true),
                "INDEX" => {
                    // CREATE INDEX x ON t
                    match t.iter().position(|x| !x.quoted && x.up == "ON") {
                        Some(k) => table(k + 1, Part::Structure, false),
                        None => Class::Glue,
                    }
                }
                "TRIGGER" => match t.iter().position(|x| !x.quoted && x.up == "ON") {
                    Some(k) => table(k + 1, Part::Triggers, false),
                    None => Class::Glue,
                },
                "PROCEDURE" | "FUNCTION" | "EVENT" => Class::Routines,
                "DATABASE" | "SCHEMA" => match name_at(t, skip(i + 1, &["IF", "NOT", "EXISTS"])) {
                    Some((_, d, _)) => Class::Database(d),
                    None => Class::Glue,
                },
                _ => Class::Glue,
            }
        }
        "USE" => match name_at(t, 1) {
            Some((_, d, _)) => Class::Database(d),
            None => Class::Glue,
        },
        "INSERT" | "REPLACE" => {
            let i = skip(1, &["LOW_PRIORITY", "DELAYED", "HIGH_PRIORITY", "IGNORE", "INTO"]);
            table(i, Part::Data, false)
        }
        "LOCK" if up(1) == "TABLES" || up(1) == "TABLE" => {
            // One table locked for writing its rows; several: a frame of its own.
            let commas = t.iter().filter(|x| !x.quoted && x.text == ",").count();
            if commas == 0 { table(2, Part::Data, false) } else { Class::Glue }
        }
        "ALTER" => {
            let i = skip(1, &["ONLINE", "IGNORE"]);
            if up(i) != "TABLE" { return Class::Glue; }
            let Some((d, name, k)) = name_at(t, i + 1) else { return Class::Glue };
            let part = if matches!(up(k), "DISABLE" | "ENABLE") && up(k + 1) == "KEYS" { Part::Data } else { Part::Structure };
            Class::Table { db: d.or_else(|| db.map(str::to_string)), name, part, view: false }
        }
        "TRUNCATE" => table(skip(1, &["TABLE"]), Part::Data, false),
        _ => Class::Glue,
    }
}

// ---- Sections ---------------------------------------------------------------------

/// The table index of a name, made when first seen.
struct Names<'a> {
    tables: &'a mut Vec<TableInfo>,
    index: &'a mut std::collections::HashMap<(Option<String>, String), usize>,
}

impl Names<'_> {
    fn of(&mut self, db: Option<String>, name: String, view: bool) -> usize {
        let key = (db.clone(), name.clone());
        if let Some(&i) = self.index.get(&key) {
            if view { self.tables[i].view = true; }
            return i;
        }
        let i = self.tables.len();
        self.tables.push(TableInfo { db, name, view });
        self.index.insert(key, i);
        i
    }
}

#[derive(Default)]
struct Builder {
    sections: Vec<(Key, Section)>,
    tables: Vec<TableInfo>,
    index: std::collections::HashMap<(Option<String>, String), usize>,
    /// The last section still takes the statements that only frame it (no blank line since).
    open: bool,
    /// Lines read but in no section yet: comments, blank lines, framing statements.
    pending: Option<usize>,
    pending_bytes: u64,
    /// `pending` holds statements, not only comments.
    pending_stmts: bool,
    /// Lines up to here are in a section or pending.
    next: usize,
}

impl Builder {
    fn next_row(&self) -> usize {
        self.next
    }

    fn trivia(&mut self, pos: usize, blank: bool, bytes: u64) {
        if blank {
            self.open = false;
            if self.pending_stmts { self.flush(pos); }
        }
        self.pending.get_or_insert(pos);
        self.pending_bytes += bytes;
        self.next = pos + 1;
    }

    /// The pending lines up to `end` as a loose section.
    fn flush(&mut self, end: usize) {
        if let Some(p) = self.pending.take() {
            let bytes = std::mem::take(&mut self.pending_bytes);
            self.push(Key::Loose, p, end, bytes, 0, 0);
        }
        self.pending_stmts = false;
    }

    fn stmt(&mut self, first: usize, last: usize, bytes: u64, class: Class, inserts: u64, tuples: u64) {
        self.next = last + 1;
        let key = match class {
            Class::Glue | Class::Close if self.open && !self.sections.is_empty() => {
                self.pending = None;
                let extra = std::mem::take(&mut self.pending_bytes);
                let (_, s) = self.sections.last_mut().expect("a section");
                s.end = last + 1;
                s.bytes += bytes + extra;
                if class == Class::Close { self.open = false; }
                return;
            }
            Class::Glue | Class::Close | Class::Loose => {
                self.open = false;
                self.pending.get_or_insert(first);
                self.pending_bytes += bytes;
                self.pending_stmts = true;
                return;
            }
            Class::Table { db, name, part, view } => {
                let mut names = Names { tables: &mut self.tables, index: &mut self.index };
                Key::Table(names.of(db, name, view), part)
            }
            Class::Database(d) => Key::Database(d),
            Class::Routines => Key::Routines,
        };
        let start = self.pending.take().unwrap_or(first);
        let extra = std::mem::take(&mut self.pending_bytes);
        self.pending_stmts = false;
        self.push(key, start, last + 1, bytes + extra, inserts, tuples);
        self.open = true;
    }

    /// A new section, or the last one grown when it is of the same key: a table's data cut by
    /// blank lines, a header in two blocks.
    fn push(&mut self, key: Key, first: usize, end: usize, bytes: u64, inserts: u64, tuples: u64) {
        if let Some((k, s)) = self.sections.last_mut() {
            if *k == key && s.end == first {
                s.end = end;
                s.bytes += bytes;
                s.inserts += inserts;
                s.tuples += tuples;
                return;
            }
        }
        self.sections.push((key, Section { what: What::Other, first, end, bytes, inserts, tuples }));
    }

    fn finish(mut self, lines: usize) -> Map {
        if self.pending.is_some() { self.flush(lines); }
        let first_table = self.sections.iter().position(|(k, _)| matches!(k, Key::Table(..)));
        let last_table = self.sections.iter().rposition(|(k, _)| matches!(k, Key::Table(..)));
        let sections = self.sections.into_iter().enumerate().map(|(i, (k, mut s))| {
            s.what = match k {
                Key::Table(t, p) => What::Table(t, p),
                Key::Database(d) => What::Database(d),
                Key::Routines => What::Routines,
                Key::Loose if first_table.is_none_or(|f| i < f) => What::Header,
                Key::Loose if last_table.is_some_and(|l| i > l) => What::Footer,
                Key::Loose => What::Other,
            };
            s
        });
        // Loose sections side by side once named (a header in two blocks): one.
        let mut out: Vec<Section> = Vec::new();
        for s in sections {
            match out.last_mut() {
                Some(l) if l.what == s.what && l.end == s.first && matches!(s.what, What::Header | What::Footer | What::Other) => {
                    l.end = s.end;
                    l.bytes += s.bytes;
                }
                _ => out.push(s),
            }
        }
        Map { sections: out, tables: self.tables, lines, tool: None }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(text: &str) -> Map {
        let lines: Vec<&str> = text.strip_suffix('\n').unwrap_or(text).split('\n').collect();
        let m = map_lines(lines.iter().copied());
        // Every line in exactly one section, in order.
        let mut at = 0;
        for s in &m.sections {
            assert_eq!(s.first, at, "{:?}", m.sections);
            assert!(s.end > s.first);
            at = s.end;
        }
        assert_eq!(at, lines.len());
        assert_eq!(m.sections.iter().map(|s| s.bytes).sum::<u64>(), lines.iter().map(|l| l.len() as u64 + 1).sum::<u64>());
        m
    }

    /// The text of each section, as "what: lines".
    fn shape(text: &str) -> Vec<(String, String)> {
        let m = map(text);
        let lines: Vec<&str> = text.strip_suffix('\n').unwrap_or(text).split('\n').collect();
        m.sections.iter().map(|s| {
            let w = match &s.what {
                What::Table(t, p) => format!("{} {}", m.tables[*t].name, p.label()),
                w => format!("{w:?}"),
            };
            (w, lines[s.first..s.end].join("\n"))
        }).collect()
    }

    const MYSQLDUMP: &str = "-- MySQL dump 10.13  Distrib 8.0.36, for Linux (x86_64)
--
-- Host: localhost    Database: shop
-- ------------------------------------------------------
-- Server version\t8.0.36

/*!40101 SET @OLD_CHARACTER_SET_CLIENT=@@CHARACTER_SET_CLIENT */;
/*!50503 SET NAMES utf8mb4 */;
/*!40103 SET TIME_ZONE='+00:00' */;

--
-- Table structure for table `customers`
--

DROP TABLE IF EXISTS `customers`;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `customers` (
  `id` int NOT NULL AUTO_INCREMENT,
  `name` varchar(100) DEFAULT NULL,
  PRIMARY KEY (`id`)
) ENGINE=InnoDB AUTO_INCREMENT=4 DEFAULT CHARSET=utf8mb4;
/*!40101 SET character_set_client = @saved_cs_client */;

--
-- Dumping data for table `customers`
--

LOCK TABLES `customers` WRITE;
/*!40000 ALTER TABLE `customers` DISABLE KEYS */;
INSERT INTO `customers` VALUES (1,'Zoé; \\'la\\' (1)'),(2,'a\\\\'),(3,'it''s -- not a comment');
INSERT INTO `customers` VALUES (4,'x');
/*!40000 ALTER TABLE `customers` ENABLE KEYS */;
UNLOCK TABLES;
/*!50003 SET @saved_cs_client      = @@character_set_client */ ;
/*!50003 SET sql_mode              = 'NO_ENGINE_SUBSTITUTION' */ ;
DELIMITER ;;
/*!50003 CREATE*/ /*!50017 DEFINER=`root`@`localhost`*/ /*!50003 TRIGGER `trg_c` BEFORE INSERT ON `customers` FOR EACH ROW BEGIN
  SET NEW.name = TRIM(NEW.name);
END */;;
DELIMITER ;
/*!50003 SET sql_mode              = @saved_sql_mode */ ;

--
-- Table structure for table `orders`
--

DROP TABLE IF EXISTS `orders`;
CREATE TABLE `orders` (
  `id` int NOT NULL
) ENGINE=InnoDB;

--
-- Dumping data for table `orders`
--

LOCK TABLES `orders` WRITE;
/*!40000 ALTER TABLE `orders` DISABLE KEYS */;
/*!40000 ALTER TABLE `orders` ENABLE KEYS */;
UNLOCK TABLES;

--
-- Temporary view structure for view `v_names`
--

DROP TABLE IF EXISTS `v_names`;
/*!50001 DROP VIEW IF EXISTS `v_names`*/;
/*!50001 CREATE VIEW `v_names` AS SELECT
 1 AS `name`*/;

--
-- Final view structure for view `v_names`
--

/*!50001 DROP VIEW IF EXISTS `v_names`*/;
/*!50001 CREATE ALGORITHM=UNDEFINED */
/*!50013 DEFINER=`root`@`localhost` SQL SECURITY DEFINER */
/*!50001 VIEW `v_names` AS select `customers`.`name` AS `name` from `customers` */;
/*!40103 SET TIME_ZONE=@OLD_TIME_ZONE */;

/*!40101 SET CHARACTER_SET_CLIENT=@OLD_CHARACTER_SET_CLIENT */;

-- Dump completed on 2026-11-10 10:00:00
";

    #[test]
    fn a_mysqldump() {
        let m = map(MYSQLDUMP);
        assert_eq!(m.tool, Some("MySQL"));
        let names: Vec<_> = m.tables.iter().map(|t| (t.name.as_str(), t.view)).collect();
        assert_eq!(names, [("customers", false), ("orders", false), ("v_names", true)]);
        let s = shape(MYSQLDUMP);
        let kinds: Vec<&str> = s.iter().map(|(w, _)| w.as_str()).collect();
        assert_eq!(kinds, ["Header", "customers Structure", "customers Data", "customers Triggers", "orders Structure", "orders Data", "v_names Structure", "Footer"]);
        assert!(s[0].1.starts_with("-- MySQL dump") && s[0].1.ends_with("SET TIME_ZONE='+00:00' */;"));
        assert!(s[1].1.starts_with("\n--\n-- Table structure for table `customers`"));
        assert!(s[1].1.ends_with("/*!40101 SET character_set_client = @saved_cs_client */;"));
        assert!(s[2].1.starts_with("\n--\n-- Dumping data for table `customers`"));
        assert!(s[2].1.ends_with("UNLOCK TABLES;"));
        assert!(s[3].1.starts_with("/*!50003 SET @saved_cs_client") && s[3].1.ends_with("@saved_sql_mode */ ;"));
        assert!(s[6].1.contains("Temporary view") && s[6].1.contains("Final view") && s[6].1.ends_with("from `customers` */;"));
        assert!(s[7].1.starts_with("/*!40103 SET TIME_ZONE=@OLD_TIME_ZONE */;") && s[7].1.ends_with("-- Dump completed on 2026-11-10 10:00:00"));
        let c = m.totals(0);
        assert_eq!((c.inserts, c.tuples), (2, 4));
        assert!(c.structure && c.data && c.triggers);
        let o = m.totals(1);
        assert_eq!((o.inserts, o.tuples, o.data), (0, 0, true));
    }

    /// Emptying a table's data: what is left still creates it, and loads.
    #[test]
    fn emptying_data_keeps_the_frame_out_and_the_structure_in() {
        let m = map(MYSQLDUMP);
        let lines: Vec<&str> = MYSQLDUMP.strip_suffix('\n').unwrap().split('\n').collect();
        let data: Vec<usize> = m.sections.iter().enumerate().filter(|(_, s)| s.what == What::Table(0, Part::Data)).map(|(i, _)| i).collect();
        let r = m.ranges(data);
        let left: Vec<&str> = lines.iter().enumerate().filter(|(i, _)| !r.iter().any(|r| r.contains(i))).map(|(_, l)| *l).collect();
        let left = left.join("\n");
        assert!(!left.contains("INSERT INTO `customers`") && !left.contains("LOCK TABLES `customers`") && !left.contains("UNLOCK TABLES;\n/*!50003"));
        assert!(left.contains("CREATE TABLE `customers`") && left.contains("TRIGGER `trg_c`"));
        let after = map(&left);
        assert!(!after.totals(0).data);
        let shifted = m.without(&r);
        assert_eq!(shifted.sections, after.sections);
    }

    #[test]
    fn phpmyadmin_multi_line_inserts_and_indexes_at_the_end() {
        let t = "-- phpMyAdmin SQL Dump
-- version 5.2.1

SET SQL_MODE = \"NO_AUTO_VALUE_ON_ZERO\";
START TRANSACTION;

--
-- Base de données : `shop`
--

-- --------------------------------------------------------

--
-- Structure de la table `t`
--

CREATE TABLE `t` (
  `id` int(11) NOT NULL,
  `v` text
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4;

--
-- Déchargement des données de la table `t`
--

INSERT INTO `t` (`id`, `v`) VALUES
(1, 'a;b'),
(2, 'multi
line');

INSERT INTO `t` (`id`, `v`) VALUES
(3, 'c');

--
-- Index pour la table `t`
--
ALTER TABLE `t`
  ADD PRIMARY KEY (`id`);
COMMIT;
";
        let m = map(t);
        assert_eq!(m.tool, Some("phpMyAdmin"));
        let s = shape(t);
        let kinds: Vec<&str> = s.iter().map(|(w, _)| w.as_str()).collect();
        assert_eq!(kinds, ["Header", "t Structure", "t Data", "t Structure"]);
        assert!(s[2].1.contains("(2, 'multi\nline');") && s[2].1.ends_with("(3, 'c');"));
        assert_eq!(m.totals(0).tuples, 3);
        assert!(s[3].1.ends_with("COMMIT;"), "COMMIT goes with what it closes");
    }

    /// `--databases`: each database's tables are its own, and say so.
    #[test]
    fn several_databases() {
        let t = "--
-- Current Database: `a`
--

CREATE DATABASE /*!32312 IF NOT EXISTS*/ `a` /*!40100 DEFAULT CHARACTER SET utf8mb4 */;

USE `a`;

DROP TABLE IF EXISTS `t`;
CREATE TABLE `t` (`id` int);

--
-- Current Database: `b`
--

CREATE DATABASE /*!32312 IF NOT EXISTS*/ `b`;

USE `b`;

DROP TABLE IF EXISTS `t`;
CREATE TABLE `t` (`id` int);
INSERT INTO `t` VALUES (1);
";
        let m = map(t);
        assert_eq!(m.tables, [TableInfo { db: Some("a".into()), name: "t".into(), view: false }, TableInfo { db: Some("b".into()), name: "t".into(), view: false }]);
        assert!(m.several_databases());
        assert_eq!(m.totals(1).tuples, 1);
        assert_eq!(m.totals(0).tuples, 0);
        assert!(matches!(&m.sections[0].what, What::Database(d) if d == "a"));
    }

    /// Statements on one line, comments in odd places, quoted names with odd characters.
    #[test]
    fn odd_corners() {
        let t = "SET NAMES utf8; SET FOREIGN_KEY_CHECKS=0;
/* a comment
   on two lines */
CREATE TABLE IF NOT EXISTS `we``ird; name` (a int); -- trailing
# hash comment
INSERT IGNORE INTO shop.`we``ird; name` VALUES (1),(2) ; INSERT INTO `we``ird; name` VALUES (3);
REPLACE INTO `other` (`a`) VALUES ('x\\\\'),('y\"');
CREATE INDEX ix ON `other` (a);
";
        let m = map(t);
        let names: Vec<_> = m.tables.iter().map(|t| (t.db.clone(), t.name.clone())).collect();
        assert_eq!(names, [(None, "we`ird; name".into()), (Some("shop".into()), "we`ird; name".into()), (None, "other".into())]);
        // The second INSERT on the line goes with the first: lines are what sections hold.
        assert_eq!(m.totals(1).tuples, 2);
        assert_eq!(m.totals(2).tuples, 2);
        assert!(m.totals(2).structure);
    }

    /// A string left open (a damaged file) still maps every line.
    #[test]
    fn an_open_string_to_the_end() {
        let m = map("CREATE TABLE `t` (a int);\nINSERT INTO `t` VALUES ('oops);\nINSERT INTO `t` VALUES (2);\n");
        assert_eq!(m.sections.len(), 2);
    }

    #[test]
    fn auto_increment_values_go_the_attribute_stays() {
        let w = |s: &str| without_auto_increment(s);
        assert_eq!(w(") ENGINE=InnoDB AUTO_INCREMENT=4 DEFAULT CHARSET=utf8mb4;").as_deref(), Some(") ENGINE=InnoDB DEFAULT CHARSET=utf8mb4;"));
        assert_eq!(w(") ENGINE=InnoDB auto_increment = 12;").as_deref(), Some(") ENGINE=InnoDB;"));
        assert_eq!(w("  MODIFY `id` int(11) NOT NULL AUTO_INCREMENT, AUTO_INCREMENT=5;").as_deref(), Some("  MODIFY `id` int(11) NOT NULL AUTO_INCREMENT;"));
        assert_eq!(w("  `id` int NOT NULL AUTO_INCREMENT,"), None);
        assert_eq!(w(") ENGINE=InnoDB COMMENT='AUTO_INCREMENT=3';"), None);
        assert_eq!(w(") ENGINE=InnoDB; -- AUTO_INCREMENT=3"), None);
        assert_eq!(w("  `MY_AUTO_INCREMENT=3` int,"), None);
        assert_eq!(w(") AUTO_INCREMENT=7 ENGINE=MyISAM AUTO_INCREMENT=7;").as_deref(), Some(") ENGINE=MyISAM;"));
        let m = map(MYSQLDUMP);
        let lines: Vec<&str> = MYSQLDUMP.lines().collect();
        let v = auto_increments(&m, |pos| lines[pos].to_string());
        assert_eq!(v.len(), 1);
        assert_eq!((v[0].0, v[0].2.as_str()), (0, ") ENGINE=InnoDB DEFAULT CHARSET=utf8mb4;"));
    }

    #[test]
    fn section_at_and_ranges() {
        let m = map(MYSQLDUMP);
        let k = m.section_at(m.sections[3].first + 1).unwrap();
        assert_eq!(k, 3);
        assert_eq!(m.ranges([2, 1, 4]), [m.sections[1].first..m.sections[2].end, m.sections[4].first..m.sections[4].end]);
    }
}
