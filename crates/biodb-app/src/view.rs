//! What the grid shows of a result, without asking the server again: a local sort (natural for
//! numbers and dates, NULL last), a text filter over every column, filters per column, hidden
//! columns. The rows shown are computed once per change, never per frame.

use std::cmp::Ordering;
use std::collections::BTreeSet;

use biodb_core::db::{Cells, ColumnInfo};

#[derive(Clone, Debug, PartialEq)]
pub enum ColFilter {
    Equals(Option<String>),
    Contains(String),
    /// NULL or empty text.
    Empty,
    NotNull,
    /// One of these values (None = NULL).
    In(BTreeSet<Option<String>>),
}

impl ColFilter {
    pub fn describe(&self) -> String {
        match self {
            ColFilter::Equals(Some(v)) => format!("= {}", short(v)),
            ColFilter::Equals(None) => "= NULL".into(),
            ColFilter::Contains(v) => format!("contient « {} »", short(v)),
            ColFilter::Empty => "vide / NULL".into(),
            ColFilter::NotNull => "non NULL".into(),
            ColFilter::In(set) => format!("{} valeur{}", set.len(), if set.len() > 1 { "s" } else { "" }),
        }
    }

    fn keeps(&self, v: Option<&str>) -> bool {
        match self {
            ColFilter::Equals(want) => v == want.as_deref(),
            ColFilter::Contains(needle) => v.is_some_and(|s| contains_ci(s, &needle.to_lowercase())),
            ColFilter::Empty => v.is_none_or(str::is_empty),
            ColFilter::NotNull => v.is_some(),
            ColFilter::In(set) => set.contains(&v.map(str::to_string)),
        }
    }
}

fn short(s: &str) -> String {
    if s.chars().count() > 24 { format!("{}…", s.chars().take(24).collect::<String>()) } else { s.to_string() }
}

#[derive(Clone, Debug, Default)]
pub struct LocalView {
    /// (column, descending)
    pub sort: Option<(usize, bool)>,
    /// Text searched in every column (case ignored).
    pub text: String,
    pub filters: Vec<(usize, ColFilter)>,
    pub hidden: BTreeSet<usize>,
    /// Rows shown, as indexes into the cells; None when all are, in order.
    order: Option<Vec<usize>>,
    /// Rows of the result and change count the order was computed for.
    computed: Option<(usize, u64)>,
    generation: u64,
}

impl LocalView {
    /// After any change of sort or filter.
    pub fn changed(&mut self) {
        self.generation += 1;
    }

    pub fn active(&self) -> bool {
        self.sort.is_some() || !self.text.trim().is_empty() || !self.filters.is_empty()
    }

    pub fn filtering(&self) -> bool {
        !self.text.trim().is_empty() || !self.filters.is_empty()
    }

    /// Recomputes the rows shown if the result grew or the view changed.
    pub fn refresh(&mut self, columns: &[ColumnInfo], cells: &Cells) {
        let key = (cells.rows(), self.generation);
        if self.computed == Some(key) {
            return;
        }
        self.computed = Some(key);
        self.order = if self.active() { Some(compute(self, columns, cells)) } else { None };
    }

    /// Rows shown.
    pub fn len(&self, cells: &Cells) -> usize {
        self.order.as_ref().map_or(cells.rows(), Vec::len)
    }

    /// The row of the cells shown at `display`.
    pub fn row(&self, display: usize) -> usize {
        self.order.as_ref().map_or(display, |o| o[display])
    }

    /// Where a row of the cells is shown, if it is.
    pub fn display_of(&self, row: usize) -> Option<usize> {
        match &self.order {
            None => Some(row),
            Some(o) => o.iter().position(|&r| r == row),
        }
    }

    /// The rows shown, in order (all rows if no view).
    pub fn rows(&self, cells: &Cells) -> Vec<usize> {
        self.order.clone().unwrap_or_else(|| (0..cells.rows()).collect())
    }

