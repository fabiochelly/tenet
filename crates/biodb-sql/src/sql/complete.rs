//! Completion: what fits at the cursor, from the statement around it and the catalog.
//!
//! - after `x.`: the columns of table or alias `x`, or the tables of database `x`;
//! - after FROM, JOIN, UPDATE, INTO, TABLE…: tables (and databases);
//! - after USE: databases;
//! - elsewhere: the columns of the tables the statement names (before or after the cursor),
//!   then functions and keywords.
//!
//! Matching ignores case; a prefix beats a word start (`cli` → `id_client`), which beats any
//! other place, which beats letters in order (`dtc` → `date_creation`).

use std::ops::Range;

use super::lexer::{Kind, Token, significant, unquote};
use super::words;
use crate::catalog::{Catalog, Table};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ItemKind {
    Column,
    Table,
    View,
    Database,
    Function,
    Keyword,
    Type,
    /// Several words at once: every column of an INSERT, a whole record.
    Snippet,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub label: String,
    /// What replaces the typed prefix.
    pub insert: String,
    pub kind: ItemKind,
    /// Column type and table, table row estimate…
    pub detail: String,
    /// Byte positions in `label` that matched, for highlighting.
    pub matched: Vec<usize>,
    score: i32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Completion {
    /// The text the chosen item replaces.
    pub replace: Range<usize>,
    pub prefix: String,
    pub items: Vec<Item>,
}

/// A table the statement names, with its alias if any.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableRef {
    pub db: Option<String>,
    pub table: String,
    pub alias: Option<String>,
}

const TABLE_CONTEXT: &[&str] = &["FROM", "JOIN", "UPDATE", "INTO", "TABLE", "STRAIGHT_JOIN", "DESCRIBE", "DESC", "TRUNCATE", "EXPLAIN"];
const CLAUSES: &[&str] = &[
    "SELECT", "FROM", "JOIN", "WHERE", "ON", "USING", "GROUP", "ORDER", "BY", "HAVING", "LIMIT", "SET", "VALUES", "UPDATE", "INTO", "TABLE", "USE", "AND", "OR", "NOT",
    "WHEN", "THEN", "ELSE", "CASE", "DESCRIBE", "DESC", "TRUNCATE", "STRAIGHT_JOIN", "EXPLAIN", "AS", "IN",
];

/// Keywords offered right after a table name in FROM / JOIN.
const AFTER_TABLE: &[&str] = &["AS", "WHERE", "JOIN", "LEFT JOIN", "INNER JOIN", "RIGHT JOIN", "ON", "USING", "GROUP BY", "ORDER BY", "LIMIT", "SET", "VALUES"];

/// Keywords that start a statement, offered first at its start.
const STARTERS: &[&str] = &["SELECT", "INSERT INTO", "UPDATE", "DELETE FROM", "SHOW", "DESCRIBE", "EXPLAIN", "USE", "CREATE", "ALTER", "DROP", "WITH", "SET", "REPLACE INTO", "TRUNCATE"];

/// The significant tokens of the statement around `cursor`: between the `;` before and after.
fn statement_tokens(tokens: &[Token], text: &str, cursor: usize) -> Range<usize> {
    let mut start = 0;
    let mut end = tokens.len();
    for (i, t) in tokens.iter().enumerate() {
        if t.kind == Kind::Punct && t.text(text) == ";" {
            if t.end <= cursor {
                start = i + 1;
            } else {
                end = i;
                break;
            }
        }
    }
    start..end
}

