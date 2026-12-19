//! Mistakes visible without a server: unbalanced parentheses, unclosed strings, an INSERT
//! whose rows do not match its columns, an UPDATE or DELETE without WHERE.

use super::insert_pairs;
use super::lexer::{Kind, scan};
use std::ops::Range;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diag {
    /// Byte offsets in the whole text.
    pub range: Range<usize>,
    pub message: String,
    /// An error (the server will refuse it) rather than a warning.
    pub error: bool,
}

/// Checks each statement of `text` (ranges as the editor splits them).
pub fn check(text: &str, statements: &[Range<usize>]) -> Vec<Diag> {
    let mut out = Vec::new();
    for r in statements {
        let src = &text[r.clone()];
        let at = |x: Range<usize>| x.start + r.start..x.end + r.start;
        let mut open: Vec<Range<usize>> = Vec::new();
        let mut words: Vec<String> = Vec::new();
        // Pour « UPDATE / DELETE sans WHERE » : le premier mot, et ce qui limite les lignes
        // touchées où qu'il soit dans l'instruction (WHERE, LIMIT, jointure interne).
        let mut first_word: Option<Range<usize>> = None;
        let (mut limited, mut prev) = (false, String::new());
        scan(src, |t| {
            if matches!(t.kind, Kind::Keyword | Kind::Ident | Kind::Function) {
                let w = src[t.start..t.end].to_ascii_uppercase();
                first_word.get_or_insert(t.start..t.end);
                // `UPDATE a JOIN b ON …` ne touche que les lignes jointes ; pas `LEFT JOIN`.
                limited |= matches!(w.as_str(), "WHERE" | "LIMIT")
                    || (w == "JOIN" && !matches!(prev.as_str(), "LEFT" | "RIGHT" | "OUTER" | "FULL" | "CROSS" | "NATURAL"));
                prev = w;
            }
            let s = &src[t.start..t.end];
            match t.kind {
                Kind::Punct if s == "(" => open.push(t.start..t.end),
                Kind::Punct if s == ")" => {
                    if open.pop().is_none() {
                        out.push(Diag { range: at(t.start..t.end), message: "parenthèse fermante en trop".into(), error: true });
                    }
                }
                Kind::String | Kind::QuotedIdent => {
                    let q = s.as_bytes()[0];
                    let closed = s.len() >= 2 && s.as_bytes()[s.len() - 1] == q && !(q != b'`' && s[..s.len() - 1].ends_with('\\') && !s[..s.len() - 1].ends_with("\\\\"));
                    if !closed {
                        let line_end = s.find('\n').unwrap_or(s.len());
                        let what = if q == b'`' { "nom entre backquotes non fermé" } else { "chaîne non fermée" };
                        out.push(Diag { range: at(t.start..t.start + line_end.max(1)), message: what.into(), error: true });
                    }
                }
                Kind::Comment if s.starts_with("/*") && !(s.len() >= 4 && s.ends_with("*/")) => {
                    out.push(Diag { range: at(t.start..t.start + 2), message: "commentaire /* jamais fermé".into(), error: true });
                }
                Kind::Keyword | Kind::Ident | Kind::Function if words.len() < 64 => words.push(s.to_ascii_uppercase()),
                _ => {}
            }
        });
        for o in open {
            out.push(Diag { range: at(o), message: "parenthèse ouverte jamais fermée".into(), error: true });
        }
        // Nothing simpler found: the full grammar, for the statements it knows well.
        if !out.iter().any(|d| d.error && d.range.start >= r.start && d.range.end <= r.end)
            && src.len() <= GRAMMAR_MAX
            && let Some(d) = grammar(src)
        {
            out.push(Diag { range: at(d.range), message: d.message, error: true });
        }
        // INSERT: rows of the wrong length.
        if let Some(ins) = insert_pairs::parse(src)
            && !ins.columns.is_empty()
        {
            for (row, vals) in &ins.rows {
                if vals.len() != ins.columns.len() {
                    out.push(Diag { range: at(row.clone()), message: format!("{} valeur(s) pour {} colonne(s)", vals.len(), ins.columns.len()), error: true });
                }
            }
        }
        // UPDATE / DELETE without WHERE: every row. An inner join (`UPDATE a JOIN b ON …`)
        // filters the rows as a WHERE would; an outer one (LEFT, RIGHT) does not.
        let first = words.first().map(String::as_str);
        if matches!(first, Some("UPDATE" | "DELETE")) && !limited
            && let Some(w) = first_word
        {
            out.push(Diag { range: at(w), message: format!("{} sans WHERE : toutes les lignes de la table", first.unwrap()), error: false });
        }
    }
    out
}

/// Au-delà, une instruction (un INSERT de données d'un export) n'est pas confiée au parseur
/// complet : des centaines de ms par Mo, à chaque frappe pour un fichier .sql ouvert. Les
/// vérifications lexicales (parenthèses, chaînes, commentaires) restent.
const GRAMMAR_MAX: usize = 64 * 1024;

