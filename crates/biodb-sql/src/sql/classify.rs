//! What a statement does, read from its tokens: enough to keep a read-only connection
//! read-only and to ask before the statements that destroy data.

use super::lexer::{Kind, Token, significant};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// SELECT, SHOW, DESCRIBE, EXPLAIN, USE, session SET…
    Read,
    /// Changes data or schema, in a way that can be targeted.
    Write,
    /// Changes a lot at once: the reason, shown before running it.
    Danger(String),
}

impl Effect {
    pub fn is_read(&self) -> bool {
        matches!(self, Effect::Read)
    }
}

fn upper(t: &Token, s: &str) -> String {
    t.text(s).to_ascii_uppercase()
}

/// The statement's main verb: past leading parentheses, and past the CTEs of a WITH.
fn verb(tokens: &[Token], s: &str) -> Option<(usize, String)> {
    let first = tokens.iter().position(|t| !(t.kind == Kind::Punct && t.text(s) == "("))?;
    let word = upper(&tokens[first], s);
    if word != "WITH" {
        return Some((first, word));
    }
    let mut depth = 0i32;
    for (i, t) in tokens.iter().enumerate().skip(first + 1) {
        match (t.kind, t.text(s)) {
            (Kind::Punct, "(") => depth += 1,
            (Kind::Punct, ")") => depth -= 1,
            (Kind::Keyword, _) if depth == 0 => {
                let w = upper(t, s);
                if matches!(w.as_str(), "SELECT" | "INSERT" | "UPDATE" | "DELETE" | "REPLACE" | "TABLE" | "VALUES") {
                    return Some((i, w));
                }
            }
            _ => {}
        }
    }
    Some((first, word))
}

/// Whether a keyword `word` appears at parenthesis depth 0 after `from`.
fn has_top_level(tokens: &[Token], s: &str, from: usize, word: &str) -> bool {
    let mut depth = 0i32;
    for t in &tokens[from..] {
        match (t.kind, t.text(s)) {
            (Kind::Punct, "(") => depth += 1,
            (Kind::Punct, ")") => depth -= 1,
            (Kind::Keyword, w) if depth == 0 && w.eq_ignore_ascii_case(word) => return true,
            _ => {}
        }
    }
    false
}

pub fn classify(statement: &str) -> Effect {
    let tokens = significant(statement);
    let Some((at, verb)) = verb(&tokens, statement) else {
        return Effect::Read;
    };
    // `/*!40101 SET … */` and friends: what is inside decides.
    if tokens[at].kind == Kind::Comment {
        return Effect::Read;
    }
    let second = tokens.get(at + 1).map(|t| upper(t, statement)).unwrap_or_default();
    match verb.as_str() {
        "SELECT" | "SHOW" | "DESCRIBE" | "DESC" | "EXPLAIN" | "USE" | "HELP" | "VALUES" | "TABLE" | "DO" => {
            if verb == "SELECT" && (has_top_level(&tokens, statement, at, "OUTFILE") || has_top_level(&tokens, statement, at, "DUMPFILE")) {
                return Effect::Write;
            }
            Effect::Read
        }
        "SET" => {
            if matches!(second.as_str(), "GLOBAL" | "PERSIST" | "PERSIST_ONLY" | "PASSWORD") || tokens.iter().any(|t| t.kind == Kind::Variable && t.text(statement).starts_with("@@global.")) {
                Effect::Write
            } else {
                Effect::Read
            }
        }
        "BEGIN" | "START" | "COMMIT" | "ROLLBACK" | "SAVEPOINT" | "RELEASE" => Effect::Read,
        "DELETE" | "UPDATE" => {
            if has_top_level(&tokens, statement, at, "WHERE") {
                Effect::Write
            } else {
                Effect::Danger(format!("{verb} sans WHERE : toutes les lignes de la table"))
            }
        }
        "DROP" => Effect::Danger(format!("DROP {second}")),
        "TRUNCATE" => Effect::Danger("TRUNCATE : la table est vidée".into()),
        "ALTER" if has_top_level(&tokens, statement, at, "DROP") => Effect::Danger("ALTER … DROP".into()),
        _ => Effect::Write,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads() {
        for s in ["SELECT * FROM t", "  show tables", "(SELECT 1) UNION (SELECT 2)", "WITH x AS (SELECT 1) SELECT * FROM x", "SET NAMES utf8mb4", "/*!40101 SET x=1 */", "explain select 1", "use db"] {
            assert_eq!(classify(s), Effect::Read, "{s}");
        }
    }

    #[test]
    fn writes_and_dangers() {
        assert_eq!(classify("UPDATE t SET a=1 WHERE id=2"), Effect::Write);
        assert!(matches!(classify("update t set a=(select 1 where 1)"), Effect::Danger(_)));
        assert!(matches!(classify("DELETE FROM t"), Effect::Danger(_)));
        assert!(matches!(classify("drop table t"), Effect::Danger(_)));
        assert!(matches!(classify("TRUNCATE t"), Effect::Danger(_)));
        assert!(matches!(classify("ALTER TABLE t DROP COLUMN c"), Effect::Danger(_)));
        assert_eq!(classify("ALTER TABLE t ADD c INT"), Effect::Write);
        assert_eq!(classify("INSERT INTO t VALUES (1)"), Effect::Write);
        assert_eq!(classify("WITH x AS (SELECT 1) DELETE FROM t WHERE id IN (SELECT * FROM x)"), Effect::Write);
        assert_eq!(classify("SET GLOBAL max_connections=10"), Effect::Write);
        assert_eq!(classify("SELECT * INTO OUTFILE '/tmp/x' FROM t"), Effect::Write);
    }
}