/// The tables a statement names in FROM, JOIN, UPDATE, INTO and TABLE, with their aliases.
pub fn table_refs(tokens: &[Token], text: &str) -> Vec<TableRef> {
    let mut out = Vec::new();
    let up = |t: &Token| t.text(text).to_ascii_uppercase();
    let name_like = |t: &Token| matches!(t.kind, Kind::Ident | Kind::QuotedIdent);
    let mut i = 0;
    while i < tokens.len() {
        let w = up(&tokens[i]);
        let list = matches!(w.as_str(), "FROM" | "UPDATE");
        if tokens[i].kind == Kind::Keyword && matches!(w.as_str(), "FROM" | "JOIN" | "UPDATE" | "INTO" | "TABLE" | "STRAIGHT_JOIN") {
            i += 1;
            loop {
                let Some(t) = tokens.get(i) else { break };
                if !(matches!(t.kind, Kind::Ident | Kind::QuotedIdent) || (t.kind != Kind::Punct && !words::is_keyword(t.text(text)))) {
                    break;
                }
                let mut db = None;
                let mut table = unquote(t.text(text)).into_owned();
                i += 1;
                if tokens.get(i).is_some_and(|t| t.text(text) == ".") && tokens.get(i + 1).is_some_and(|t| matches!(t.kind, Kind::Ident | Kind::QuotedIdent | Kind::Keyword | Kind::Function | Kind::Type)) {
                    db = Some(table);
                    table = unquote(tokens[i + 1].text(text)).into_owned();
                    i += 2;
                }
                let mut alias = None;
                if tokens.get(i).is_some_and(|t| up(t) == "AS") {
                    i += 1;
                    if let Some(t) = tokens.get(i) {
                        alias = Some(unquote(t.text(text)).into_owned());
                        i += 1;
                    }
                } else if tokens.get(i).is_some_and(name_like) {
                    alias = Some(unquote(tokens[i].text(text)).into_owned());
                    i += 1;
                }
                out.push(TableRef { db, table, alias });
                if list && tokens.get(i).is_some_and(|t| t.text(text) == ",") {
                    i += 1;
                    continue;
                }
                break;
            }
            continue;
        }
        i += 1;
    }
    out
}

/// How well `label` matches `pattern` (lower-case), and where.
fn score(label: &str, pattern: &str) -> Option<(i32, Vec<usize>)> {
    if pattern.is_empty() {
        return Some((0, Vec::new()));
    }
    let lower = label.to_lowercase();
    if lower.len() != label.len() {
        // Non-ASCII case change: positions would not line up; plain checks only.
        return lower.starts_with(pattern).then(|| (1000, Vec::new())).or_else(|| lower.contains(pattern).then(|| (300, Vec::new())));
    }
    let span = |at: usize| (at..at + pattern.len()).collect::<Vec<_>>();
    if lower.starts_with(pattern) {
        let exact = if lower.len() == pattern.len() { 500 } else { 0 };
        return Some((1000 + exact - lower.len() as i32, span(0)));
    }
    // A word start: after `_`, a digit run or a lower→upper change.
    let bytes = label.as_bytes();
    for (at, _) in lower.match_indices(pattern) {
        let word_start = at > 0 && (bytes[at - 1] == b'_' || bytes[at - 1] == b'.' || (bytes[at].is_ascii_uppercase() && bytes[at - 1].is_ascii_lowercase()));
        if word_start {
            return Some((700 - at as i32, span(at)));
        }
    }
    if pattern.len() < 2 {
        return None;
    }
    if let Some(at) = lower.find(pattern) {
        return Some((400 - at as i32, span(at)));
    }
    // Letters in order, from a word start, each word start worth more.
    let first = pattern.as_bytes()[0];
    if !(lower.as_bytes()[0] == first || lower.as_bytes().windows(2).any(|w| w[0] == b'_' && w[1] == first)) {
        return None;
    }
    let mut positions = Vec::with_capacity(pattern.len());
    let mut from = 0;
    let lb = lower.as_bytes();
    let mut s = 100;
    for p in pattern.bytes() {
        let k = lb[from..].iter().position(|&c| c == p)?;
        let at = from + k;
        if at == 0 || bytes[at - 1] == b'_' {
            s += 10;
        }
        s -= k as i32;
        positions.push(at);
        from = at + 1;
    }
    Some((s, positions))
}

fn needs_quotes(name: &str) -> bool {
    let first = name.bytes().next();
    !(first.is_some_and(|b| b.is_ascii_alphabetic() || b == b'_') && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'$')) || words::is_keyword(name) || words::is_type(name)
}

