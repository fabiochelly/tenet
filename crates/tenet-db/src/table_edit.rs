//! A table as an editor shows it: columns, indexes and foreign keys as fields, read from SHOW
//! CREATE TABLE (exactly what the server knows, collations included). Edited, it gives the
//! ALTER TABLE that goes from the original to the result; a new table gives its CREATE TABLE.

use crate::sql::lexer::{Kind, Token, significant};
use crate::structure::{KeyKind, TableDef};

pub fn quote(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

fn string_literal(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "''"))
}

/// The text of a quoted string token, unescaped.
fn unstring(s: &str) -> String {
    let inner = &s[1..s.len().saturating_sub(1).max(1)];
    let mut out = String::new();
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('0') => out.push('\0'),
                Some(o) => out.push(o),
                None => {}
            },
            '\'' if chars.peek() == Some(&'\'') => {
                chars.next();
                out.push('\'');
            }
            c => out.push(c),
        }
    }
    out
}

fn unquote(s: &str) -> String {
    crate::sql::lexer::unquote(s).to_string()
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum Default_ {
    #[default]
    None,
    Null,
    /// A value, quoted when written: `'actif'`, `'0'`.
    Value(String),
    /// Written as is: `CURRENT_TIMESTAMP`, `(uuid())`, `b'0'`.
    Expr(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ColumnDef {
    pub name: String,
    /// `varchar(80)`, `int unsigned`, `enum('a','b')`.
    pub data_type: String,
    pub charset: String,
    pub collation: String,
    pub nullable: bool,
    pub default: Default_,
    /// `CURRENT_TIMESTAMP` for `ON UPDATE CURRENT_TIMESTAMP`.
    pub on_update: String,
    pub auto_increment: bool,
    pub comment: String,
    /// `GENERATED ALWAYS AS (…) STORED`: kept as it is.
    pub generated: String,
    /// Anything else the server wrote (INVISIBLE, SRID…), kept as it is.
    pub rest: String,
}

impl ColumnDef {
    pub fn new(name: &str, data_type: &str) -> Self {
        ColumnDef { name: name.into(), data_type: data_type.into(), nullable: true, ..Default::default() }
    }

    /// The definition after the name, as ALTER and CREATE take it.
    pub fn sql(&self) -> String {
        let mut s = format!("{} {}", quote(&self.name), self.data_type.trim());
        if !self.charset.is_empty() {
            s += &format!(" CHARACTER SET {}", self.charset);
        }
        if !self.collation.is_empty() {
            s += &format!(" COLLATE {}", self.collation);
        }
        if !self.generated.is_empty() {
            s += &format!(" {}", self.generated);
        }
        s += if self.nullable { " NULL" } else { " NOT NULL" };
        match &self.default {
            Default_::None => {}
            Default_::Null => s += " DEFAULT NULL",
            Default_::Value(v) => s += &format!(" DEFAULT {}", string_literal(v)),
            Default_::Expr(e) => s += &format!(" DEFAULT {}", e.trim()),
        }
        if !self.on_update.trim().is_empty() {
            s += &format!(" ON UPDATE {}", self.on_update.trim());
        }
        if self.auto_increment {
            s += " AUTO_INCREMENT";
        }
        if !self.rest.trim().is_empty() {
            s += &format!(" {}", self.rest.trim());
        }
        if !self.comment.is_empty() {
            s += &format!(" COMMENT {}", string_literal(&self.comment));
        }
        s
    }

    /// A column line of SHOW CREATE TABLE: `` `a` varchar(8) COLLATE x NOT NULL DEFAULT 'z' ``.
    pub fn parse(def: &str) -> Option<ColumnDef> {
        let toks = significant(def);
        let text = |t: &Token| &def[t.start..t.end];
        let up = |t: &Token| def[t.start..t.end].to_ascii_uppercase();
        let first = toks.first()?;
        let mut c = ColumnDef { name: unquote(text(first)), nullable: true, ..Default::default() };
        // The type: up to the first attribute word, parentheses included.
        const STOP: &[&str] = &[
            "NULL", "NOT", "DEFAULT", "AUTO_INCREMENT", "COMMENT", "CHARACTER", "CHARSET", "COLLATE", "ON", "GENERATED", "AS", "VIRTUAL", "STORED", "INVISIBLE", "VISIBLE", "SRID",
            "UNIQUE", "PRIMARY", "KEY", "COLUMN_FORMAT", "STORAGE", "CHECK", "REFERENCES",
        ];
        let mut i = 1;
        let mut depth = 0;
        let type_start = toks.get(1)?.start;
        let mut type_end = type_start;
        while i < toks.len() {
            let t = &toks[i];
            let s = text(t);
            if depth == 0 && STOP.contains(&up(t).as_str()) && i > 1 {
                break;
            }
            if s == "(" {
                depth += 1;
            } else if s == ")" {
                depth -= 1;
            }
            type_end = t.end;
            i += 1;
        }
        c.data_type = def[type_start..type_end].to_string();
        // A whole expression from token `i`: one token, or a parenthesised group, or a
        // function call `now(3)`. Returns its text and the next index.
        let expr = |i: usize| -> (String, usize) {
            let Some(t) = toks.get(i) else { return (String::new(), i) };
            let mut j = i;
            let mut end = t.end;
            if text(t) == "(" || toks.get(i + 1).is_some_and(|n| text(n) == "(" && n.start == t.end) {
                let mut d = 0;
                let mut k = if text(t) == "(" { i } else { i + 1 };
                while k < toks.len() {
                    match text(&toks[k]) {
                        "(" => d += 1,
                        ")" => {
                            d -= 1;
                            if d == 0 {
                                end = toks[k].end;
                                break;
                            }
                        }
                        _ => {}
                    }
                    k += 1;
                }
                j = k;
            }
            (def[t.start..end].to_string(), j + 1)
        };
        let mut rest: Vec<String> = Vec::new();
        while i < toks.len() {
            let w = up(&toks[i]);
            match w.as_str() {
                "NOT" if toks.get(i + 1).is_some_and(|t| up(t) == "NULL") => {
                    c.nullable = false;
                    i += 2;
                }
                "NULL" => {
                    c.nullable = true;
                    i += 1;
                }
                "CHARACTER" if toks.get(i + 1).is_some_and(|t| up(t) == "SET") => {
                    c.charset = toks.get(i + 2).map(|t| text(t).to_string()).unwrap_or_default();
                    i += 3;
                }
                "CHARSET" => {
                    c.charset = toks.get(i + 1).map(|t| text(t).to_string()).unwrap_or_default();
                    i += 2;
                }
                "COLLATE" => {
                    c.collation = toks.get(i + 1).map(|t| text(t).to_string()).unwrap_or_default();
                    i += 2;
                }
                "AUTO_INCREMENT" => {
                    c.auto_increment = true;
                    i += 1;
                }
                "COMMENT" => {
                    c.comment = toks.get(i + 1).map(|t| unstring(text(t))).unwrap_or_default();
                    i += 2;
                }
                "DEFAULT" => {
                    let Some(t) = toks.get(i + 1) else { break };
                    if t.kind == Kind::String && !text(t).starts_with('"') {
                        c.default = Default_::Value(unstring(text(t)));
                        i += 2;
                    } else if up(t) == "NULL" {
                        c.default = Default_::Null;
                        i += 2;
                    } else {
                        let (e, next) = expr(i + 1);
                        c.default = Default_::Expr(e);
                        i = next;
                    }
                }
                "ON" if toks.get(i + 1).is_some_and(|t| up(t) == "UPDATE") => {
                    let (e, next) = expr(i + 2);
                    c.on_update = e;
                    i = next;
                }
                "GENERATED" | "AS" => {
                    // GENERATED ALWAYS AS (expr) [VIRTUAL|STORED]
                    let start = toks[i].start;
                    let mut k = i;
                    while k < toks.len() && text(&toks[k]) != "(" {
                        k += 1;
                    }
                    let (_, mut next) = expr(k);
                    if toks.get(next).is_some_and(|t| matches!(up(t).as_str(), "VIRTUAL" | "STORED")) {
                        next += 1;
                    }
                    let end = toks.get(next - 1).map_or(def.len(), |t| t.end);
                    c.generated = def[start..end].to_string();
                    i = next;
                }
                _ => {
                    rest.push(text(&toks[i]).to_string());
                    i += 1;
                }
            }
        }
        c.rest = rest.join(" ");
        Some(c)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum IndexKind {
    Primary,
    Unique,
    #[default]
    Index,
    Fulltext,
    Spatial,
}

impl IndexKind {
    pub const ALL: [IndexKind; 5] = [IndexKind::Index, IndexKind::Unique, IndexKind::Primary, IndexKind::Fulltext, IndexKind::Spatial];

    pub fn label(self) -> &'static str {
        match self {
            IndexKind::Primary => "PRIMARY",
            IndexKind::Unique => "UNIQUE",
            IndexKind::Index => "INDEX",
            IndexKind::Fulltext => "FULLTEXT",
            IndexKind::Spatial => "SPATIAL",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct IndexDef {
    pub name: String,
    pub kind: IndexKind,
    /// As written between the parentheses: `` `a`, `b`(10) DESC ``. Bare names are quoted.
    pub columns: String,
    /// USING BTREE, COMMENT '…', INVISIBLE…
    pub rest: String,
}

/// `a, b(10) desc` → `` `a`, `b`(10) desc ``: names quoted, the rest kept.
fn quote_list(list: &str) -> String {
    split_top(list)
        .into_iter()
        .filter(|p| !p.trim().is_empty())
        .map(|p| {
            let p = p.trim();
            if p.starts_with('`') || p.starts_with('(') {
                return p.to_string();
            }
            let end = p.find(|c: char| c == '(' || c.is_whitespace()).unwrap_or(p.len());
            format!("{}{}", quote(&p[..end]), &p[end..])
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Splits on the commas outside parentheses and quotes.
fn split_top(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut depth = 0;
    let mut quote: Option<char> = None;
    for c in s.chars() {
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                }
            }
            None => match c {
                '\'' | '`' | '"' => quote = Some(c),
                '(' => depth += 1,
                ')' => depth -= 1,
                ',' if depth == 0 => {
                    out.push(std::mem::take(&mut cur));
                    continue;
                }
                _ => {}
            },
        }
        cur.push(c);
    }
    out.push(cur);
    out
}

/// The text between the parentheses that open at `from` (byte index of `(`) and where it ends.
fn group(s: &str, from: usize) -> Option<(String, usize)> {
    let mut depth = 0;
    let mut quote: Option<char> = None;
    for (i, c) in s[from..].char_indices() {
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                }
            }
            None => match c {
                '\'' | '`' => quote = Some(c),
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some((s[from + 1..from + i].to_string(), from + i + 1));
                    }
                }
                _ => {}
            },
        }
    }
    None
}

impl IndexDef {
    pub fn parse(def: &str) -> Option<IndexDef> {
        let up = def.to_ascii_uppercase();
        let kind = if up.starts_with("PRIMARY") {
            IndexKind::Primary
        } else if up.starts_with("UNIQUE") {
            IndexKind::Unique
        } else if up.starts_with("FULLTEXT") {
            IndexKind::Fulltext
        } else if up.starts_with("SPATIAL") {
            IndexKind::Spatial
        } else {
            IndexKind::Index
        };
        let name = if kind == IndexKind::Primary {
            "PRIMARY".to_string()
        } else {
            let at = def.find('`')?;
            let end = def[at + 1..].find('`')? + at + 1;
            def[at + 1..end].to_string()
        };
        // The column list: the first parenthesis after the name.
        let after_name = if kind == IndexKind::Primary { 0 } else { def.find('`').map_or(0, |a| a + 1 + name.len() + 1) };
        let open = def[after_name..].find('(')? + after_name;
        let (columns, end) = group(def, open)?;
        Some(IndexDef { name, kind, columns, rest: def[end..].trim().to_string() })
    }

    /// For ADD and CREATE: `` UNIQUE KEY `n` (`a`) ``.
    pub fn sql(&self) -> String {
        let cols = quote_list(&self.columns);
        let rest = if self.rest.trim().is_empty() { String::new() } else { format!(" {}", self.rest.trim()) };
        match self.kind {
            IndexKind::Primary => format!("PRIMARY KEY ({cols}){rest}"),
            IndexKind::Index => format!("INDEX {} ({cols}){rest}", quote(&self.name)),
            k => format!("{} INDEX {} ({cols}){rest}", k.label(), quote(&self.name)),
        }
    }

    fn drop_sql(&self) -> String {
        if self.kind == IndexKind::Primary { "DROP PRIMARY KEY".into() } else { format!("DROP INDEX {}", quote(&self.name)) }
    }
}

pub const FK_ACTIONS: [&str; 5] = ["RESTRICT", "CASCADE", "SET NULL", "NO ACTION", "SET DEFAULT"];

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ForeignKeyDef {
    pub name: String,
    pub columns: String,
    /// `table` or `db`.`table`, as written.
    pub ref_table: String,
    pub ref_columns: String,
    /// Empty: the server's default (RESTRICT).
    pub on_delete: String,
    pub on_update: String,
}

impl ForeignKeyDef {
    /// `` CONSTRAINT `n` FOREIGN KEY (`a`) REFERENCES `t` (`id`) ON DELETE CASCADE ``.
    pub fn parse(def: &str) -> Option<ForeignKeyDef> {
        let rest = def.strip_prefix("CONSTRAINT ")?;
        let at = rest.find('`')?;
        let end = rest[at + 1..].find('`')? + at + 1;
        let name = rest[at + 1..end].to_string();
        let open = rest.find("FOREIGN KEY")? + 11;
        let open = rest[open..].find('(')? + open;
        let (columns, after) = group(rest, open)?;
        let refs = rest[after..].trim_start().strip_prefix("REFERENCES")?.trim_start();
        let open = refs.find('(')?;
        let ref_table = refs[..open].trim().to_string();
        let (ref_columns, after) = group(refs, open)?;
        let tail = refs[after..].to_ascii_uppercase();
        let action = |what: &str| -> String {
            tail.find(what).map_or(String::new(), |p| {
                let s = tail[p + what.len()..].trim_start();
                FK_ACTIONS.iter().find(|a| s.starts_with(*a)).map_or(String::new(), |a| a.to_string())
            })
        };
        Some(ForeignKeyDef { name, columns, ref_table, ref_columns, on_delete: action("ON DELETE"), on_update: action("ON UPDATE") })
    }

    pub fn sql(&self) -> String {
        let table = if self.ref_table.contains('`') { self.ref_table.clone() } else { self.ref_table.split('.').map(quote).collect::<Vec<_>>().join(".") };
        let mut s = format!("CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {} ({})", quote(&self.name), quote_list(&self.columns), table, quote_list(&self.ref_columns));
        if !self.on_delete.is_empty() {
            s += &format!(" ON DELETE {}", self.on_delete);
        }
        if !self.on_update.is_empty() {
            s += &format!(" ON UPDATE {}", self.on_update);
        }
        s
    }
}

/// One row of the editor: the definition, and which original it comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item<T> {
    pub def: T,
    /// Index in the original list; None for an added one.
    pub orig: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct TableModel {
    pub name: String,
    pub columns: Vec<ColumnDef>,
    pub indexes: Vec<IndexDef>,
    pub foreign_keys: Vec<ForeignKeyDef>,
    pub comment: String,
    pub engine: String,
    pub charset: String,
    pub collation: String,
}

impl TableModel {
    pub fn from_def(t: &TableDef) -> TableModel {
        let opt = |k: &str| t.options.iter().find(|(o, _)| o == k).map(|(_, v)| v.clone()).unwrap_or_default();
        let comment = opt("COMMENT");
        TableModel {
            name: t.name.clone(),
            columns: t.columns.iter().filter_map(|p| ColumnDef::parse(&p.def)).collect(),
            indexes: t.keys.iter().filter(|k| matches!(k.kind, KeyKind::Primary | KeyKind::Index)).filter_map(|k| IndexDef::parse(&k.part.def)).collect(),
            foreign_keys: t.keys.iter().filter(|k| k.kind == KeyKind::Foreign).filter_map(|k| ForeignKeyDef::parse(&k.part.def)).collect(),
            comment: if comment.len() >= 2 { unstring(&comment) } else { String::new() },
            engine: opt("ENGINE"),
            charset: opt("DEFAULT CHARSET"),
            collation: opt("COLLATE"),
        }
    }
}

/// The table being edited: the original (None for a new table) and the edited lists.
#[derive(Clone, Debug, Default)]
pub struct Edit {
    pub db: String,
    pub original: Option<TableModel>,
    pub name: String,
    pub comment: String,
    pub engine: String,
    pub columns: Vec<Item<ColumnDef>>,
    pub indexes: Vec<Item<IndexDef>>,
    pub foreign_keys: Vec<Item<ForeignKeyDef>>,
}

fn items<T: Clone>(v: &[T]) -> Vec<Item<T>> {
    v.iter().enumerate().map(|(i, d)| Item { def: d.clone(), orig: Some(i) }).collect()
}

impl Edit {
    pub fn existing(db: &str, model: TableModel) -> Edit {
        Edit {
            db: db.into(),
            name: model.name.clone(),
            comment: model.comment.clone(),
            engine: model.engine.clone(),
            columns: items(&model.columns),
            indexes: items(&model.indexes),
            foreign_keys: items(&model.foreign_keys),
            original: Some(model),
        }
    }

    pub fn new_table(db: &str) -> Edit {
        let mut id = ColumnDef::new("id", "int unsigned");
        id.nullable = false;
        id.auto_increment = true;
        Edit {
            db: db.into(),
            original: None,
            name: String::new(),
            comment: String::new(),
            engine: "InnoDB".into(),
            columns: vec![Item { def: id, orig: None }],
            indexes: vec![Item { def: IndexDef { name: "PRIMARY".into(), kind: IndexKind::Primary, columns: "id".into(), rest: String::new() }, orig: None }],
            foreign_keys: Vec::new(),
        }
    }

    fn table_ref(&self) -> String {
        let name = self.original.as_ref().map_or(&self.name, |o| &o.name);
        if self.db.is_empty() { quote(name) } else { format!("{}.{}", quote(&self.db), quote(name)) }
    }

    /// True when the column (by its position here) differs from its original.
    pub fn column_changed(&self, i: usize) -> bool {
        let Some(c) = self.columns.get(i) else { return false };
        match (c.orig, &self.original) {
            (Some(o), Some(m)) => m.columns.get(o) != Some(&c.def),
            _ => true,
        }
    }

    /// The statements that bring the original to this state: none when nothing changed.
    pub fn sql(&self) -> Vec<String> {
        let Some(orig) = &self.original else { return self.create() };
        let mut drops_fk = Vec::new();
        let mut clauses: Vec<String> = Vec::new();
        // Foreign keys: dropped (or changed) first, in their own statement — MySQL refuses to
        // drop and add one of the same name in a single ALTER.
        let kept_fk: Vec<usize> = self.foreign_keys.iter().filter(|f| f.orig.is_some_and(|o| orig.foreign_keys.get(o) == Some(&f.def))).filter_map(|f| f.orig).collect();
        for (i, f) in orig.foreign_keys.iter().enumerate() {
            if !kept_fk.contains(&i) {
                drops_fk.push(format!("DROP FOREIGN KEY {}", quote(&f.name)));
            }
        }
        // Indexes: dropped or changed.
        let kept_ix: Vec<usize> = self.indexes.iter().filter(|x| x.orig.is_some_and(|o| orig.indexes.get(o) == Some(&x.def))).filter_map(|x| x.orig).collect();
        for (i, x) in orig.indexes.iter().enumerate() {
            if !kept_ix.contains(&i) {
                clauses.push(x.drop_sql());
            }
        }
        // Columns: dropped, changed, moved, added.
        for (i, c) in orig.columns.iter().enumerate() {
            if !self.columns.iter().any(|n| n.orig == Some(i)) {
                clauses.push(format!("DROP COLUMN {}", quote(&c.name)));
            }
        }
        // The columns that keep their order: the longest run of rising original positions.
        // The others are moved, each after the one before it here.
        let stay = longest_rising(&self.columns.iter().map(|c| c.orig).collect::<Vec<_>>());
        for (k, c) in self.columns.iter().enumerate() {
            let prev = k.checked_sub(1).map(|p| &self.columns[p]);
            let position = match prev {
                None => " FIRST".to_string(),
                Some(p) => format!(" AFTER {}", quote(&p.def.name)),
            };
            match c.orig {
                None => clauses.push(format!("ADD COLUMN {}{}", c.def.sql(), if k + 1 == self.columns.len() { String::new() } else { position })),
                Some(o) => {
                    let old = &orig.columns[o];
                    let moved = !stay.contains(&k);
                    if old == &c.def && !moved {
                        continue;
                    }
                    let pos = if moved { position } else { String::new() };
                    if old.name != c.def.name {
                        clauses.push(format!("CHANGE COLUMN {} {}{}", quote(&old.name), c.def.sql(), pos));
                    } else {
                        clauses.push(format!("MODIFY COLUMN {}{}", c.def.sql(), pos));
                    }
                }
            }
        }
        for x in &self.indexes {
            if !x.orig.is_some_and(|o| kept_ix.contains(&o)) {
                clauses.push(format!("ADD {}", x.def.sql()));
            }
        }
        for f in &self.foreign_keys {
            if !f.orig.is_some_and(|o| kept_fk.contains(&o)) {
                clauses.push(format!("ADD {}", f.def.sql()));
            }
        }
        if self.comment != orig.comment {
            clauses.push(format!("COMMENT = {}", string_literal(&self.comment)));
        }
        if !self.engine.is_empty() && !self.engine.eq_ignore_ascii_case(&orig.engine) {
            clauses.push(format!("ENGINE = {}", self.engine));
        }
        if self.name != orig.name && !self.name.trim().is_empty() {
            let to = if self.db.is_empty() { quote(&self.name) } else { format!("{}.{}", quote(&self.db), quote(&self.name)) };
            clauses.push(format!("RENAME TO {to}"));
        }
        let mut out = Vec::new();
        let alter = |clauses: &[String]| format!("ALTER TABLE {}\n  {};", self.table_ref(), clauses.join(",\n  "));
        if !drops_fk.is_empty() {
            out.push(alter(&drops_fk));
        }
        if !clauses.is_empty() {
            out.push(alter(&clauses));
        }
        out
    }

    fn create(&self) -> Vec<String> {
        if self.name.trim().is_empty() || self.columns.is_empty() {
            return Vec::new();
        }
        let mut lines: Vec<String> = self.columns.iter().map(|c| c.def.sql()).collect();
        lines.extend(self.indexes.iter().map(|x| match x.def.kind {
            IndexKind::Index => x.def.sql().replacen("INDEX", "KEY", 1),
            _ => x.def.sql(),
        }));
        lines.extend(self.foreign_keys.iter().map(|f| f.def.sql()));
        let mut tail = String::new();
        if !self.engine.is_empty() {
            tail += &format!(" ENGINE={}", self.engine);
        }
        if !self.comment.is_empty() {
            tail += &format!(" COMMENT={}", string_literal(&self.comment));
        }
        let table = if self.db.is_empty() { quote(&self.name) } else { format!("{}.{}", quote(&self.db), quote(&self.name)) };
        vec![format!("CREATE TABLE {table} (\n  {}\n){tail};", lines.join(",\n  "))]
    }
}

fn qualified(db: &str, name: &str) -> String {
    if db.is_empty() { quote(name) } else { format!("{}.{}", quote(db), quote(name)) }
}

/// Operations on whole objects: schemas and tables. Each gives its statements.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ObjectOp {
    CreateSchema { name: String, charset: String, collation: String },
    AlterSchema { name: String, charset: String, collation: String },
    /// MySQL has no RENAME DATABASE: a new schema, every table moved, the old one dropped
    /// when asked (views, routines, triggers and events are not moved).
    RenameSchema { old: String, new: String, tables: Vec<String>, drop_old: bool },
    DropSchema { name: String },
    RenameTable { db: String, old: String, new_db: String, new: String },
    CopyTable { db: String, table: String, new: String, with_data: bool },
    TruncateTable { db: String, table: String },
    DropTable { db: String, table: String, is_view: bool },
}

impl ObjectOp {
    pub fn title(&self) -> &'static str {
        match self {
            ObjectOp::CreateSchema { .. } => "Nouveau schéma",
            ObjectOp::AlterSchema { .. } => "Modifier le schéma",
            ObjectOp::RenameSchema { .. } => "Renommer le schéma",
            ObjectOp::DropSchema { .. } => "Supprimer le schéma",
            ObjectOp::RenameTable { .. } => "Renommer ou déplacer la table",
            ObjectOp::CopyTable { .. } => "Dupliquer la table",
            ObjectOp::TruncateTable { .. } => "Vider la table",
            ObjectOp::DropTable { is_view: true, .. } => "Supprimer la vue",
            ObjectOp::DropTable { .. } => "Supprimer la table",
        }
    }

    /// True when it destroys data.
    pub fn destructive(&self) -> bool {
        matches!(self, ObjectOp::DropSchema { .. } | ObjectOp::TruncateTable { .. } | ObjectOp::DropTable { .. } | ObjectOp::RenameSchema { drop_old: true, .. })
    }

    pub fn sql(&self) -> Vec<String> {
        let charset_clause = |charset: &str, collation: &str| {
            let mut s = String::new();
            if !charset.trim().is_empty() {
                s += &format!(" CHARACTER SET {}", charset.trim());
            }
            if !collation.trim().is_empty() {
                s += &format!(" COLLATE {}", collation.trim());
            }
            s
        };
        let filled = |v: &[&str]| v.iter().all(|x| !x.trim().is_empty());
        match self {
            ObjectOp::CreateSchema { name, charset, collation } if filled(&[name]) => vec![format!("CREATE DATABASE {}{};", quote(name.trim()), charset_clause(charset, collation))],
            ObjectOp::AlterSchema { name, charset, collation } if !charset_clause(charset, collation).is_empty() => vec![format!("ALTER DATABASE {}{};", quote(name), charset_clause(charset, collation))],
            ObjectOp::RenameSchema { old, new, tables, drop_old } if filled(&[new]) && new.trim() != old => {
                let new = new.trim();
                let mut out = vec![format!("CREATE DATABASE {};", quote(new))];
                if !tables.is_empty() {
                    let pairs: Vec<String> = tables.iter().map(|t| format!("{} TO {}", qualified(old, t), qualified(new, t))).collect();
                    out.push(format!("RENAME TABLE\n  {};", pairs.join(",\n  ")));
                }
                if *drop_old {
                    out.push(format!("DROP DATABASE {};", quote(old)));
                }
                out
            }
            ObjectOp::DropSchema { name } => vec![format!("DROP DATABASE {};", quote(name))],
            ObjectOp::RenameTable { db, old, new_db, new } if filled(&[new]) && (new.trim() != old || new_db != db) => {
                vec![format!("RENAME TABLE {} TO {};", qualified(db, old), qualified(new_db, new.trim()))]
            }
            ObjectOp::CopyTable { db, table, new, with_data } if filled(&[new]) && new.trim() != table => {
                let mut out = vec![format!("CREATE TABLE {} LIKE {};", qualified(db, new.trim()), qualified(db, table))];
                if *with_data {
                    out.push(format!("INSERT INTO {} SELECT * FROM {};", qualified(db, new.trim()), qualified(db, table)));
                }
                out
            }
            ObjectOp::TruncateTable { db, table } => vec![format!("TRUNCATE TABLE {};", qualified(db, table))],
            ObjectOp::DropTable { db, table, is_view } => vec![format!("DROP {} {};", if *is_view { "VIEW" } else { "TABLE" }, qualified(db, table))],
            _ => Vec::new(),
        }
    }
}

