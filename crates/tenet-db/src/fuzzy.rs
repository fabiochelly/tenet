//! Fuzzy matching for filters: the letters of the query, in order, anywhere in the name; better
//! scores for letters that follow each other and for word starts. `schema_table` splits the
//! query between a schema and a table name: "chellyclient" finds cc_chelly · vc_clients.

/// Score and matched byte positions of `query` in `text`, case ignored; None if not all found.
/// Spaces, `_`, `.` and `-` in the query are ignored (they separate words, nothing more).
pub fn fuzzy(query: &str, text: &str) -> Option<(i32, Vec<usize>)> {
    let q: Vec<char> = query.chars().filter(|c| !matches!(c, ' ' | '_' | '.' | '-')).flat_map(char::to_lowercase).collect();
    if q.is_empty() {
        return Some((0, Vec::new()));
    }
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let lower: Vec<char> = chars.iter().map(|(_, c)| c.to_lowercase().next().unwrap_or(*c)).collect();
    let word_start = |i: usize| i == 0 || matches!(chars[i - 1].1, '_' | ' ' | '.' | '-') || (chars[i].1.is_uppercase() && chars[i - 1].1.is_lowercase());
    // Best of: greedy from each place the first letter occurs (cheap, and good enough for names).
    let mut best: Option<(i32, Vec<usize>)> = None;
    for start in (0..lower.len()).filter(|&i| lower[i] == q[0]) {
        let mut pos = Vec::with_capacity(q.len());
        let mut score = 0;
        let mut i = start;
        let mut last: Option<usize> = None;
        let mut ok = true;
        for &qc in &q {
            // Prefer the next occurrence that continues the run or starts a word.
            let mut found = None;
            let mut j = i;
            while j < lower.len() {
                if lower[j] == qc {
                    if found.is_none() {
                        found = Some(j);
                    }
                    if last.is_some_and(|l| j == l + 1) || word_start(j) {
                        found = Some(j);
                        break;
                    }
                }
                j += 1;
            }
            let Some(j) = found else {
                ok = false;
                break;
            };
            score += 10;
            if last.is_some_and(|l| j == l + 1) {
                score += 15;
            } else if let Some(l) = last {
                score -= (j - l - 1).min(10) as i32;
            }
            if word_start(j) {
                score += 10;
            }
            pos.push(chars[j].0);
            last = Some(j);
            i = j + 1;
        }
        if ok {
            // A shorter name is a closer match.
            score -= (lower.len() as i32 - q.len() as i32).min(20) / 4;
            if best.as_ref().is_none_or(|(s, _)| score > *s) {
                best = Some((score, pos));
            }
        }
    }
    best
}

/// How a schema and one of its tables match a query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchemaTableMatch {
    pub score: i32,
    pub schema: Vec<usize>,
    pub table: Vec<usize>,
}

/// The query split in two, the start in the schema and the rest in the table (either part may be
/// empty, the table part never is): the best split.
pub fn schema_table(query: &str, schema: &str, table: &str) -> Option<SchemaTableMatch> {
    let q: Vec<char> = query.chars().filter(|c| !c.is_whitespace()).collect();
    let mut best: Option<SchemaTableMatch> = None;
    for k in 0..q.len() {
        let (a, b): (String, String) = (q[..k].iter().collect(), q[k..].iter().collect());
        let Some((sa, pa)) = fuzzy(&a, schema) else { continue };
        let Some((sb, pb)) = fuzzy(&b, table) else { continue };
        let score = sa + sb;
        if best.as_ref().is_none_or(|m| score > m.score) {
            best = Some(SchemaTableMatch { score, schema: pa, table: pb });
        }
    }
    best
}

/// The filter of the schema tree: `chelly` keeps the schemas containing « chelly » (tables
/// untouched, none loaded); `che.ip` the schemas containing « che » and, in them, the tables
/// containing « ip »; `.ip` the tables containing « ip » in every schema. Case is ignored.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TreeFilter {
    pub schema: String,
    /// The part after the dot, if not empty.
    pub table: Option<String>,
}

