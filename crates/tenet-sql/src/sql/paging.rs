//! A SELECT seen as a base, a sort and a page: the grid sorts by a column and turns pages by
//! rewriting the statement's own ORDER BY and LIMIT, at the top level only.

use super::lexer::{Kind, Token, significant};

/// A SELECT split where its top-level ORDER BY / LIMIT begin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paged {
    /// The statement without ORDER BY, LIMIT and the trailing `;`.
    pub base: String,
    /// The ORDER BY clause as written (without the keywords), if any.
    pub order: Option<String>,
    /// LIMIT offset, count as written, if any.
    pub limit: Option<(u64, u64)>,
    /// FOR UPDATE, LOCK IN SHARE MODE… kept after LIMIT.
    pub tail: String,
}

fn up(t: &Token, s: &str) -> String {
    t.text(s).to_ascii_uppercase()
}

/// Some for a plain SELECT (or WITH … SELECT, or a parenthesized union), None otherwise.
pub fn parse(stmt: &str) -> Option<Paged> {
    let s = stmt.trim().trim_end_matches(';').trim_end();
    let toks: Vec<Token> = significant(s).into_iter().filter(|t| t.kind != Kind::Comment).collect();
    let first = up(toks.first()?, s);
    if !matches!(first.as_str(), "SELECT" | "WITH" | "(") {
        return None;
    }
    if first == "WITH" && !toks.iter().any(|t| up(t, s) == "SELECT") {
        return None;
    }
    // INTO OUTFILE / INTO @var: not a result to page.
    let mut depth = 0i32;
    let (mut order_at, mut limit_at, mut tail_at) = (None, None, None);
    for (i, t) in toks.iter().enumerate() {
        match t.text(s) {
            "(" => depth += 1,
            ")" => depth -= 1,
            _ if depth == 0 => {
                let w = up(t, s);
                match w.as_str() {
                    "INTO" => return None,
                    "ORDER" if toks.get(i + 1).is_some_and(|n| up(n, s) == "BY") => {
                        order_at = Some(i);
                        limit_at = None;
                        tail_at = None;
                    }
                    "LIMIT" => limit_at = Some(i),
                    "FOR" | "LOCK" if tail_at.is_none() => tail_at = Some(i),
                    // A UNION after an ORDER BY: that one belonged to a branch.
                    "UNION" | "EXCEPT" | "INTERSECT" => {
                        order_at = None;
                        limit_at = None;
                        tail_at = None;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    let end = s.len();
    let pos = |i: Option<usize>| i.map(|i| toks[i].start);
    let tail_start = pos(tail_at).unwrap_or(end);
    let limit_start = pos(limit_at).unwrap_or(tail_start);
    let base_end = pos(order_at).or(pos(limit_at)).unwrap_or(tail_start);
    let order = order_at.map(|i| s[toks[i + 1].end..limit_start].trim().to_string());
    let limit = limit_at.and_then(|i| {
        let text = &s[toks[i].end..tail_start];
        let up = text.to_ascii_uppercase();
        let nums: Vec<u64> = up.replace("OFFSET", ",").split(',').map(|n| n.trim().parse::<u64>()).collect::<Result<_, _>>().ok()?;
        match (nums.as_slice(), up.contains("OFFSET")) {
            ([n], _) => Some((0, *n)),
            ([n, o], true) => Some((*o, *n)),
            ([o, n], false) => Some((*o, *n)),
            _ => None,
        }
    });
    // A LIMIT with placeholders or variables: left as is, in the base.
    if limit_at.is_some() && limit.is_none() {
        return Some(Paged { base: s[..tail_start].trim_end().to_string(), order: None, limit: None, tail: s[tail_start..].to_string() });
    }
    Some(Paged { base: s[..base_end].trim_end().to_string(), order, limit, tail: s[tail_start..].trim().to_string() })
}

impl Paged {
    pub fn render(&self, order: Option<&str>, offset: u64, count: u64) -> String {
        let mut out = self.base.clone();
        if let Some(o) = order.or(self.order.as_deref()).filter(|o| !o.is_empty()) {
            out.push_str("\nORDER BY ");
            out.push_str(o);
        }
        if count > 0 {
            if offset > 0 {
                out.push_str(&format!("\nLIMIT {offset}, {count}"));
            } else {
                out.push_str(&format!("\nLIMIT {count}"));
            }
        }
        if !self.tail.is_empty() {
            out.push(' ');
            out.push_str(&self.tail);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits() {
        let p = parse("SELECT * FROM t WHERE a IN (SELECT b FROM u ORDER BY b LIMIT 3) ORDER BY id DESC LIMIT 20, 10;").unwrap();
        assert_eq!(p.base, "SELECT * FROM t WHERE a IN (SELECT b FROM u ORDER BY b LIMIT 3)");
        assert_eq!(p.order.as_deref(), Some("id DESC"));
        assert_eq!(p.limit, Some((20, 10)));
        assert_eq!(p.render(Some("`name` ASC"), 500, 500), "SELECT * FROM t WHERE a IN (SELECT b FROM u ORDER BY b LIMIT 3)\nORDER BY `name` ASC\nLIMIT 500, 500");
        let p = parse("select 1 limit 5 offset 10").unwrap();
        assert_eq!(p.limit, Some((10, 5)));
        let p = parse("SELECT * FROM t FOR UPDATE").unwrap();
        assert_eq!(p.render(None, 0, 500), "SELECT * FROM t\nLIMIT 500 FOR UPDATE");
        assert!(parse("UPDATE t SET a=1").is_none());
        assert!(parse("SHOW TABLES").is_none());
        assert!(parse("SELECT a INTO @x FROM t").is_none());
        let p = parse("(SELECT 1) UNION (SELECT 2) ORDER BY 1").unwrap();
        assert_eq!(p.order.as_deref(), Some("1"));
    }
}