    pub fn visible_columns(&self, n: usize) -> Vec<usize> {
        (0..n).filter(|c| !self.hidden.contains(c)).collect()
    }

    pub fn filter_of(&self, col: usize) -> Option<&ColFilter> {
        self.filters.iter().find(|(c, _)| *c == col).map(|(_, f)| f)
    }

    pub fn set_filter(&mut self, col: usize, f: Option<ColFilter>) {
        self.filters.retain(|(c, _)| *c != col);
        if let Some(f) = f {
            self.filters.push((col, f));
        }
        self.changed();
    }
}

/// Case-insensitive substring; `needle` already lowercase.
pub fn contains_ci(hay: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.is_ascii() {
        let n = needle.as_bytes();
        return hay.as_bytes().windows(n.len()).any(|w| w.eq_ignore_ascii_case(n));
    }
    hay.to_lowercase().contains(needle)
}

fn compute(view: &LocalView, columns: &[ColumnInfo], cells: &Cells) -> Vec<usize> {
    let needle = view.text.trim().to_lowercase();
    let visible = view.visible_columns(columns.len());
    let mut rows: Vec<usize> = (0..cells.rows())
        .filter(|&r| view.filters.iter().all(|(c, f)| *c >= cells.width || f.keeps(cells.get(r, *c))))
        .filter(|&r| needle.is_empty() || visible.iter().any(|&c| cells.get(r, c).is_some_and(|s| contains_ci(s, &needle)) || (needle == "null" && cells.get(r, c).is_none())))
        .collect();
    if let Some((c, desc)) = view.sort.filter(|(c, _)| *c < cells.width) {
        let numeric = columns.get(c).is_some_and(|col| col.numeric);
        rows.sort_by(|&a, &b| {
            match (cells.get(a, c), cells.get(b, c)) {
                (None, None) => Ordering::Equal,
                // NULL last, whatever the direction.
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(x), Some(y)) => {
                    let o = if numeric { cmp_number(x, y) } else { natural(x, y) };
                    if desc { o.reverse() } else { o }
                }
            }
        });
    }
    rows
}

/// Decimal numbers compared exactly, as text: sign, integer digits, then fraction.
pub fn cmp_number(a: &str, b: &str) -> Ordering {
    fn split(s: &str) -> Option<(bool, &str, &str)> {
        let s = s.trim();
        let (neg, s) = match s.strip_prefix('-') {
            Some(r) => (true, r),
            None => (false, s.strip_prefix('+').unwrap_or(s)),
        };
        let (i, f) = s.split_once('.').unwrap_or((s, ""));
        if i.is_empty() && f.is_empty() || !i.bytes().all(|b| b.is_ascii_digit()) || !f.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let i = i.trim_start_matches('0');
        let f = f.trim_end_matches('0');
        let zero = i.is_empty() && f.is_empty();
        Some((neg && !zero, i, f))
    }
    match (split(a), split(b)) {
        (Some((na, ia, fa)), Some((nb, ib, fb))) => {
            if na != nb {
                return if na { Ordering::Less } else { Ordering::Greater };
            }
            let mag = ia.len().cmp(&ib.len()).then_with(|| ia.cmp(ib)).then_with(|| fa.cmp(fb));
            if na { mag.reverse() } else { mag }
        }
        // Floats with an exponent, or anything else.
        _ => match (a.trim().parse::<f64>(), b.trim().parse::<f64>()) {
            (Ok(x), Ok(y)) => x.partial_cmp(&y).unwrap_or(Ordering::Equal),
            (Ok(_), Err(_)) => Ordering::Less,
            (Err(_), Ok(_)) => Ordering::Greater,
            _ => natural(a, b),
        },
    }
}