pub fn quote_ident(name: &str) -> String {
    if needs_quotes(name) { format!("`{}`", name.replace('`', "``")) } else { name.to_string() }
}

struct Builder<'a> {
    pattern: String,
    items: Vec<Item>,
    seen: std::collections::HashSet<(ItemKind, String)>,
    _p: std::marker::PhantomData<&'a ()>,
}

impl Builder<'_> {
    fn push(&mut self, label: &str, insert: String, kind: ItemKind, detail: String, bonus: i32) {
        if !self.seen.insert((kind, label.to_string())) {
            return;
        }
        if let Some((s, matched)) = score(label, &self.pattern) {
            self.items.push(Item { label: label.to_string(), insert, kind, detail, matched, score: s + bonus });
        }
    }

    fn columns(&mut self, table: &Table, qualifier: Option<&str>, bonus: i32) {
        for (i, c) in table.columns.iter().enumerate() {
            let detail = match qualifier {
                Some(q) => format!("{}  {}", c.column_type, q),
                None => format!("{}  {}", c.column_type, table.name),
            };
            // Earlier columns first when nothing is typed: the table's own order.
            let order = if self.pattern.is_empty() { -(i as i32) } else { 0 };
            let key = if c.key == "PRI" { 5 } else { 0 };
            self.push(&c.name, quote_ident(&c.name), ItemKind::Column, detail, bonus + order + key);
        }
    }

    fn tables(&mut self, tables: &[Table], bonus: i32) {
        for t in tables {
            let detail = match t.rows_estimate {
                Some(n) if !t.is_view => format!("~{} lignes", group_digits(n)),
                _ if t.is_view => "vue".to_string(),
                _ => String::new(),
            };
            self.push(&t.name, quote_ident(&t.name), if t.is_view { ItemKind::View } else { ItemKind::Table }, detail, bonus);
        }
    }

    fn databases(&mut self, catalog: &Catalog, bonus: i32) {
        for d in &catalog.databases {
            self.push(&d.name, quote_ident(&d.name), ItemKind::Database, "base".into(), bonus);
        }
    }

    fn keywords(&mut self, list: &[&str], bonus: i32) {
        for k in list {
            self.push(k, k.to_string(), ItemKind::Keyword, String::new(), bonus);
        }
    }

    fn functions(&mut self, bonus: i32) {
        for f in words::FUNCTIONS {
            self.push(f, format!("{f}("), ItemKind::Function, "fonction".into(), bonus);
        }
    }
}

pub fn group_digits(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push('\u{202f}');
        }
        out.push(c);
    }
    out
}

/// What to offer at `cursor` (a byte offset on a char boundary) in `text`.
/// The databases the statement under the cursor names (`db.table`, `db.`) whose tables are not
/// loaded yet: the caller loads them, and completion knows their tables and columns.
pub fn wanted_databases(text: &str, cursor: usize, catalog: &Catalog) -> Vec<String> {
    let all = significant(text);
    let range = statement_tokens(&all, text, cursor);
    let stmt = &all[range];
    let mut out: Vec<String> = Vec::new();
    for w in stmt.windows(2) {
        if (w[0].is_word() || w[0].kind == Kind::QuotedIdent) && w[1].kind == Kind::Punct && w[1].text(text) == "." {
            let name = unquote(w[0].text(text)).into_owned();
            if let Some(db) = catalog.databases.iter().find(|d| d.name.eq_ignore_ascii_case(&name))
                && db.tables.is_none()
                && !out.contains(&db.name)
            {
                out.push(db.name.clone());
            }
        }
    }
    out
}

