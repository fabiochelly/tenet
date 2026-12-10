//! Structure comparison: two schemas, or two tables, read with SHOW CREATE (exactly what the
//! server knows), split into columns, keys, foreign keys, checks and options, then compared.
//! Each difference carries its own piece of SQL; `script` joins the chosen ones into one ALTER
//! per table, in an order the server accepts (foreign keys dropped first and added last).

use mysql_async::prelude::Queryable;

use crate::db::{Result, Server};
use crate::dump::strip_definer;

/// A name always backquoted, as SHOW CREATE writes it.
fn quote_ident(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyKind {
    Primary,
    Index,
    Foreign,
    Check,
}

#[derive(Clone, Debug)]
pub struct Part {
    /// `PRIMARY` for the primary key.
    pub name: String,
    /// The line of SHOW CREATE, without the trailing comma.
    pub def: String,
}

#[derive(Clone, Debug)]
pub struct Key {
    pub kind: KeyKind,
    pub part: Part,
}

#[derive(Clone, Debug)]
pub struct TableDef {
    pub name: String,
    pub is_view: bool,
    pub create: String,
    pub columns: Vec<Part>,
    pub keys: Vec<Key>,
    /// ENGINE, DEFAULT CHARSET, COLLATE, ROW_FORMAT, COMMENT (AUTO_INCREMENT left out).
    pub options: Vec<(String, String)>,
}

/// The name in a backquoted identifier at the start of `s`.
fn ident_at(s: &str) -> Option<(String, &str)> {
    let s = s.strip_prefix('`')?;
    let mut name = String::new();
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if c == '`' {
            if chars.peek().is_some_and(|(_, n)| *n == '`') {
                name.push('`');
                chars.next();
                continue;
            }
            return Some((name, &s[i + 1..]));
        }
        name.push(c);
    }
    None
}

/// Splits the table options line: `ENGINE=InnoDB DEFAULT CHARSET=x COMMENT='a b'`.
fn parse_options(line: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = line.trim();
    while !rest.is_empty() {
        let Some(eq) = rest.find('=') else { break };
        let key = rest[..eq].trim().to_ascii_uppercase();
        let after = &rest[eq + 1..];
        let (value, tail) = if let Some(q) = after.strip_prefix('\'') {
            // A quoted value, '' inside.
            let mut end = 0;
            let b = q.as_bytes();
            let mut i = 0;
            while i < b.len() {
                if b[i] == b'\'' {
                    if b.get(i + 1) == Some(&b'\'') {
                        i += 2;
                        continue;
                    }
                    end = i;
                    break;
                }
                i += 1;
            }
            (format!("'{}'", &q[..end]), &q[(end + 1).min(q.len())..])
        } else {
            let end = after.find(char::is_whitespace).unwrap_or(after.len());
            (after[..end].to_string(), &after[end..])
        };
        out.push((key, value));
        rest = tail.trim_start();
    }
    out
}

const OPTIONS: &[&str] = &["ENGINE", "DEFAULT CHARSET", "COLLATE", "ROW_FORMAT", "COMMENT"];