impl TreeFilter {
    pub fn parse(text: &str) -> Self {
        let text = text.trim().to_lowercase();
        match text.split_once('.') {
            Some((s, t)) => TreeFilter { schema: s.trim().to_string(), table: Some(t.trim().to_string()).filter(|t| !t.is_empty()) },
            None => TreeFilter { schema: text, table: None },
        }
    }

    pub fn is_empty(&self) -> bool {
        self.schema.is_empty() && self.table.is_none()
    }

    /// The letters of a schema name that match (empty: every schema matches), or None.
    pub fn schema_marks(&self, name: &str) -> Option<Vec<usize>> {
        contains_at(&self.schema, name)
    }

    /// The letters of a table name that match, or None; every table when there is no table part.
    pub fn table_marks(&self, name: &str) -> Option<Vec<usize>> {
        self.table.as_deref().map_or(Some(Vec::new()), |t| contains_at(t, name))
    }
}

/// Where `needle` (lowercase) first occurs in `hay`, case ignored: the char positions it covers.
pub fn contains_at(needle: &str, hay: &str) -> Option<Vec<usize>> {
    if needle.is_empty() {
        return Some(Vec::new());
    }
    let h: Vec<char> = hay.chars().flat_map(char::to_lowercase).collect();
    let n: Vec<char> = needle.chars().collect();
    if h.len() != hay.chars().count() {
        // A letter that lowercases to several: positions approximate, the test still holds.
        return hay.to_lowercase().contains(needle).then(Vec::new);
    }
    (0..=h.len().checked_sub(n.len())?).find(|&i| h[i..i + n.len()] == n[..]).map(|i| (i..i + n.len()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_in_order() {
        assert!(fuzzy("clnt", "vc_clients").is_some());
        assert!(fuzzy("tnlc", "vc_clients").is_none());
        let (_, p) = fuzzy("cli", "vc_clients").unwrap();
        assert_eq!(p, vec![3, 4, 5]);
        // A word start beats an earlier loose letter.
        let (a, _) = fuzzy("cl", "vc_clients").unwrap();
        let (b, _) = fuzzy("cl", "vc_cache_list").unwrap();
        assert!(a > b);
    }

    #[test]
    fn tree_filter_schema_dot_table() {
        let f = TreeFilter::parse("Chelly");
        assert_eq!(f, TreeFilter { schema: "chelly".into(), table: None });
        assert_eq!(f.schema_marks("cc_CHELLY"), Some(vec![3, 4, 5, 6, 7, 8]));
        assert!(f.schema_marks("cc_dev").is_none());
        assert_eq!(f.table_marks("anything"), Some(vec![]));
        let f = TreeFilter::parse("che.ip");
        assert!(f.schema_marks("chelly").is_some() && f.schema_marks("dev").is_none());
        assert_eq!(f.table_marks("vc_ips"), Some(vec![3, 4]));
        assert!(f.table_marks("vc_clients").is_none());
        let f = TreeFilter::parse(".ip");
        assert_eq!(f.schema_marks("anything"), Some(vec![]));
        assert!(f.table_marks("ip_bans").is_some());
        assert_eq!(TreeFilter::parse("che."), TreeFilter { schema: "che".into(), table: None });
        assert!(TreeFilter::parse("  ").is_empty());
    }

    #[test]
    fn split_between_schema_and_table() {
        let m = schema_table("chellyclient", "cc_chelly", "vc_clients").unwrap();
        assert_eq!(m.schema, vec![3, 4, 5, 6, 7, 8]);
        assert_eq!(m.table.len(), 6);
        assert!(schema_table("chellyclient", "cc_dev", "vc_clients").is_none());
        assert!(schema_table("chellyclient", "cc_chelly", "vc_closing").is_none());
        // The table alone.
        assert!(schema_table("client", "cc_dev", "vc_clients").is_some());
        // Words separated by a space or a dot.
        assert!(schema_table("chelly.clients", "cc_chelly", "vc_clients").is_some());
    }
}