/// Statements the parser reads as MySQL does. Others (DDL, SHOW, SET, procedures…) have
/// variants it does not know: checked there, they would be flagged while valid.
const PARSED: &[&str] = &["SELECT", "WITH", "INSERT", "REPLACE", "UPDATE", "DELETE"];

/// The first mistake in one statement, by a full SQL parser (MySQL dialect), in French.
fn grammar(src: &str) -> Option<Diag> {
    use sqlparser::dialect::MySqlDialect;
    use sqlparser::parser::{Parser, ParserError};
    let toks = super::lexer::significant(src);
    let first = toks.first()?;
    let word = src[first.start..first.end].to_ascii_uppercase();
    if !PARSED.contains(&word.as_str()) {
        // A misspelt first word: "selct", "udpate"…
        if first.kind == Kind::Ident && toks.len() > 1 && PARSED.iter().chain(["CREATE", "ALTER", "DROP", "SHOW", "SET", "USE", "EXPLAIN"].iter()).any(|k| near(&word, k)) {
            return Some(Diag { range: first.start..first.end, message: format!("mot inconnu « {} » : une faute de frappe ?", &src[first.start..first.end]), error: true });
        }
        return None;
    }
    let sql = src.trim_end().trim_end_matches(';');
    let e = match Parser::parse_sql(&MySqlDialect {}, sql) {
        Ok(_) => return None,
        Err(ParserError::ParserError(e) | ParserError::TokenizerError(e)) => e,
        Err(ParserError::RecursionLimitExceeded) => return None,
    };
    // "Expected: X, found: Y at Line: L, Column: C"
    let (what, place) = e.rsplit_once(" at Line: ").unwrap_or((&e, ""));
    let mut at = src.len();
    if let Some((l, c)) = place.split_once(", Column: ")
        && let (Ok(l), Ok(c)) = (l.trim().parse::<usize>(), c.trim().parse::<usize>())
    {
        let line_start = src.split_inclusive('\n').take(l.saturating_sub(1)).map(str::len).sum::<usize>();
        let line = &src[line_start..];
        at = line_start + line.char_indices().nth(c.saturating_sub(1)).map_or(line.len(), |(i, _)| i);
    }
    // The token named as found, nearest before the place given (which may point past it).
    let found_end = what.contains("found: EOF");
    let found = what.split_once("found: ").map(|f| f.1.split_whitespace().next().unwrap_or("")).unwrap_or("");
    let t = toks
        .iter()
        .filter(|t| t.start <= at && src[t.start..t.end].eq_ignore_ascii_case(found))
        .last()
        .or_else(|| toks.iter().find(|t| t.end > at))
        .or(toks.last())?;
    let range = if found_end { toks.last()?.start..toks.last()?.end } else { t.start..t.end };
    Some(Diag { range, message: french(what, found_end), error: true })
}

/// The parser's English, in French.
fn french(what: &str, at_end: bool) -> String {
    if let Some(rest) = what.strip_prefix("Expected: ").or_else(|| what.strip_prefix("Expected ")) {
        let (exp, found) = rest.split_once(", found: ").unwrap_or((rest, ""));
        let exp = exp
            .replace("an SQL statement", "une instruction SQL")
            .replace("an expression", "une expression")
            .replace("identifier", "un nom")
            .replace("end of statement", "la fin de l'instruction")
            .replace(" or ", " ou ")
            .replace("joined table", "une table jointe")
            .replace("a list of columns in parentheses", "une liste de colonnes entre parenthèses")
            .replace("a value", "une valeur");
        if at_end {
            return format!("instruction incomplète : il manque {exp}");
        }
        let found = found.split_whitespace().next().unwrap_or(found);
        return format!("syntaxe : {exp} attendu, « {found} » trouvé");
    }
    format!("syntaxe : {what}")
}