/// SHOW CREATE TABLE cut into its parts. MySQL and MariaDB put one definition per line.
pub fn parse_create(name: &str, create: &str) -> TableDef {
    let mut t = TableDef { name: name.to_string(), is_view: false, create: create.to_string(), columns: Vec::new(), keys: Vec::new(), options: Vec::new() };
    if !create.trim_start().to_ascii_uppercase().starts_with("CREATE TABLE") && !create.trim_start().to_ascii_uppercase().starts_with("CREATE TEMPORARY") {
        t.is_view = true;
        return t;
    }
    for line in create.lines().skip(1) {
        let l = line.trim();
        if let Some(rest) = l.strip_prefix(')') {
            // `) ENGINE=… */` and a partition clause on the next lines: options only.
            let rest = rest.split("/*").next().unwrap_or(rest);
            t.options = parse_options(rest).into_iter().filter(|(k, _)| OPTIONS.contains(&k.as_str())).collect();
            break;
        }
        let def = l.trim_end_matches(',').to_string();
        if def.starts_with('`') {
            if let Some((n, _)) = ident_at(&def) {
                t.columns.push(Part { name: n, def });
            }
        } else if def.starts_with("PRIMARY KEY") {
            t.keys.push(Key { kind: KeyKind::Primary, part: Part { name: "PRIMARY".into(), def } });
        } else if let Some(rest) = def.strip_prefix("CONSTRAINT ") {
            let Some((n, tail)) = ident_at(rest) else { continue };
            let kind = if tail.trim_start().starts_with("FOREIGN KEY") { KeyKind::Foreign } else { KeyKind::Check };
            t.keys.push(Key { kind, part: Part { name: n, def } });
        } else {
            // UNIQUE KEY, KEY, FULLTEXT KEY, SPATIAL KEY, VECTOR KEY… then the name.
            if let Some(at) = def.find('`')
                && let Some((n, _)) = ident_at(&def[at..])
            {
                t.keys.push(Key { kind: KeyKind::Index, part: Part { name: n, def } });
            }
        }
    }
    t
}

/// Every table and view of `db` (or only `only`), read in parallel.
pub async fn fetch(server: &Server, db: &str, only: Option<&[String]>) -> Result<Vec<TableDef>> {
    let mut c = server.pooled().await?;
    let mut names: Vec<(String, String)> = c
        .exec("SELECT TABLE_NAME, TABLE_TYPE FROM information_schema.TABLES WHERE TABLE_SCHEMA = ? ORDER BY TABLE_NAME", (db,))
        .await
        .map_err(|e| e.to_string())?;
    drop(c);
    if let Some(only) = only {
        names.retain(|(n, _)| only.iter().any(|o| o.eq_ignore_ascii_case(n)));
    }
    let workers = 8.min(names.len().max(1));
    let chunks: Vec<Vec<(String, String)>> = (0..workers).map(|w| names.iter().skip(w).step_by(workers).cloned().collect()).collect();
    let qdb = quote_ident(db);
    let tasks = chunks.into_iter().map(|chunk| {
        let qdb = qdb.clone();
        async move {
            let mut c = server.pooled().await?;
            let mut out = Vec::new();
            for (name, kind) in chunk {
                let what = if kind.contains("VIEW") { "VIEW" } else { "TABLE" };
                let row: Option<mysql_async::Row> = c.query_first(format!("SHOW CREATE {what} {qdb}.{}", quote_ident(&name))).await.map_err(|e| format!("{name} : {e}"))?;
                let create: String = row.and_then(|r| r.get(1)).ok_or_else(|| format!("{name} : SHOW CREATE vide"))?;
                let mut t = parse_create(&name, &create);
                t.is_view = what == "VIEW";
                out.push(t);
            }
            Ok::<_, String>(out)
        }
    });
    let mut all: Vec<TableDef> = futures_join(tasks).await?.into_iter().flatten().collect();
    all.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(all)
}

async fn futures_join<T: Unpin, F: std::future::Future<Output = Result<T>>>(tasks: impl Iterator<Item = F>) -> Result<Vec<T>> {
    let futs: Vec<std::pin::Pin<Box<F>>> = tasks.map(Box::pin).collect();
    let mut out = Vec::with_capacity(futs.len());
    // Polled together: each its own connection.
    let results = JoinAll { futs: futs.into_iter().map(Some).collect(), done: Vec::new() }.await;
    for r in results {
        out.push(r?);
    }
    Ok(out)
}

/// A minimal join_all, so as not to pull the futures crate for it.
struct JoinAll<F: std::future::Future> {
    futs: Vec<Option<std::pin::Pin<Box<F>>>>,
    done: Vec<Option<F::Output>>,
}