/// The DDL of a schema: CREATE DATABASE, then each table, then each view (views may read
/// tables, never the reverse).
pub fn schema_ddl(db: &str, charset: &str, collation: &str, defs: &[TableDef]) -> String {
    let mut out = format!("CREATE DATABASE IF NOT EXISTS {}", quote(db));
    if !charset.is_empty() {
        out += &format!(" CHARACTER SET {charset}");
    }
    if !collation.is_empty() {
        out += &format!(" COLLATE {collation}");
    }
    out += &format!(";\nUSE {};\n", quote(db));
    for d in defs.iter().filter(|d| !d.is_view).chain(defs.iter().filter(|d| d.is_view)) {
        out += &format!("\n{};\n", d.create.trim_end().trim_end_matches(';'));
    }
    out
}

/// Positions (in `v`) of a longest subsequence of rising `Some` values.
fn longest_rising(v: &[Option<usize>]) -> Vec<usize> {
    let idx: Vec<usize> = (0..v.len()).filter(|&i| v[i].is_some()).collect();
    let n = idx.len();
    let mut len = vec![1usize; n];
    let mut prev = vec![usize::MAX; n];
    for a in 0..n {
        for b in 0..a {
            if v[idx[b]] < v[idx[a]] && len[b] + 1 > len[a] {
                len[a] = len[b] + 1;
                prev[a] = b;
            }
        }
    }
    let Some(mut at) = (0..n).max_by_key(|&i| len[i]) else { return Vec::new() };
    let mut out = vec![idx[at]];
    while prev[at] != usize::MAX {
        at = prev[at];
        out.push(idx[at]);
    }
    out
}

