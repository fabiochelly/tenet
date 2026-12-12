//! `INSERT … (a, b, c) VALUES (1, 2, 3), (4, 5, 6)`: which column a value goes to, and the
//! other way round, so the editor can light both ends of the pair under the cursor.

use super::lexer::{Kind, Token, significant, unquote};
use std::ops::Range;

/// The pair under the cursor, in byte offsets of the text given.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pair {
    /// Position in the column list (0-based).
    pub index: usize,
    /// The column, when the statement names its columns.
    pub column: Option<Range<usize>>,
    /// The values at that position: every row when the cursor is on the column, the one
    /// under the cursor otherwise.
    pub values: Vec<Range<usize>>,
    /// The table, as written (unquoted), for a lookup of its columns when none are listed.
    pub table: Option<String>,
    /// Its database, when written `db.table`.
    pub schema: Option<String>,
    /// Rows whose number of values differs from the number of columns: (row range, count).
    pub mismatched: Vec<(Range<usize>, usize)>,
    /// Number of columns listed (0 when none are).
    pub columns: usize,
}

/// Items of a parenthesised list: the token span of each comma-separated item at depth 1.
/// `open` is the index of `(`; returns the items and the index of the matching `)`.
fn items(src: &str, toks: &[Token], open: usize) -> (Vec<Range<usize>>, usize) {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut first: Option<usize> = None;
    let mut last = open;
    let mut i = open;
    while i < toks.len() {
        let t = &toks[i];
        let s = t.text(src);
        if t.kind == Kind::Punct && s == ";" {
            break; // The statement ends: an unclosed list stops here.
        }
        if t.kind == Kind::Punct && s == "(" {
            depth += 1;
            if depth > 1 && first.is_none() {
                first = Some(i);
            }
            if depth > 1 {
                last = i;
            }
        } else if t.kind == Kind::Punct && s == ")" {
            depth -= 1;
            if depth == 0 {
                if let Some(f) = first {
                    out.push(toks[f].start..toks[last].end);
                }
                return (out, i);
            }
            last = i;
        } else if depth == 1 && t.kind == Kind::Punct && s == "," {
            if let Some(f) = first.take() {
                out.push(toks[f].start..toks[last].end);
            } else {
                out.push(t.start..t.start);
            }
        } else if depth >= 1 {
            if first.is_none() {
                first = Some(i);
            }
            last = i;
        }
        i += 1;
    }
    if let Some(f) = first {
        out.push(toks[f].start..toks[last].end);
    }
    (out, toks.len())
}

fn word(src: &str, t: &Token, w: &str) -> bool {
    t.is_word() && t.text(src).eq_ignore_ascii_case(w)
}

fn inside(r: &Range<usize>, cursor: usize) -> bool {
    r.start <= cursor && cursor <= r.end
}

/// An INSERT or REPLACE … VALUES, cut into its parts (byte offsets of the text given).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Insert {
    pub table: Option<String>,
    /// The database written before the table (`db.table`), if any.
    pub schema: Option<String>,
    /// The listed columns, as written (empty when none are listed).
    pub columns: Vec<Range<usize>>,
    /// Each row: its parentheses, and its values.
    pub rows: Vec<(Range<usize>, Vec<Range<usize>>)>,
}