/// Close to a keyword: one letter off, or two swapped.
fn near(w: &str, k: &str) -> bool {
    // Une distance de 1 exige des longueurs voisines : sans ce test, un premier mot de 10 Mo
    // allouait une matrice de 10 M lignes par mot-clé.
    if w == k || w.len().abs_diff(k.len()) > 1 {
        return false;
    }
    let (a, b) = (w.as_bytes(), k.as_bytes());
    let mut d = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for i in 0..=a.len() {
        d[i][0] = i;
    }
    for j in 0..=b.len() {
        d[0][j] = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let c = usize::from(a[i - 1] != b[j - 1]);
            d[i][j] = (d[i - 1][j] + 1).min(d[i][j - 1] + 1).min(d[i - 1][j - 1] + c);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                d[i][j] = d[i][j].min(d[i - 2][j - 2] + 1);
            }
        }
    }
    d[a.len()][b.len()] == 1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn diags(sql: &str) -> Vec<Diag> {
        check(sql, &[0..sql.len()])
    }

    #[test]
    fn unclosed_parenthesis() {
        let sql = "insert into t (id, last_name) values (25, 33;";
        let d = diags(sql);
        assert!(d.iter().any(|d| d.error && d.message.contains("jamais fermée") && &sql[d.range.clone()] == "("), "{d:?}");
    }

    #[test]
    fn extra_parenthesis_and_strings() {
        assert!(diags("SELECT (1))").iter().any(|d| d.message.contains("en trop")));
        assert!(diags("SELECT 'abc").iter().any(|d| d.message.contains("chaîne")));
        assert!(diags("SELECT 'a''b', \"c\\\"d\"").is_empty());
        assert!(diags("SELECT 1 /* x").iter().any(|d| d.message.contains("commentaire")));
    }

    #[test]
    fn grammar_errors() {
        let d = diags("SELECT * FORM clients");
        assert!(d.iter().any(|d| d.error), "{d:?}");
        let sql = "SELECT a, FROM clients";
        let d = diags(sql);
        assert!(d.iter().any(|d| d.error && &sql[d.range.clone()] == "FROM"), "{d:?}");
        let sql = "selct * from t";
        assert!(diags(sql).iter().any(|d| d.message.contains("selct")), "{:?}", diags(sql));
        let d = diags("SELECT * FROM t WHERE");
        assert!(d.iter().any(|d| d.message.contains("incomplète")), "{d:?}");
        // Valid MySQL stays quiet.
        for ok in [
            "SELECT `a`, b FROM db.t AS x LEFT JOIN u ON u.id = x.id WHERE a LIKE '%z' GROUP BY a HAVING COUNT(*) > 1 ORDER BY 1 DESC LIMIT 10, 20;",
            "INSERT INTO t (a, b) VALUES (1, 'x'), (2, NOW()) ON DUPLICATE KEY UPDATE b = VALUES(b)",
            "UPDATE t SET a = a + 1 WHERE id IN (SELECT id FROM u) LIMIT 5",
            "DELETE FROM t WHERE created < DATE_SUB(NOW(), INTERVAL 3 DAY)",
            "SELECT IF(a, 1, 0), GROUP_CONCAT(DISTINCT b ORDER BY b SEPARATOR ', ') FROM t # note",
            "WITH c AS (SELECT 1 AS n) SELECT n FROM c",
            "SELECT @v := 1, @@session.sql_mode",
            "CREATE TABLE t (id INT) ENGINE=InnoDB",
            "SHOW FULL PROCESSLIST",
        ] {
            assert!(diags(ok).iter().all(|d| !d.error), "{ok} : {:?}", diags(ok));
        }
    }

    #[test]
    fn insert_rows_and_where() {
        assert!(diags("INSERT INTO t (a, b) VALUES (1)").iter().any(|d| d.message.starts_with("1 valeur")));
        let d = diags("DELETE FROM t");
        assert!(d.iter().any(|d| !d.error && d.message.contains("sans WHERE")));
        assert!(diags("DELETE FROM t WHERE id = 1").is_empty());
        // Une jointure interne filtre les lignes ; une externe, non.
        assert!(diags("UPDATE t JOIN u ON u.id = t.id SET t.a = u.a").is_empty());
        assert!(diags("UPDATE t INNER JOIN u ON u.id = t.id SET t.a = 1").is_empty());
        assert!(diags("UPDATE t LEFT JOIN u ON u.id = t.id SET t.a = 1").iter().any(|d| d.message.contains("sans WHERE")));
        assert!(diags("UPDATE t, u SET t.a = u.a").iter().any(|d| d.message.contains("sans WHERE")));
        assert!(diags("UPDATE t SET a = (1)").iter().any(|d| d.message.contains("UPDATE sans WHERE")));
        // Une jointure interne limite les lignes touchées ; pas une jointure externe.
        assert!(diags("UPDATE a JOIN b ON b.id = a.id SET a.x = b.x").is_empty());
        assert!(diags("DELETE l FROM logs l INNER JOIN t ON t.id = l.tid").is_empty());
        assert!(diags("UPDATE a LEFT JOIN b ON b.id = a.id SET a.x = 1").iter().any(|d| d.message.contains("sans WHERE")));
        // Le WHERE loin dans une longue instruction compte ; le mot souligné est UPDATE, pas le
        // commentaire qui le précède.
        let long = format!("-- note\nUPDATE t SET {} WHERE id = 1", (0..80).map(|i| format!("c{i} = {i}")).collect::<Vec<_>>().join(", "));
        assert!(diags(&long).is_empty());
        let sql = "-- note\nUPDATE t SET a = 1";
        let d = diags(sql);
        assert_eq!(&sql[d[0].range.clone()], "UPDATE");
    }
}