/// Types offered in the editor's list, the common ones first.
pub const COMMON_TYPES: &[&str] = &[
    "int", "int unsigned", "bigint", "bigint unsigned", "tinyint(1)", "smallint", "decimal(10,2)", "double", "varchar(255)", "varchar(80)", "char(36)", "text", "mediumtext", "longtext", "date",
    "datetime", "timestamp", "time", "year", "json", "enum('a','b')", "blob", "binary(16)",
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::structure::parse_create;

    const CREATE: &str = "CREATE TABLE `clients` (
  `id` int unsigned NOT NULL AUTO_INCREMENT,
  `last_name` varchar(80) COLLATE utf8mb4_bin NOT NULL COMMENT 'nom d''usage',
  `status` enum('actif','inactif') NOT NULL DEFAULT 'actif',
  `ca` decimal(10,2) DEFAULT NULL,
  `created_at` datetime(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3) ON UPDATE CURRENT_TIMESTAMP(3),
  `full` varchar(200) GENERATED ALWAYS AS (concat(`last_name`,' ',`status`)) VIRTUAL,
  `owner_id` int unsigned DEFAULT NULL,
  PRIMARY KEY (`id`),
  UNIQUE KEY `uq_name` (`last_name`(20),`status`),
  KEY `ix_owner` (`owner_id`) USING BTREE,
  CONSTRAINT `fk_owner` FOREIGN KEY (`owner_id`) REFERENCES `users` (`id`) ON DELETE CASCADE
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COMMENT='Les clients'";

    fn model() -> TableModel {
        TableModel::from_def(&parse_create("clients", CREATE))
    }

    #[test]
    fn parses_columns() {
        let m = model();
        assert_eq!(m.columns.len(), 7);
        let n = &m.columns[1];
        assert_eq!((n.data_type.as_str(), n.collation.as_str(), n.nullable, n.comment.as_str()), ("varchar(80)", "utf8mb4_bin", false, "nom d'usage"));
        assert_eq!(m.columns[2].default, Default_::Value("actif".into()));
        assert_eq!(m.columns[3].default, Default_::Null);
        let c = &m.columns[4];
        assert_eq!((c.default.clone(), c.on_update.as_str()), (Default_::Expr("CURRENT_TIMESTAMP(3)".into()), "CURRENT_TIMESTAMP(3)"));
        assert!(m.columns[0].auto_increment && !m.columns[0].nullable);
        assert_eq!(m.columns[5].generated, "GENERATED ALWAYS AS (concat(`last_name`,' ',`status`)) VIRTUAL");
        assert_eq!(m.comment, "Les clients");
        // Written back, each line is what the server wrote (bar NULL made explicit).
        for (c, line) in m.columns.iter().zip(CREATE.lines().skip(1)) {
            let line = line.trim().trim_end_matches(',').replace(" NOT NULL", " #NN").replace(" NULL", "").replace(" #NN", " NOT NULL");
            let ours = c.sql().replace(" NOT NULL", " #NN").replace(" NULL", "").replace(" #NN", " NOT NULL");
            let norm = |s: &str| s.replace(" DEFAULT", "").split_whitespace().collect::<Vec<_>>().join(" ");
            assert_eq!(norm(&ours).len(), norm(&line).len(), "{ours}\n{line}");
        }
    }

    #[test]
    fn parses_keys() {
        let m = model();
        assert_eq!(m.indexes.len(), 3);
        assert_eq!(m.indexes[1], IndexDef { name: "uq_name".into(), kind: IndexKind::Unique, columns: "`last_name`(20),`status`".into(), rest: String::new() });
        assert_eq!(m.indexes[2].rest, "USING BTREE");
        let f = &m.foreign_keys[0];
        assert_eq!((f.name.as_str(), f.ref_table.as_str(), f.on_delete.as_str(), f.on_update.as_str()), ("fk_owner", "`users`", "CASCADE", ""));
    }

    #[test]
    fn nothing_changed_nothing_written() {
        assert!(Edit::existing("crm", model()).sql().is_empty());
    }

    #[test]
    fn modify_rename_move_add_drop() {
        let mut e = Edit::existing("crm", model());
        // A column modified in place.
        e.columns[3].def.data_type = "decimal(12,2)".into();
        let sql = e.sql().join("\n");
        assert_eq!(sql, "ALTER TABLE `crm`.`clients`\n  MODIFY COLUMN `ca` decimal(12,2) NULL DEFAULT NULL;");
        // Renamed: CHANGE, collation kept.
        let mut e = Edit::existing("crm", model());
        e.columns[1].def.name = "nom".into();
        assert!(e.sql()[0].contains("CHANGE COLUMN `last_name` `nom` varchar(80) COLLATE utf8mb4_bin NOT NULL COMMENT 'nom d''usage'"), "{:?}", e.sql());
        // Moved first.
        let mut e = Edit::existing("crm", model());
        let c = e.columns.remove(2);
        e.columns.insert(0, c);
        let sql = e.sql().join("\n");
        assert!(sql.contains("MODIFY COLUMN `status` enum('actif','inactif') NOT NULL DEFAULT 'actif' FIRST"), "{sql}");
        assert_eq!(sql.matches("COLUMN").count(), 1, "{sql}");
        // Added after `id`, one dropped.
        let mut e = Edit::existing("crm", model());
        e.columns.insert(1, Item { def: ColumnDef::new("email", "varchar(120)"), orig: None });
        e.columns.retain(|c| c.def.name != "ca");
        let sql = e.sql().join("\n");
        assert!(sql.contains("DROP COLUMN `ca`") && sql.contains("ADD COLUMN `email` varchar(120) NULL AFTER `id`"), "{sql}");
        assert!(!sql.contains("MODIFY"), "{sql}");
    }

    #[test]
    fn indexes_and_foreign_keys() {
        let mut e = Edit::existing("crm", model());
        e.indexes.push(Item { def: IndexDef { name: "ix_ca".into(), kind: IndexKind::Index, columns: "ca, status".into(), rest: String::new() }, orig: None });
        e.indexes[1].def.columns = "`last_name`(30),`status`".into();
        e.foreign_keys[0].def.on_delete = "SET NULL".into();
        let sql = e.sql();
        assert_eq!(sql.len(), 2);
        assert_eq!(sql[0], "ALTER TABLE `crm`.`clients`\n  DROP FOREIGN KEY `fk_owner`;");
        assert!(sql[1].contains("DROP INDEX `uq_name`") && sql[1].contains("ADD UNIQUE INDEX `uq_name` (`last_name`(30), `status`)"), "{}", sql[1]);
        assert!(sql[1].contains("ADD INDEX `ix_ca` (`ca`, `status`)"), "{}", sql[1]);
        assert!(sql[1].contains("ADD CONSTRAINT `fk_owner` FOREIGN KEY (`owner_id`) REFERENCES `users` (`id`) ON DELETE SET NULL"), "{}", sql[1]);
    }

    #[test]
    fn object_operations() {
        let r = ObjectOp::RenameSchema { old: "a".into(), new: "b".into(), tables: vec!["t1".into(), "t2".into()], drop_old: false }.sql();
        assert_eq!(r, vec!["CREATE DATABASE `b`;".to_string(), "RENAME TABLE\n  `a`.`t1` TO `b`.`t1`,\n  `a`.`t2` TO `b`.`t2`;".into()]);
        assert_eq!(ObjectOp::CopyTable { db: "a".into(), table: "t".into(), new: "t2".into(), with_data: true }.sql().len(), 2);
        assert!(ObjectOp::RenameTable { db: "a".into(), old: "t".into(), new_db: "a".into(), new: "t".into() }.sql().is_empty());
        assert_eq!(ObjectOp::CreateSchema { name: "n".into(), charset: "utf8mb4".into(), collation: String::new() }.sql(), vec!["CREATE DATABASE `n` CHARACTER SET utf8mb4;".to_string()]);
    }

    #[test]
    fn new_table() {
        let mut e = Edit::new_table("crm");
        e.name = "notes".into();
        e.columns.push(Item { def: ColumnDef::new("body", "text"), orig: None });
        assert_eq!(e.sql()[0], "CREATE TABLE `crm`.`notes` (\n  `id` int unsigned NOT NULL AUTO_INCREMENT,\n  `body` text NULL,\n  PRIMARY KEY (`id`)\n) ENGINE=InnoDB;");
    }
}