/// A placeholder value for a column, by its type: what a full-record INSERT starts from.
pub fn placeholder(c: &crate::catalog::Column) -> String {
    let ty = c.column_type.to_ascii_lowercase();
    let base = ty.split(['(', ' ']).next().unwrap_or("");
    if c.auto_increment() {
        return "NULL".into();
    }
    match base {
        "tinyint" | "smallint" | "mediumint" | "int" | "integer" | "bigint" | "decimal" | "dec" | "numeric" | "float" | "double" | "real" | "bit" | "bool" | "boolean" => "0".into(),
        "year" => "YEAR(CURDATE())".into(),
        "date" => "CURDATE()".into(),
        "datetime" | "timestamp" => "NOW()".into(),
        "time" => "CURTIME()".into(),
        "json" => "'{}'".into(),
        "enum" => ty.find('(').and_then(|a| c.column_type[a + 1..].split(',').next()).map_or("''".into(), |v| v.trim().trim_end_matches(')').to_string()),
        _ => "''".into(),
    }
}

/// In `INSERT INTO t (a, b, |`: the table, the columns already listed, and whether the
/// parenthesis is open (else the cursor is right after the table name).
struct InsertColumns {
    db: Option<String>,
    table: String,
    listed: Vec<String>,
    open: bool,
}

fn insert_columns(stmt: &[Token], text: &str, at: usize) -> Option<InsertColumns> {
    let up = |t: &Token| t.text(text).to_ascii_uppercase();
    let first = stmt.first()?;
    if !matches!(up(first).as_str(), "INSERT" | "REPLACE") {
        return None;
    }
    let into = stmt.iter().position(|t| up(t) == "INTO")?;
    let mut i = into + 1;
    let name = stmt.get(i).filter(|t| t.end <= at && !t.text(text).starts_with('('))?;
    let mut db = None;
    let mut table = unquote(name.text(text)).into_owned();
    i += 1;
    if stmt.get(i).is_some_and(|t| t.text(text) == ".")
        && let Some(t) = stmt.get(i + 1)
        && t.end <= at
    {
        db = Some(table);
        table = unquote(t.text(text)).into_owned();
        i += 2;
    }
    match stmt.get(i) {
        // Right after the name, nothing typed: the whole `(…) VALUES (…)`.
        None => Some(InsertColumns { db, table, listed: Vec::new(), open: false }),
        Some(t) if t.start >= at => Some(InsertColumns { db, table, listed: Vec::new(), open: false }),
        Some(t) if t.text(text) == "(" => {
            let mut listed = Vec::new();
            for t in &stmt[i + 1..] {
                if t.start >= at {
                    break;
                }
                if t.text(text) == ")" {
                    return None; // The list is closed before the cursor.
                }
                if matches!(t.kind, Kind::Ident | Kind::QuotedIdent | Kind::Keyword | Kind::Type | Kind::Function) && t.end < at {
                    listed.push(unquote(t.text(text)).to_lowercase());
                }
            }
            Some(InsertColumns { db, table, listed, open: true })
        }
        _ => None,
    }
}

/// `varchar(60) NOT NULL DEFAULT 'x'`: what a column needs, in one line.
fn column_note(c: &crate::catalog::Column) -> String {
    let mut s = c.column_type.clone();
    if !c.nullable {
        s.push_str(" NOT NULL");
    }
    if let Some(d) = &c.default {
        s.push_str(&format!(" DEFAULT {d}"));
    }
    if c.auto_increment() {
        s.push_str(" auto_increment");
    }
    s
}

/// Values and their comments, aligned: `  '',        -- nom varchar(60) NOT NULL`.
fn commented(lines: &[(String, &crate::catalog::Column)], indent: &str) -> String {
    let width = lines.iter().map(|(v, _)| v.chars().count()).max().unwrap_or(0) + 1;
    let mut out = String::new();
    for (k, (v, c)) in lines.iter().enumerate() {
        let sep = if k + 1 < lines.len() { "," } else { "" };
        let cell = format!("{v}{sep}");
        out.push_str(&format!("\n{indent}{cell:<width$} -- {} {}", c.name, column_note(c), width = width));
    }
    out
}

/// `(a, b)\nVALUES (\n  '',  -- a …\n  0   -- b …\n)`, from the parenthesis on or after it.
fn insert_record(cols: &[&crate::catalog::Column], open: bool) -> String {
    let names: Vec<String> = cols.iter().map(|c| quote_ident(&c.name)).collect();
    let values: Vec<(String, &crate::catalog::Column)> = cols.iter().map(|c| (placeholder(c), *c)).collect();
    format!("{}{})\nVALUES ({}\n)", if open { "" } else { "(" }, names.join(", "), commented(&values, "  "))
}