impl<F: std::future::Future> std::future::Future for JoinAll<F>
where
    F::Output: Unpin,
{
    type Output = Vec<F::Output>;
    fn poll(self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<Self::Output> {
        let this = self.get_mut();
        if this.done.is_empty() {
            this.done = (0..this.futs.len()).map(|_| None).collect();
        }
        let mut pending = false;
        for (i, f) in this.futs.iter_mut().enumerate() {
            if let Some(fut) = f {
                match fut.as_mut().poll(cx) {
                    std::task::Poll::Ready(v) => {
                        this.done[i] = Some(v);
                        *f = None;
                    }
                    std::task::Poll::Pending => pending = true,
                }
            }
        }
        if pending {
            std::task::Poll::Pending
        } else {
            std::task::Poll::Ready(this.done.iter_mut().map(|d| d.take().unwrap()).collect())
        }
    }
}

/// What kind of difference.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Added,
    Removed,
    Modified,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Object {
    Table,
    View,
    Column,
    Index,
    PrimaryKey,
    ForeignKey,
    Check,
    Option,
}

impl Object {
    pub fn label(self) -> &'static str {
        match self {
            Object::Table => "table",
            Object::View => "vue",
            Object::Column => "colonne",
            Object::Index => "index",
            Object::PrimaryKey => "clé primaire",
            Object::ForeignKey => "clé étrangère",
            Object::Check => "contrainte",
            Object::Option => "option",
        }
    }
}

/// Where a difference's SQL goes in the script.
#[derive(Clone, Debug)]
enum Sql {
    /// A whole statement, in a phase.
    Statement(u8, String),
    /// A clause of the table's ALTER, by order.
    Clause(u8, String),
    /// A clause of a separate ALTER run at the end (foreign keys added).
    Late(String),
    /// A foreign key dropped before anything else.
    Early(String),
}

#[derive(Clone, Debug)]
pub struct DiffItem {
    /// The table in the target.
    pub table: String,
    pub object: Object,
    pub change: Change,
    pub name: String,
    /// The reference's definition, the target's.
    pub reference: Option<String>,
    pub target: Option<String>,
    /// Checked by default (everything but dropping a whole table or view).
    pub default_on: bool,
    sql: Vec<Sql>,
}