/// `src` as an INSERT/REPLACE … VALUES, or None.
pub fn parse(src: &str) -> Option<Insert> {
    let toks = significant(src);
    let start = toks.iter().position(|t| word(src, t, "INSERT") || word(src, t, "REPLACE"))?;
    // The table: the first name after INTO (or after INSERT/REPLACE and its modifiers).
    let mut i = start + 1;
    while i < toks.len() && ["LOW_PRIORITY", "DELAYED", "HIGH_PRIORITY", "IGNORE", "INTO"].iter().any(|w| word(src, &toks[i], w)) {
        i += 1;
    }
    let mut table = None;
    let mut schema = None;
    while i < toks.len() && matches!(toks[i].kind, Kind::Ident | Kind::QuotedIdent | Kind::Keyword | Kind::Type | Kind::Function) && !word(src, &toks[i], "VALUES") && !word(src, &toks[i], "VALUE") && !word(src, &toks[i], "SET") && !word(src, &toks[i], "SELECT") {
        schema = table.take();
        table = Some(unquote(toks[i].text(src)).into_owned());
        i += 1;
        if i < toks.len() && toks[i].kind == Kind::Punct && toks[i].text(src) == "." {
            i += 1;
        } else {
            break;
        }
    }
    let mut columns: Vec<Range<usize>> = Vec::new();
    if i < toks.len() && toks[i].kind == Kind::Punct && toks[i].text(src) == "(" {
        let (cols, close) = items(src, &toks, i);
        columns = cols;
        i = close + 1;
    }
    if i >= toks.len() || !(word(src, &toks[i], "VALUES") || word(src, &toks[i], "VALUE")) {
        return None;
    }
    i += 1;
    let mut rows: Vec<(Range<usize>, Vec<Range<usize>>)> = Vec::new();
    while i < toks.len() && toks[i].kind == Kind::Punct && toks[i].text(src) == "(" {
        let (vals, close) = items(src, &toks, i);
        let end = toks.get(close).map_or(src.len(), |t| t.end);
        rows.push((toks[i].start..end, vals));
        i = close + 1;
        if i < toks.len() && toks[i].kind == Kind::Punct && toks[i].text(src) == "," {
            i += 1;
        } else {
            break;
        }
    }
    Some(Insert { table, schema, columns, rows })
}

/// The column/value pair under `cursor` in the INSERT or REPLACE statement `src`.
pub fn pair_at(src: &str, cursor: usize) -> Option<Pair> {
    let Insert { table, schema, columns, rows } = parse(src)?;
    let mismatched: Vec<(Range<usize>, usize)> = if columns.is_empty() {
        Vec::new()
    } else {
        rows.iter().filter(|(_, v)| v.len() != columns.len()).map(|(r, v)| (r.clone(), v.len())).collect()
    };
    let base = Pair { index: 0, column: None, values: Vec::new(), table, schema, mismatched, columns: columns.len() };
    if let Some(k) = columns.iter().position(|c| inside(c, cursor)) {
        let values = rows.iter().filter_map(|(_, v)| v.get(k).cloned()).filter(|r| !r.is_empty()).collect();
        return Some(Pair { index: k, column: Some(columns[k].clone()), values, ..base });
    }
    for (_, vals) in &rows {
        if let Some(k) = vals.iter().position(|v| !v.is_empty() && inside(v, cursor)) {
            return Some(Pair { index: k, column: columns.get(k).cloned(), values: vec![vals[k].clone()], ..base });
        }
    }
    None
}