/// `\n  a = '',  -- a …\nWHERE id = ` for an UPDATE … SET.
fn update_set(cols: &[&crate::catalog::Column], keys: &[&crate::catalog::Column]) -> String {
    let sets: Vec<(String, &crate::catalog::Column)> = cols.iter().map(|c| (format!("{} = {}", quote_ident(&c.name), placeholder(c)), *c)).collect();
    let mut out = commented(&sets, "  ");
    let cond: Vec<String> = keys.iter().map(|k| format!("{} = ", quote_ident(&k.name))).collect();
    out.push_str(&format!("\nWHERE {}", if cond.is_empty() { String::new() } else { cond.join(" AND ") }));
    out
}

pub fn complete(text: &str, cursor: usize, catalog: &Catalog) -> Completion {
    let all = significant(text);
    // No completion inside a string or a comment.
    let mut inside = false;
    super::lexer::scan(text, |t| {
        if matches!(t.kind, Kind::String | Kind::Comment) && t.start < cursor && cursor <= t.end {
            let body = &text[t.start..t.end];
            // At the very end, only an open string or a line comment still holds the cursor.
            let closed = match t.kind {
                Kind::Comment => body.ends_with('\n') || body.starts_with("/*") && body.ends_with("*/") && body.len() >= 4,
                _ => body.len() >= 2 && body.ends_with(&body[body.len() - 1..]) && body.as_bytes()[body.len() - 1] == body.as_bytes()[0],
            };
            if cursor < t.end || !closed {
                inside = true;
            }
        }
    });
    if inside {
        return Completion { replace: cursor..cursor, ..Default::default() };
    }
    let range = statement_tokens(&all, text, cursor);
    let stmt = &all[range];
    // The word being typed: a name token that ends at the cursor.
    let typed = stmt.iter().position(|t| t.start < cursor && cursor <= t.end && (t.is_word() || t.kind == Kind::QuotedIdent || t.kind == Kind::Variable));
    let (replace, prefix) = match typed {
        Some(i) => {
            let t = stmt[i];
            (t.start..cursor, text[t.start..cursor].trim_start_matches('`').to_string())
        }
        None => (cursor..cursor, String::new()),
    };
    let before: Vec<&Token> = stmt.iter().filter(|t| t.end <= replace.start).collect();
    let mut b = Builder { pattern: prefix.to_lowercase(), items: Vec::new(), seen: Default::default(), _p: Default::default() };
    let refs = table_refs(stmt, text);
    let prev = before.last().copied();
    let prev2 = before.len().checked_sub(2).map(|i| before[i]);
    let up = |t: &Token| t.text(text).to_ascii_uppercase();

    let insert = insert_columns(stmt, text, replace.start);
    if let Some(ins) = &insert
        && let Some(table) = catalog.table(ins.db.as_deref(), &ins.table)
        && (ins.open || prefix.is_empty())
    {
        let rest: Vec<&crate::catalog::Column> = table.columns.iter().filter(|c| !c.generated() && !ins.listed.contains(&c.name.to_lowercase())).collect();
        if ins.open {
            for (k, c) in rest.iter().enumerate() {
                let order = if b.pattern.is_empty() { -(k as i32) } else { 0 };
                b.push(&c.name, quote_ident(&c.name), ItemKind::Column, format!("{}  {}", column_note(c), table.name), 100 + order);
            }
        }
        let score = if prefix.is_empty() { 1000 } else { 0 };
        if ins.listed.is_empty() {
            // The two ways to fill a record: every column, or only those the server needs.
            let all: Vec<&crate::catalog::Column> = rest.iter().copied().filter(|c| !c.auto_increment()).collect();
            let needed: Vec<&crate::catalog::Column> = rest.iter().copied().filter(|c| c.required()).collect();
            b.items.push(Item {
                label: format!("Toutes les colonnes ({}) avec valeurs vides", all.len()),
                insert: insert_record(&all, ins.open),
                kind: ItemKind::Snippet,
                detail: format!("{} : valeur vide selon le type, auto-incrément omis", table.name),
                matched: Vec::new(),
                score: score + 2,
            });
            if !needed.is_empty() && needed.len() < all.len() {
                b.items.push(Item {
                    label: format!("Colonnes obligatoires ({}) : NOT NULL sans défaut", needed.len()),
                    insert: insert_record(&needed, ins.open),
                    kind: ItemKind::Snippet,
                    detail: format!("{} : les autres prennent leur défaut", table.name),
                    matched: Vec::new(),
                    score: score + 1,
                });
            }
        } else if !rest.is_empty() {
            let names: Vec<String> = rest.iter().map(|c| quote_ident(&c.name)).collect();
            b.items.push(Item { label: format!("Colonnes restantes ({})", rest.len()), insert: names.join(", "), kind: ItemKind::Snippet, detail: table.name.clone(), matched: Vec::new(), score });
        }
        if ins.open {
            let mut items = b.items;
            items.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.label.len().cmp(&b.label.len())));
            return Completion { replace, prefix, items };
        }
    }
    // `UPDATE t SET |`: every column, or the NOT NULL ones without default, then the WHERE.
    if prefix.is_empty()
        && prev.is_some_and(|t| up(t) == "SET")
        && stmt.first().is_some_and(|t| up(t) == "UPDATE")
        && let Some(r) = refs.first()
        && let Some(table) = catalog.table(r.db.as_deref(), &r.table)
    {
        let mut keys: Vec<&crate::catalog::Column> = table.columns.iter().filter(|c| c.key == "PRI").collect();
        if keys.is_empty() {
            keys = table.columns.iter().filter(|c| c.auto_increment()).collect();
        }
        let settable: Vec<&crate::catalog::Column> = table.columns.iter().filter(|c| !keys.iter().any(|k| k.name == c.name) && !c.auto_increment() && !c.generated()).collect();
        let needed: Vec<&crate::catalog::Column> = settable.iter().copied().filter(|c| c.required()).collect();
        b.items.push(Item {
            label: format!("Toutes les colonnes ({}) avec valeurs vides", settable.len()),
            insert: update_set(&settable, &keys),
            kind: ItemKind::Snippet,
            detail: format!("{} : SET … WHERE sur la clé", table.name),
            matched: Vec::new(),
            score: 1002,
        });
        if !needed.is_empty() && needed.len() < settable.len() {
            b.items.push(Item {
                label: format!("Colonnes obligatoires ({}) : NOT NULL sans défaut", needed.len()),
                insert: update_set(&needed, &keys),
                kind: ItemKind::Snippet,
                detail: format!("{} : SET … WHERE sur la clé", table.name),
                matched: Vec::new(),
                score: 1001,
            });
        }
    }
    if let (Some(dot), Some(q)) = (prev, prev2)
        && dot.kind == Kind::Punct
        && dot.text(text) == "."
    {
        // `x.`: a table or alias, else a database.
        let q = unquote(q.text(text)).into_owned();
        let by_alias = refs.iter().find(|r| r.alias.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(&q)));
        let by_name = refs.iter().find(|r| r.table.eq_ignore_ascii_case(&q));
        let target = by_alias.or(by_name).map(|r| (r.db.clone(), r.table.clone())).or_else(|| catalog.table(None, &q).map(|t| (None, t.name.clone())));
        if let Some((db, name)) = target
            && let Some(table) = catalog.table(db.as_deref(), &name)
        {
            b.columns(table, None, 100);
        }
        if catalog.database(&q).is_some() {
            b.tables(catalog.tables_of(Some(&q)), 50);
        }
    } else {
        // The nearest clause keyword before the word.
        let clause = before.iter().rev().find(|t| t.kind == Kind::Keyword && CLAUSES.contains(&up(t).as_str())).map(|t| up(t));
        let at_start = before.is_empty();
        match clause.as_deref() {
            _ if at_start => {
                b.keywords(STARTERS, 200);
            }
            Some(c) if TABLE_CONTEXT.contains(&c) => {
                // Right after a table name: an alias or the next keyword, not another table.
                let after_name = prev.is_some_and(|t| matches!(t.kind, Kind::Ident | Kind::QuotedIdent)) && prev.is_some_and(|t| !TABLE_CONTEXT.contains(&up(t).as_str()));
                if after_name {
                    b.keywords(AFTER_TABLE, 100);
                } else {
                    b.tables(catalog.tables_of(None), 100);
                    b.databases(catalog, 20);
                }
            }
            Some("USE") => b.databases(catalog, 100),
            _ => {
                let mut any = false;
                for r in &refs {
                    if let Some(t) = catalog.table(r.db.as_deref(), &r.table) {
                        b.columns(t, r.alias.as_deref(), 100);
                        any = true;
                    }
                }
                // Aliases themselves, to type `c.` quickly.
                for r in &refs {
                    if let Some(a) = &r.alias {
                        b.push(a, quote_ident(a), ItemKind::Table, format!("alias de {}", r.table), 60);
                    }
                }
                if !any && !prefix.is_empty() {
                    // No table named yet: every column of the current database.
                    for t in catalog.tables_of(None) {
                        b.columns(t, None, 40);
                    }
                    b.tables(catalog.tables_of(None), 30);
                }
                b.functions(0);
                b.keywords(words::KEYWORDS, -10);
                if !prefix.is_empty() {
                    for t in words::TYPES {
                        b.push(t, t.to_string(), ItemKind::Type, "type".into(), -30);
                    }
                }
            }
        }
    }
    let mut items = b.items;
    // A word typed in full and alone is not worth a list.
    items.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.label.len().cmp(&b.label.len())).then_with(|| a.label.cmp(&b.label)));
    items.truncate(200);
    Completion { replace, prefix, items }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::Column;

    fn col(name: &str, ty: &str) -> Column {
        Column { name: name.into(), column_type: ty.into(), nullable: true, ..Default::default() }
    }

    fn catalog() -> Catalog {
        let mut c = Catalog::default();
        c.set_databases(vec!["crm".into(), "other".into()]);
        c.set_tables(
            "crm",
            vec![
                Table { name: "clients".into(), is_view: false, rows_estimate: Some(1200), columns: vec![col("id", "int"), col("nom", "varchar(80)"), col("date_creation", "datetime")] },
                Table { name: "factures".into(), is_view: false, rows_estimate: None, columns: vec![col("id", "int"), col("id_client", "int"), col("montant", "decimal(10,2)")] },
            ],
        );
        c.set_tables("other", vec![Table { name: "logs".into(), is_view: false, rows_estimate: None, columns: vec![col("msg", "text")] }]);
        c.current = Some("crm".into());
        c
    }

    fn labels(text: &str) -> Vec<String> {
        let cursor = text.find('|').unwrap();
        let t = text.replace('|', "");
        complete(&t, cursor, &catalog()).items.into_iter().map(|i| i.label).collect()
    }

    #[test]
    fn insert_columns_and_full_record() {
        let mut cat = catalog();
        let t = cat.table(None, "clients").unwrap().clone();
        let mut t = t;
        t.columns[0].extra = "auto_increment".into();
        t.columns[0].nullable = false;
        t.columns[1].nullable = false; // nom: required
        t.columns[2].nullable = false;
        t.columns[2].default = Some("CURRENT_TIMESTAMP".into());
        cat.set_tables("crm", vec![t]);
        let text = "insert into clients (";
        let c = complete(text, text.len(), &cat);
        assert!(c.items[0].label.starts_with("Toutes les colonnes (2)"), "{:?}", c.items[0]);
        assert!(c.items[0].insert.contains("nom") && c.items[0].insert.contains("NOW()") && !c.items[0].insert.contains("`id`, "), "{}", c.items[0].insert);
        assert!(c.items[1].label.starts_with("Colonnes obligatoires (1)"), "{:?}", c.items[1]);
        assert!(c.items[1].insert.starts_with("nom)\nVALUES (\n  '' "), "{}", c.items[1].insert);
        let text = "insert into crm.clients (";
        let c = complete(text, text.len(), &cat);
        assert!(c.items[0].label.starts_with("Toutes les colonnes"), "qualifié : {:?}", c.items.iter().map(|i| &i.label).collect::<Vec<_>>());
        let text = "update crm.clients set ";
        let c = complete(text, text.len(), &cat);
        assert!(c.items[0].label.starts_with("Toutes les colonnes"), "update qualifié : {:?}", c.items.iter().map(|i| &i.label).collect::<Vec<_>>());
        let text = "insert into clients (id, no";
        let c = complete(text, text.len(), &cat);
        assert_eq!(c.items[0].label, "nom");
        let text = "insert into clients ";
        let c = complete(text, text.len(), &cat);
        assert!(c.items[0].insert.starts_with("(nom"), "{:?}", c.items[0]);
        let text = "update clients set ";
        let c = complete(text, text.len(), &cat);
        assert!(c.items[0].insert.contains("nom = ''") && c.items[0].insert.contains("WHERE id = "), "{}", c.items[0].insert);
    }

    #[test]
    fn databases_to_load() {
        let mut c = catalog();
        c.set_databases(vec!["crm".into(), "other".into(), "cc_chelly".into()]);
        let t = "SELECT * FROM cc_chelly.";
        assert_eq!(wanted_databases(t, t.len(), &c), vec!["cc_chelly".to_string()]);
        let t = "SELECT * FROM crm.";
        assert!(wanted_databases(t, t.len(), &c).is_empty());
    }

    #[test]
    fn tables_of_a_named_database() {
        let l = labels("SELECT * FROM other.|");
        assert_eq!(l, vec!["logs".to_string()]);
        let l = labels("SELECT * FROM other.l|");
        assert_eq!(l, vec!["logs".to_string()]);
    }

    #[test]
    fn tables_after_from() {
        let l = labels("SELECT * FROM cl|");
        assert_eq!(l[0], "clients");
        let l = labels("SELECT * FROM |");
        assert!(l.starts_with(&["clients".to_string(), "factures".to_string()]));
    }

    #[test]
    fn alias_columns_even_after_cursor() {
        let l = labels("SELECT f.| FROM factures f JOIN clients c ON c.id = f.id_client");
        assert_eq!(l, vec!["id", "id_client", "montant"]);
        let l = labels("SELECT c.n| FROM factures f JOIN clients AS c");
        assert_eq!(l, vec!["nom"]);
    }

    #[test]
    fn columns_of_named_tables_first() {
        let l = labels("SELECT * FROM clients WHERE dat|");
        assert_eq!(l[0], "date_creation");
        // Word start beats elsewhere: `cli` → id_client over… nothing else here.
        let l = labels("SELECT cli| FROM factures");
        assert_eq!(l[0], "id_client");
        // Letters in order.
        let l = labels("SELECT dtc| FROM clients");
        assert_eq!(l[0], "date_creation");
    }

    #[test]
    fn database_qualifier_and_use() {
        assert_eq!(labels("SELECT * FROM other.|"), vec!["logs"]);
        assert_eq!(labels("USE o|"), vec!["other"]);
    }

    #[test]
    fn statement_start_and_keywords() {
        let l = labels("SEL|");
        assert_eq!(l[0], "SELECT");
        let l = labels("SELECT 1; UPD|");
        assert_eq!(l[0], "UPDATE");
        let l = labels("SELECT * FROM clients c |");
        assert!(l.contains(&"WHERE".to_string()));
    }

    #[test]
    fn nothing_in_strings() {
        assert!(labels("SELECT 'cl|'").is_empty());
        assert!(labels("SELECT 1 -- cl|").is_empty());
    }

    #[test]
    fn quoting() {
        assert_eq!(quote_ident("order"), "`order`");
        assert_eq!(quote_ident("date creation"), "`date creation`");
        assert_eq!(quote_ident("id_client"), "id_client");
    }
}