impl DiffItem {
    /// Its SQL alone, for display.
    pub fn sql_preview(&self, db: Option<&str>) -> String {
        let q = qualified(db, &self.table);
        self.sql
            .iter()
            .map(|s| match s {
                Sql::Statement(_, s) => s.clone(),
                Sql::Clause(_, c) | Sql::Late(c) | Sql::Early(c) => format!("ALTER TABLE {q} {c};"),
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn qualified(db: Option<&str>, table: &str) -> String {
    match db {
        Some(db) => format!("{}.{}", quote_ident(db), quote_ident(table)),
        None => quote_ident(table),
    }
}

/// A definition compared without what only differs between versions: integer display widths
/// (`int(11)` and `int`), spaces, case of keywords.
fn normalize(def: &str) -> String {
    // On bytes: the patterns are ASCII, so accents (comments, defaults) pass through untouched.
    let b = def.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let mut skipped = false;
        if i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_' || b[i - 1] >= 0x80) {
            for ty in ["tinyint(", "smallint(", "mediumint(", "bigint(", "int("] {
                let t = ty.as_bytes();
                if b.len() - i >= t.len() && b[i..i + t.len()].eq_ignore_ascii_case(t) {
                    let digits = b[i + t.len()..].iter().take_while(|c| c.is_ascii_digit()).count();
                    if digits > 0 && b.get(i + t.len() + digits) == Some(&b')') {
                        out.extend_from_slice(&t[..t.len() - 1].to_ascii_lowercase());
                        i += t.len() + digits + 1;
                        skipped = true;
                    }
                    break;
                }
            }
        }
        if !skipped {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A view's text with its database names removed, and the definer.
fn view_body(create: &str, db: &str) -> String {
    let s = strip_definer(create);
    let s = s.replace(&format!("{}.", quote_ident(db)), "");
    normalize(&s)
}

/// The view's CREATE for the target: CREATE OR REPLACE, the target's database.
fn view_for_target(create: &str, ref_db: &str, target_db: &str) -> String {
    let s = strip_definer(create).replace(&format!("{}.", quote_ident(ref_db)), &format!("{}.", quote_ident(target_db)));
    match s.find("CREATE ") {
        Some(0) => format!("CREATE OR REPLACE {}", &s["CREATE ".len()..]),
        _ => s,
    }
}

/// A table's CREATE for the target: its database, its name, no AUTO_INCREMENT counter.
fn table_for_target(create: &str, name: &str, target_db: Option<&str>) -> String {
    let mut s = create.to_string();
    let head = format!("CREATE TABLE {}", quote_ident(name));
    if s.starts_with(&head) {
        s = format!("CREATE TABLE IF NOT EXISTS {}{}", qualified(target_db, name), &s[head.len()..]);
    }
    // ` AUTO_INCREMENT=123` in the options line.
    if let Some(at) = s.rfind(" AUTO_INCREMENT=") {
        let end = s[at + 16..].find(|c: char| !c.is_ascii_digit()).map_or(s.len(), |k| at + 16 + k);
        s.replace_range(at..end, "");
    }
    s
}

fn drop_key(k: &Key) -> String {
    match k.kind {
        KeyKind::Primary => "DROP PRIMARY KEY".into(),
        KeyKind::Index => format!("DROP INDEX {}", quote_ident(&k.part.name)),
        KeyKind::Foreign => format!("DROP FOREIGN KEY {}", quote_ident(&k.part.name)),
        KeyKind::Check => format!("DROP CONSTRAINT {}", quote_ident(&k.part.name)),
    }
}

fn key_object(k: &KeyKind) -> Object {
    match k {
        KeyKind::Primary => Object::PrimaryKey,
        KeyKind::Index => Object::Index,
        KeyKind::Foreign => Object::ForeignKey,
        KeyKind::Check => Object::Check,
    }
}

// Clause order within a table's ALTER.
const O_DROP_KEY: u8 = 1;
const O_DROP_COL: u8 = 2;
const O_COL: u8 = 3;
const O_ADD_KEY: u8 = 4;
const O_OPTION: u8 = 5;
// Statement phases.
const P_CREATE: u8 = 1;
const P_DROP: u8 = 3;
const P_VIEW: u8 = 4;

/// The differences that make `target` (named as in the target) like `reference`.
pub fn diff_table(reference: &TableDef, target: &TableDef, items: &mut Vec<DiffItem>) {
    let table = target.name.clone();
    let item = |object, change, name: &str, r: Option<&str>, t: Option<&str>, sql: Vec<Sql>| DiffItem {
        table: table.clone(),
        object,
        change,
        name: name.to_string(),
        reference: r.map(str::to_string),
        target: t.map(str::to_string),
        default_on: true,
        sql,
    };
    let find = |cols: &[Part], n: &str| cols.iter().position(|c| c.name.eq_ignore_ascii_case(n));
    // Columns: added in the reference's order, each after the one before it.
    let common_ref: Vec<&str> = reference.columns.iter().filter(|c| find(&target.columns, &c.name).is_some()).map(|c| c.name.as_str()).collect();
    let common_tgt: Vec<&str> = target.columns.iter().filter(|c| find(&reference.columns, &c.name).is_some()).map(|c| c.name.as_str()).collect();
    for (i, c) in reference.columns.iter().enumerate() {
        let place = if i == 0 { " FIRST".to_string() } else { format!(" AFTER {}", quote_ident(&reference.columns[i - 1].name)) };
        match find(&target.columns, &c.name) {
            None => items.push(item(Object::Column, Change::Added, &c.name, Some(&c.def), None, vec![Sql::Clause(O_COL, format!("ADD COLUMN {}{place}", c.def))])),
            Some(j) => {
                let t = &target.columns[j];
                let same = normalize(&c.def).eq_ignore_ascii_case(&normalize(&t.def));
                // Moved: its predecessor among the common columns is not the same.
                let pr = common_ref.iter().position(|n| n.eq_ignore_ascii_case(&c.name)).and_then(|k| k.checked_sub(1)).map(|k| common_ref[k].to_ascii_lowercase());
                let pt = common_tgt.iter().position(|n| n.eq_ignore_ascii_case(&c.name)).and_then(|k| k.checked_sub(1)).map(|k| common_tgt[k].to_ascii_lowercase());
                let moved = pr != pt;
                if !same || moved {
                    let what = if same { "position".to_string() } else { String::new() };
                    let mut it = item(Object::Column, Change::Modified, &c.name, Some(&c.def), Some(&t.def), vec![Sql::Clause(O_COL, format!("MODIFY COLUMN {}{}", c.def, if moved { place.as_str() } else { "" }))]);
                    if same {
                        it.reference = Some(format!("{} ({what})", c.def));
                    }
                    items.push(it);
                }
            }
        }
    }
    for t in &target.columns {
        if find(&reference.columns, &t.name).is_none() {
            items.push(item(Object::Column, Change::Removed, &t.name, None, Some(&t.def), vec![Sql::Clause(O_DROP_COL, format!("DROP COLUMN {}", quote_ident(&t.name)))]));
        }
    }
    // Keys.
    let kfind = |keys: &[Key], k: &Key| keys.iter().position(|o| o.kind == k.kind && o.part.name.eq_ignore_ascii_case(&k.part.name));
    for k in &reference.keys {
        let add = format!("ADD {}", k.part.def);
        let obj = key_object(&k.kind);
        match kfind(&target.keys, k) {
            None => {
                let sql = if k.kind == KeyKind::Foreign { vec![Sql::Late(add)] } else { vec![Sql::Clause(O_ADD_KEY, add)] };
                items.push(item(obj, Change::Added, &k.part.name, Some(&k.part.def), None, sql));
            }
            Some(j) => {
                let t = &target.keys[j];
                if !normalize(&k.part.def).eq_ignore_ascii_case(&normalize(&t.part.def)) {
                    let sql = if k.kind == KeyKind::Foreign { vec![Sql::Early(drop_key(t)), Sql::Late(add)] } else { vec![Sql::Clause(O_DROP_KEY, drop_key(t)), Sql::Clause(O_ADD_KEY, add)] };
                    items.push(item(obj, Change::Modified, &k.part.name, Some(&k.part.def), Some(&t.part.def), sql));
                }
            }
        }
    }
    for t in &target.keys {
        if kfind(&reference.keys, t).is_none() {
            let sql = if t.kind == KeyKind::Foreign { vec![Sql::Early(drop_key(t))] } else { vec![Sql::Clause(O_DROP_KEY, drop_key(t))] };
            items.push(item(key_object(&t.kind), Change::Removed, &t.part.name, None, Some(&t.part.def), sql));
        }
    }
    // Options.
    for (k, v) in &reference.options {
        let tv = target.options.iter().find(|(tk, _)| tk == k).map(|(_, v)| v.as_str());
        if tv.is_none_or(|tv| !tv.eq_ignore_ascii_case(v)) {
            items.push(item(Object::Option, if tv.is_some() { Change::Modified } else { Change::Added }, k, Some(&format!("{k}={v}")), tv.map(|tv| format!("{k}={tv}")).as_deref(), vec![Sql::Clause(O_OPTION, format!("{k}={v}"))]));
        }
    }
    if reference.options.iter().all(|(k, _)| k != "COMMENT") && target.options.iter().any(|(k, _)| k == "COMMENT") {
        items.push(item(Object::Option, Change::Removed, "COMMENT", None, Some("COMMENT"), vec![Sql::Clause(O_OPTION, "COMMENT=''".into())]));
    }
}

/// Two schemas: the tables and views of `reference` that `target` lacks, has in another shape,
/// or has in excess.
pub fn diff_schemas(reference: &[TableDef], ref_db: &str, target: &[TableDef], target_db: &str) -> Vec<DiffItem> {
    let mut items = Vec::new();
    fn tfind<'a>(list: &'a [TableDef], n: &str) -> Option<&'a TableDef> {
        list.iter().find(|t| t.name.eq_ignore_ascii_case(n))
    }
    for r in reference {
        let obj = if r.is_view { Object::View } else { Object::Table };
        match tfind(target, &r.name) {
            None => {
                let sql = if r.is_view { Sql::Statement(P_VIEW, format!("{};", view_for_target(&r.create, ref_db, target_db))) } else { Sql::Statement(P_CREATE, format!("{};", table_for_target(&r.create, &r.name, Some(target_db)))) };
                items.push(DiffItem { table: r.name.clone(), object: obj, change: Change::Added, name: r.name.clone(), reference: Some(String::new()), target: None, default_on: true, sql: vec![sql] });
            }
            Some(t) if r.is_view || t.is_view => {
                if r.is_view != t.is_view || view_body(&r.create, ref_db) != view_body(&t.create, target_db) {
                    let mut sql = Vec::new();
                    if !t.is_view {
                        sql.push(Sql::Statement(P_VIEW, format!("DROP TABLE {};", qualified(Some(target_db), &t.name))));
                    }
                    if r.is_view {
                        sql.push(Sql::Statement(P_VIEW, format!("{};", view_for_target(&r.create, ref_db, target_db))));
                    } else {
                        sql.push(Sql::Statement(P_VIEW, format!("DROP VIEW {};", qualified(Some(target_db), &t.name))));
                        sql.push(Sql::Statement(P_VIEW, format!("{};", table_for_target(&r.create, &r.name, Some(target_db)))));
                    }
                    items.push(DiffItem { table: t.name.clone(), object: obj, change: Change::Modified, name: r.name.clone(), reference: Some(strip_definer(&r.create)), target: Some(strip_definer(&t.create)), default_on: true, sql });
                }
            }
            Some(t) => diff_table(r, t, &mut items),
        }
    }
    for t in target {
        if tfind(reference, &t.name).is_none() {
            let (obj, kw) = if t.is_view { (Object::View, "VIEW") } else { (Object::Table, "TABLE") };
            items.push(DiffItem {
                table: t.name.clone(),
                object: obj,
                change: Change::Removed,
                name: t.name.clone(),
                reference: None,
                target: Some(String::new()),
                default_on: false,
                sql: vec![Sql::Statement(P_DROP, format!("DROP {kw} {};", qualified(Some(target_db), &t.name)))],
            });
        }
    }
    items
}

/// The script of the chosen items, against `db` (None: the tables unqualified).
pub fn script(items: &[DiffItem], chosen: &[bool], db: Option<&str>, header: &str) -> String {
    let picked: Vec<&DiffItem> = items.iter().zip(chosen).filter(|(_, c)| **c).map(|(i, _)| i).collect();
    if picked.is_empty() {
        return format!("-- {header}\n-- Rien à appliquer.\n");
    }
    let mut early = Vec::new();
    let mut statements: Vec<(u8, String)> = Vec::new();
    let mut clauses: Vec<(String, Vec<(u8, String)>)> = Vec::new();
    let mut late: Vec<(String, Vec<String>)> = Vec::new();
    let mut fk = false;
    for it in &picked {
        for s in &it.sql {
            match s {
                Sql::Statement(p, s) => statements.push((*p, s.clone())),
                Sql::Early(c) => {
                    early.push(format!("ALTER TABLE {} {c};", qualified(db, &it.table)));
                    fk = true;
                }
                Sql::Clause(o, c) => match clauses.iter_mut().find(|(t, _)| *t == it.table) {
                    Some((_, v)) => v.push((*o, c.clone())),
                    None => clauses.push((it.table.clone(), vec![(*o, c.clone())])),
                },
                Sql::Late(c) => {
                    fk = true;
                    match late.iter_mut().find(|(t, _)| *t == it.table) {
                        Some((_, v)) => v.push(c.clone()),
                        None => late.push((it.table.clone(), vec![c.clone()])),
                    }
                }
            }
        }
        if it.object == Object::Table && it.change == Change::Added {
            fk = true;
        }
    }
    let mut out = format!("-- {header}\n");
    if fk {
        out.push_str("SET FOREIGN_KEY_CHECKS = 0;\n");
    }
    let section = |out: &mut String, title: &str| {
        out.push_str(&format!("\n-- {title}\n"));
    };
    if !early.is_empty() {
        section(&mut out, "Clés étrangères retirées d'abord");
        for s in early {
            out.push_str(&s);
            out.push('\n');
        }
    }
    statements.sort_by_key(|(p, _)| *p);
    let creates: Vec<&String> = statements.iter().filter(|(p, _)| *p == P_CREATE).map(|(_, s)| s).collect();
    if !creates.is_empty() {
        section(&mut out, "Tables manquantes");
        for s in creates {
            out.push_str(s);
            out.push_str("\n\n");
        }
    }
    if !clauses.is_empty() {
        section(&mut out, "Tables modifiées");
        for (table, mut cs) in clauses {
            // Stable: the columns keep the reference's order.
            cs.sort_by_key(|(o, _)| *o);
            out.push_str(&format!("ALTER TABLE {}\n  {};\n", qualified(db, &table), cs.into_iter().map(|(_, c)| c).collect::<Vec<_>>().join(",\n  ")));
        }
    }
    if !late.is_empty() {
        section(&mut out, "Clés étrangères");
        for (table, cs) in late {
            out.push_str(&format!("ALTER TABLE {}\n  {};\n", qualified(db, &table), cs.join(",\n  ")));
        }
    }
    let drops: Vec<&String> = statements.iter().filter(|(p, _)| *p == P_DROP).map(|(_, s)| s).collect();
    if !drops.is_empty() {
        section(&mut out, "En trop dans la cible");
        for s in drops {
            out.push_str(s);
            out.push('\n');
        }
    }
    let views: Vec<&String> = statements.iter().filter(|(p, _)| *p == P_VIEW).map(|(_, s)| s).collect();
    if !views.is_empty() {
        section(&mut out, "Vues");
        for s in views {
            out.push_str(s);
            out.push('\n');
        }
    }
    if fk {
        out.push_str("\nSET FOREIGN_KEY_CHECKS = 1;\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "CREATE TABLE `clients` (
  `id` int NOT NULL AUTO_INCREMENT,
  `nom` varchar(80) NOT NULL,
  `email` varchar(120) DEFAULT NULL,
  `societe_id` int DEFAULT NULL,
  PRIMARY KEY (`id`),
  UNIQUE KEY `email` (`email`),
  KEY `societe_id` (`societe_id`),
  CONSTRAINT `fk_societe` FOREIGN KEY (`societe_id`) REFERENCES `societes` (`id`) ON DELETE SET NULL
) ENGINE=InnoDB AUTO_INCREMENT=42 DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci COMMENT='Les clients'";

    const B: &str = "CREATE TABLE `clients` (
  `id` int(11) NOT NULL AUTO_INCREMENT,
  `nom` varchar(50) NOT NULL,
  `vieux` tinyint(1) DEFAULT NULL,
  `societe_id` int(11) DEFAULT NULL,
  PRIMARY KEY (`id`),
  KEY `societe_id` (`societe_id`,`nom`)
) ENGINE=MyISAM AUTO_INCREMENT=7 DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci";

    #[test]
    fn parses_show_create() {
        let t = parse_create("clients", A);
        assert_eq!(t.columns.len(), 4);
        assert_eq!(t.columns[1].def, "`nom` varchar(80) NOT NULL");
        assert_eq!(t.keys.len(), 4);
        assert_eq!(t.keys[3].kind, KeyKind::Foreign);
        assert_eq!(t.keys[3].part.name, "fk_societe");
        assert!(t.options.iter().any(|(k, v)| k == "COMMENT" && v == "'Les clients'"));
        assert!(!t.options.iter().any(|(k, _)| k == "AUTO_INCREMENT"));
    }

    #[test]
    fn display_widths_are_not_differences() {
        assert_eq!(normalize("`id` int(11) NOT NULL"), normalize("`id` int NOT NULL"));
        assert_ne!(normalize("`n` varchar(11)"), normalize("`n` varchar(12)"));
        assert_eq!(normalize("`p` point(3)"), "`p` point(3)");
        // Accents anywhere: kept as they are, never cut.
        assert_eq!(normalize("`rôle` int(11) COMMENT 'Gérée côté client'"), "`rôle` int COMMENT 'Gérée côté client'");
        assert_eq!(normalize("`ô` varchar(3) DEFAULT 'é'"), "`ô` varchar(3) DEFAULT 'é'");
        assert_eq!(normalize("ôint(2)"), "ôint(2)");
    }

    #[test]
    fn table_diff_and_script() {
        let r = parse_create("clients", A);
        let t = parse_create("clients", B);
        let mut items = Vec::new();
        diff_table(&r, &t, &mut items);
        let names: Vec<(Object, Change, &str)> = items.iter().map(|i| (i.object, i.change, i.name.as_str())).collect();
        assert!(names.contains(&(Object::Column, Change::Modified, "nom")));
        assert!(names.contains(&(Object::Column, Change::Added, "email")));
        assert!(names.contains(&(Object::Column, Change::Removed, "vieux")));
        assert!(!names.iter().any(|n| n.2 == "id"), "int(11) = int");
        assert!(names.contains(&(Object::Index, Change::Added, "email")));
        assert!(names.contains(&(Object::Index, Change::Modified, "societe_id")));
        assert!(names.contains(&(Object::ForeignKey, Change::Added, "fk_societe")));
        assert!(names.contains(&(Object::Option, Change::Modified, "ENGINE")));
        assert!(names.contains(&(Object::Option, Change::Added, "COMMENT")));
        let all = vec![true; items.len()];
        let s = script(&items, &all, Some("crm"), "test");
        assert!(s.contains("ALTER TABLE `crm`.`clients`\n  DROP INDEX `societe_id`,"), "{s}");
        assert!(s.contains("ADD COLUMN `email` varchar(120) DEFAULT NULL AFTER `nom`"), "{s}");
        assert!(s.contains("DROP COLUMN `vieux`"));
        assert!(s.contains("ADD CONSTRAINT `fk_societe` FOREIGN KEY"));
        assert!(s.contains("ENGINE=InnoDB"));
        // The foreign key comes after the table's ALTER.
        assert!(s.find("ADD CONSTRAINT").unwrap() > s.find("DROP COLUMN").unwrap());
        // Nothing chosen, nothing done.
        let none = vec![false; items.len()];
        assert!(script(&items, &none, None, "x").contains("Rien"));
    }

    #[test]
    fn moved_column() {
        let r = parse_create("t", "CREATE TABLE `t` (\n  `a` int,\n  `b` int,\n  `c` int\n) ENGINE=InnoDB");
        let t = parse_create("t", "CREATE TABLE `t` (\n  `a` int,\n  `c` int,\n  `b` int\n) ENGINE=InnoDB");
        let mut items = Vec::new();
        diff_table(&r, &t, &mut items);
        assert!(!items.is_empty());
        let s = script(&items, &vec![true; items.len()], None, "x");
        assert!(s.contains("AFTER `a`") || s.contains("AFTER `b`"), "{s}");
    }

    #[test]
    fn schema_diff() {
        let r = vec![parse_create("clients", A), parse_create("factures", "CREATE TABLE `factures` (\n  `id` int NOT NULL,\n  PRIMARY KEY (`id`)\n) ENGINE=InnoDB AUTO_INCREMENT=9 DEFAULT CHARSET=utf8mb4")];
        let t = vec![parse_create("clients", A), parse_create("old", "CREATE TABLE `old` (\n  `id` int\n) ENGINE=InnoDB")];
        let items = diff_schemas(&r, "a", &t, "b");
        assert_eq!(items.len(), 2);
        let create = items.iter().find(|i| i.name == "factures").unwrap();
        assert!(create.default_on);
        let drop = items.iter().find(|i| i.name == "old").unwrap();
        assert!(!drop.default_on, "a table is not dropped unless asked");
        let s = script(&items, &[true, false], Some("b"), "x");
        assert!(s.contains("CREATE TABLE IF NOT EXISTS `b`.`factures`"), "{s}");
        assert!(!s.contains("AUTO_INCREMENT=9"));
    }
}
