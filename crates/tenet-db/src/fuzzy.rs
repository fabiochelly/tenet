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