/// Natural order: runs of digits by value ("a2" < "a10"), letters case ignored; dates written
/// 2024-03-09 sort right as they are.
pub fn natural(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a.as_bytes(), b.as_bytes());
    loop {
        match (x.first(), y.first()) {
            (None, None) => return a.cmp(b),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(p), Some(q)) if p.is_ascii_digit() && q.is_ascii_digit() => {
                let lx = x.iter().take_while(|c| c.is_ascii_digit()).count();
                let ly = y.iter().take_while(|c| c.is_ascii_digit()).count();
                let (dx, dy) = (&x[..lx], &y[..ly]);
                let tx = trim_zeros(dx);
                let ty = trim_zeros(dy);
                let o = tx.len().cmp(&ty.len()).then_with(|| tx.cmp(ty));
                if o != Ordering::Equal {
                    return o;
                }
                x = &x[lx..];
                y = &y[ly..];
            }
            (Some(_), Some(_)) => {
                // One character each, case folded (non-ASCII as is).
                let cx = std::str::from_utf8(x).ok().and_then(|s| s.chars().next());
                let cy = std::str::from_utf8(y).ok().and_then(|s| s.chars().next());
                let (Some(cx), Some(cy)) = (cx, cy) else { return x.cmp(y) };
                let o = fold(cx).cmp(&fold(cy));
                if o != Ordering::Equal {
                    return o;
                }
                x = &x[cx.len_utf8()..];
                y = &y[cy.len_utf8()..];
            }
        }
    }
}

fn trim_zeros(d: &[u8]) -> &[u8] {
    let k = d.iter().take_while(|&&c| c == b'0').count();
    &d[k.min(d.len().saturating_sub(1))..]
}

/// A letter without case nor accent, for ordering.
fn fold(c: char) -> char {
    let c = c.to_lowercase().next().unwrap_or(c);
    match c {
        'à' | 'â' | 'ä' | 'á' | 'ã' => 'a',
        'ç' => 'c',
        'é' | 'è' | 'ê' | 'ë' => 'e',
        'î' | 'ï' | 'í' => 'i',
        'ô' | 'ö' | 'ó' => 'o',
        'ù' | 'û' | 'ü' | 'ú' => 'u',
        'ÿ' => 'y',
        _ => c,
    }
}