/// Why `value` (SQL as written) looks wrong for a column of `column_type` (as the server
/// writes it: `int(11) unsigned`, `enum('a','b')`…): a hint of values shifted by one column.
/// Expressions and functions are given the benefit of the doubt.
pub fn suspicious(value: &str, column_type: &str, nullable: bool, key: &str) -> Option<String> {
    let v = value.trim();
    let ty = column_type.trim().to_ascii_lowercase();
    let base = ty.split(['(', ' ']).next().unwrap_or("");
    let upper = v.to_ascii_uppercase();
    if upper == "NULL" {
        let auto = key == "PRI" && base.contains("int");
        return (!nullable && !auto).then(|| "NULL dans une colonne NOT NULL".to_string());
    }
    if upper == "DEFAULT" || v.starts_with('@') || v.starts_with('?') || v.starts_with(':') {
        return None;
    }
    let string = if (v.starts_with('\'') && v.ends_with('\'') || v.starts_with('"') && v.ends_with('"')) && v.len() >= 2 {
        Some(string_value(v))
    } else {
        None
    };
    let number = v.trim_start_matches(['-', '+']).parse::<f64>().is_ok();
    let is_numeric_text = |t: &str| t.trim().parse::<f64>().is_ok();
    let kind = match base {
        "tinyint" | "smallint" | "mediumint" | "int" | "integer" | "bigint" | "decimal" | "dec" | "numeric" | "float" | "double" | "real" | "bit" | "year" | "bool" | "boolean" => "nombre",
        "date" | "datetime" | "timestamp" | "time" => "date",
        "enum" | "set" => "liste",
        "json" => "json",
        "char" | "varchar" | "binary" | "varbinary" => "texte court",
        "tinytext" | "text" | "mediumtext" | "longtext" => "texte",
        _ => "",
    };
    // Booleans and dates written as keywords or functions: fine.
    if matches!(upper.as_str(), "TRUE" | "FALSE") {
        return (kind == "date" || kind == "liste").then(|| format!("booléen dans une colonne {column_type}"));
    }
    if string.is_none() && !number {
        return None; // NOW(), CONCAT(…), a column, an expression.
    }
    match kind {
        "nombre" => match &string {
            Some(t) if !is_numeric_text(t) => Some(format!("texte « {} » dans une colonne {column_type}", short(t))),
            _ => None,
        },
        "date" => match &string {
            Some(t) if !looks_like_date(t, base) => Some(format!("« {} » ne ressemble pas à une valeur {base}", short(t))),
            None if number && !(base == "time" || matches!(v.len(), 8 | 14)) => Some(format!("nombre {v} dans une colonne {base}")),
            _ => None,
        },
        "liste" => {
            let allowed: Vec<String> = ty.find('(').and_then(|a| column_type.trim().get(a + 1..column_type.trim().len().saturating_sub(1))).map(parse_list).unwrap_or_default();
            let given = string.clone().unwrap_or_else(|| v.to_string());
            let parts: Vec<&str> = if base == "set" { given.split(',').filter(|p| !p.is_empty()).collect() } else { vec![given.as_str()] };
            let bad = parts.iter().find(|p| !allowed.iter().any(|a| a.eq_ignore_ascii_case(p)));
            match bad {
                Some(p) if !(string.is_none() && base == "enum") => Some(format!("« {} » hors de {column_type}", short(p))),
                _ => None,
            }
        }
        "json" => match &string {
            Some(t) => {
                let t = t.trim_start();
                (!(t.starts_with('{') || t.starts_with('[') || t.starts_with('"') || t == "null" || t == "true" || t == "false" || is_numeric_text(t))).then(|| format!("« {} » n'est pas du JSON", short(t)))
            }
            None => None,
        },
        // A bare number in a text column: MySQL converts it, but it is often a shifted value.
        "texte" if string.is_none() && number => Some(format!("nombre {v} dans une colonne {base}")),
        "texte court" if string.is_none() && number => Some(format!("nombre {v} dans une colonne {column_type}")),
        "texte court" => {
            let max = ty.find('(').and_then(|a| ty[a + 1..].split(')').next()).and_then(|n| n.trim().parse::<usize>().ok());
            let len = string.as_ref().map_or(v.len(), |t| t.chars().count());
            match max {
                Some(m) if len > m => Some(format!("{len} caractères pour {column_type}")),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The text of a `'…'` or `"…"` literal: quotes doubled or backslashed unescaped.
fn string_value(v: &str) -> String {
    let q = v.chars().next().unwrap_or('\'');
    let inner = &v[1..v.len() - 1];
    let mut out = String::with_capacity(inner.len());
    let mut it = inner.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('0') => out.push('\0'),
                Some(o) => out.push(o),
                None => {}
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

fn short(t: &str) -> String {
    if t.chars().count() > 24 { format!("{}…", t.chars().take(24).collect::<String>()) } else { t.to_string() }
}

/// `'a','b''c'` → [a, b'c].
fn parse_list(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\'' {
            let mut cur = String::new();
            i += 1;
            while i < b.len() {
                if b[i] == b'\'' {
                    if b.get(i + 1) == Some(&b'\'') {
                        cur.push('\'');
                        i += 2;
                        continue;
                    }
                    break;
                }
                let ch = s[i..].chars().next().unwrap();
                cur.push(ch);
                i += ch.len_utf8();
            }
            out.push(cur);
        }
        i += 1;
    }
    out
}

/// A date, datetime or time as MySQL reads them: digits with any punctuation between.
fn looks_like_date(t: &str, base: &str) -> bool {
    let t = t.trim();
    if t.is_empty() {
        return false;
    }
    if t.chars().any(|c| c.is_alphabetic() && c != 'T' && c != 'Z') {
        return false;
    }
    let groups = t.split(|c: char| !c.is_ascii_digit()).filter(|g| !g.is_empty()).count();
    let digits = t.chars().filter(char::is_ascii_digit).count();
    match base {
        "time" => groups >= 1 && digits >= 2,
        "date" => (groups == 3 && digits >= 6) || (groups == 1 && digits == 8),
        _ => (groups >= 3 && digits >= 6) || (groups == 1 && (digits == 8 || digits == 14)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(sql: &str, needle: &str) -> Pair {
        pair_at(sql, sql.find(needle).unwrap() + 1).unwrap()
    }

    #[test]
    fn value_to_column() {
        let sql = "INSERT INTO clients (id, nom, ville) VALUES (1, 'Durand', 'Lyon')";
        let p = at(sql, "'Durand'");
        assert_eq!(p.index, 1);
        assert_eq!(&sql[p.column.unwrap()], "nom");
        assert_eq!(&sql[p.values[0].clone()], "'Durand'");
        assert_eq!(p.table.as_deref(), Some("clients"));
    }

    #[test]
    fn column_to_every_row() {
        let sql = "insert into t (a, `b c`) values (1, NOW()), (2, CONCAT('x', 'y'))";
        let p = at(sql, "`b c`");
        assert_eq!(p.index, 1);
        let v: Vec<&str> = p.values.iter().map(|r| &sql[r.clone()]).collect();
        assert_eq!(v, ["NOW()", "CONCAT('x', 'y')"]);
    }

    #[test]
    fn nested_commas_and_strings() {
        let sql = "INSERT INTO t (a, b, c) VALUES (IF(x, 1, 2), 'a, b', -3.5)";
        let p = at(sql, "-3.5");
        assert_eq!(p.index, 2);
        assert_eq!(&sql[p.column.unwrap()], "c");
        let p = at(sql, "'a, b'");
        assert_eq!(p.index, 1);
    }

    #[test]
    fn without_column_list() {
        let sql = "REPLACE INTO db.t VALUES (1, 2, 3)";
        let p = at(sql, "3)");
        assert_eq!(p.index, 2);
        assert!(p.column.is_none());
        assert_eq!(p.table.as_deref(), Some("t"));
        assert_eq!(p.columns, 0);
    }

    #[test]
    fn mismatch_reported() {
        let sql = "INSERT INTO t (a, b) VALUES (1, 2), (3)";
        let p = at(sql, "2)");
        assert_eq!(p.mismatched.len(), 1);
        assert_eq!(p.mismatched[0].1, 1);
    }

    #[test]
    fn unicode_and_outside() {
        let sql = "INSERT INTO t (prénom, âge) VALUES ('Éloïse', 33)";
        let p = at(sql, "33");
        assert_eq!(&sql[p.column.unwrap()], "âge");
        assert!(pair_at(sql, 2).is_none());
        assert!(pair_at("SELECT 1, 2", 8).is_none());
    }

    #[test]
    fn suspicious_values() {
        assert!(suspicious("'Lyon'", "int(11)", true, "").is_some());
        assert!(suspicious("'42'", "int(11)", true, "").is_none());
        assert!(suspicious("NULL", "varchar(20)", false, "").is_some());
        assert!(suspicious("NULL", "int(11)", false, "PRI").is_none());
        assert!(suspicious("'Durand'", "date", true, "").is_some());
        assert!(suspicious("'2025-01-31'", "date", true, "").is_none());
        assert!(suspicious("'2025-01-31 10:00:00'", "datetime", true, "").is_none());
        assert!(suspicious("33", "datetime", true, "").is_some());
        assert!(suspicious("NOW()", "datetime", true, "").is_none());
        assert!(suspicious("'b'", "enum('a','b')", true, "").is_none());
        assert!(suspicious("'z'", "enum('a','b')", true, "").is_some());
        assert!(suspicious("'abcdef'", "varchar(3)", true, "").is_some());
        assert!(suspicious("'Éloïse'", "varchar(6)", true, "").is_none());
        assert!(suspicious("'x'", "json", true, "").is_some());
        assert!(suspicious("'{\"a\":1}'", "json", true, "").is_none());
        assert!(suspicious("33", "varchar(50)", true, "").is_some());
        assert!(suspicious("'12'", "varchar(50)", true, "").is_none());
    }

    #[test]
    fn unfinished_statement() {
        let sql = "INSERT INTO t (a, b) VALUES (1, ";
        let p = at(sql, "1,");
        assert_eq!(p.index, 0);
    }
}