/// Distinct values of a column with their counts, most frequent first (at most `max`).
pub fn distinct(cells: &Cells, col: usize, max: usize) -> (Vec<(Option<String>, usize)>, bool) {
    let mut counts: std::collections::HashMap<Option<&str>, usize> = std::collections::HashMap::new();
    for r in 0..cells.rows() {
        *counts.entry(cells.get(r, col)).or_default() += 1;
    }
    let mut v: Vec<(Option<String>, usize)> = counts.into_iter().map(|(k, n)| (k.map(str::to_string), n)).collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| match (&a.0, &b.0) {
        (Some(x), Some(y)) => natural(x, y),
        (None, _) => Ordering::Greater,
        (_, None) => Ordering::Less,
    }));
    let more = v.len() > max;
    v.truncate(max);
    (v, more)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data() -> (Vec<ColumnInfo>, Cells) {
        let cols = vec![
            ColumnInfo { name: "id".into(), type_name: "int", numeric: true, ..Default::default() },
            ColumnInfo { name: "nom".into(), type_name: "varchar", ..Default::default() },
            ColumnInfo { name: "le".into(), type_name: "date", ..Default::default() },
        ];
        let mut c = Cells::new(3);
        for (id, nom, le) in [("10", Some("Élise 10"), Some("2024-03-09")), ("9", None, Some("2023-12-31")), ("-2.5", Some("alain 2"), None), ("100", Some("Bruno"), Some("2024-01-15")), ("0.75", Some("élise 9"), Some("2024-03-10"))] {
            c.push_text(id);
            match nom {
                Some(n) => c.push_text(n),
                None => c.push_null(),
            }
            match le {
                Some(n) => c.push_text(n),
                None => c.push_null(),
            }
        }
        (cols, c)
    }

    fn shown(v: &LocalView, c: &Cells, col: usize) -> Vec<Option<String>> {
        (0..v.len(c)).map(|d| c.get(v.row(d), col).map(str::to_string)).collect()
    }

    #[test]
    fn numbers_sort_by_value() {
        let (cols, c) = data();
        let mut v = LocalView { sort: Some((0, false)), ..Default::default() };
        v.changed();
        v.refresh(&cols, &c);
        assert_eq!(shown(&v, &c, 0), ["-2.5", "0.75", "9", "10", "100"].map(|s| Some(s.to_string())));
        v.sort = Some((0, true));
        v.changed();
        v.refresh(&cols, &c);
        assert_eq!(shown(&v, &c, 0)[0].as_deref(), Some("100"));
    }

    #[test]
    fn text_natural_and_null_last() {
        let (cols, c) = data();
        for desc in [false, true] {
            let mut v = LocalView { sort: Some((1, desc)), ..Default::default() };
            v.changed();
            v.refresh(&cols, &c);
            let s = shown(&v, &c, 1);
            assert_eq!(s.last(), Some(&None), "NULL last ({desc})");
            if !desc {
                assert_eq!(s[..4].iter().map(|x| x.clone().unwrap()).collect::<Vec<_>>(), ["alain 2", "Bruno", "élise 9", "Élise 10"]);
            }
        }
        let mut v = LocalView { sort: Some((2, false)), ..Default::default() };
        v.changed();
        v.refresh(&cols, &c);
        assert_eq!(shown(&v, &c, 2), [Some("2023-12-31"), Some("2024-01-15"), Some("2024-03-09"), Some("2024-03-10"), None].map(|s| s.map(str::to_string)));
    }

    #[test]
    fn filters() {
        let (cols, c) = data();
        let mut v = LocalView { text: "ÉLISE".into(), ..Default::default() };
        v.changed();
        v.refresh(&cols, &c);
        assert_eq!(v.len(&c), 2);
        v.text = "elise".into();
        v.changed();
        v.refresh(&cols, &c);
        assert_eq!(v.len(&c), 0, "accents count in a filter");
        v.text.clear();
        v.set_filter(1, Some(ColFilter::Empty));
        v.refresh(&cols, &c);
        assert_eq!(shown(&v, &c, 0), [Some("9".to_string())]);
        v.set_filter(1, Some(ColFilter::NotNull));
        v.set_filter(2, Some(ColFilter::Contains("2024-03".into())));
        v.refresh(&cols, &c);
        assert_eq!(v.len(&c), 2);
        v.filters.clear();
        v.set_filter(0, Some(ColFilter::In([Some("9".to_string()), Some("100".to_string())].into())));
        v.refresh(&cols, &c);
        assert_eq!(v.len(&c), 2);
        v.set_filter(0, Some(ColFilter::Equals(Some("10".into()))));
        v.refresh(&cols, &c);
        assert_eq!(v.rows(&c), [0]);
        // No view: every row, no copy.
        v.filters.clear();
        v.changed();
        v.refresh(&cols, &c);
        assert!(v.order.is_none());
        assert_eq!(v.len(&c), 5);
    }

    #[test]
    fn number_compare() {
        assert_eq!(cmp_number("007", "7"), Ordering::Equal);
        assert_eq!(cmp_number("-10", "-9"), Ordering::Less);
        assert_eq!(cmp_number("12345678901234567890", "12345678901234567891"), Ordering::Less);
        assert_eq!(cmp_number("1.5", "1.25"), Ordering::Greater);
        assert_eq!(cmp_number("1e3", "999"), Ordering::Greater);
        assert_eq!(natural("a2", "a10"), Ordering::Less);
    }

    #[test]
    fn distinct_values() {
        let (_, c) = data();
        let (v, more) = distinct(&c, 1, 3);
        assert!(more);
        assert_eq!(v.len(), 3);
    }
}
