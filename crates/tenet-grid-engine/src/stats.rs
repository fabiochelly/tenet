//! Column statistics: a column's values with their counts and its profile (the
//! column panel), the profile of every column (the file profile), and the
//! totals row — exact, over every row given, in parallel and cancellable.
//!
//! A cell reads as the JS read it (cellType: a number or a date starts with a
//! digit, a sign, a decimal mark or a currency) through `text::parse_number`
//! and `text::parse_date`. Distinct values are counted in hash tables whose
//! strings live end to end in one arena: a value costs its bytes once, never
//! an allocation of its own, and a cell already counted costs a lookup.

use crate::table::{RowId, State};
use crate::text::{fold_into, parse_date, parse_number};
use crate::view::Kind;
use hashbrown::HashTable;
use rayon::prelude::*;
use std::cmp::Ordering as Ord;
use std::sync::atomic::{AtomicBool, Ordering};

// ---------------------------------------------------------------------------
// Reading a cell

/// What a cell holds (None: empty or blank). Text unless it starts like a
/// number or a date — the cheap test first: most text cells never reach the
/// parsers (which allocate for anything but a plain number).
#[inline]
pub fn cell_kind(v: &str) -> Option<Kind> {
    let s = v.trim();
    let c = s.chars().next()?;
    if !(c.is_ascii_digit() || matches!(c, '+' | '-' | '.' | ',' | '€' | '$' | '£')) {
        return Some(Kind::Text);
    }
    if parse_date(s).is_some() {
        Some(Kind::Date)
    } else if parse_number(s).is_some() {
        Some(Kind::Number)
    } else {
        Some(Kind::Text)
    }
}

/// `cell_kind` with what it parsed: the number, the date's key (NaN for text).
#[inline]
fn cell_read(v: &str) -> Option<(Kind, f64)> {
    let s = v.trim();
    let c = s.chars().next()?;
    if !(c.is_ascii_digit() || matches!(c, '+' | '-' | '.' | ',' | '€' | '$' | '£')) {
        return Some((Kind::Text, f64::NAN));
    }
    if let Some(d) = parse_date(s) { return Some((Kind::Date, d)); }
    Some(parse_number(s).map_or((Kind::Text, f64::NAN), |x| (Kind::Number, x)))
}

/// A cell's number, when it reads as one (not a date, not text): `cell_kind`'s Number,
/// parsed once.
#[inline]
pub fn num_cell(v: &str) -> Option<f64> {
    let s = v.trim();
    let c = s.chars().next()?;
    if !(c.is_ascii_digit() || matches!(c, '+' | '-' | '.' | ',' | '€' | '$' | '£')) || parse_date(s).is_some() {
        return None;
    }
    parse_number(s).filter(|x| x.is_finite())
}

/// The key a value sorts and bins on: its number, or its date as YYYYMMDDhhmmss.
#[inline]
pub fn key_of(kind: Kind, s: &str) -> Option<f64> {
    match kind {
        Kind::Number => parse_number(s),
        Kind::Date => parse_date(s),
        Kind::Text => None,
    }
}

/// Positions 0..n in chunks, one accumulator each, in parallel; the
/// accumulators come back in order, for merges that keep "the first one".
/// None if cancelled.
pub(crate) fn chunked<A: Send>(n: usize, cancel: &AtomicBool, init: impl Fn() -> A + Sync + Send, step: impl Fn(&mut A, usize) + Sync + Send) -> Option<Vec<A>> {
    let size = (n / (rayon::current_num_threads() * 4)).max(8192);
    let out: Vec<A> = (0..n.div_ceil(size).max(1))
        .into_par_iter()
        .map(|c| {
            let mut a = init();
            for p in c * size..((c + 1) * size).min(n) {
                if p & 1023 == 0 && cancel.load(Ordering::Relaxed) {
                    break;
                }
                step(&mut a, p);
            }
            a
        })
        .collect();
    if cancel.load(Ordering::Relaxed) { None } else { Some(out) }
}

// ---------------------------------------------------------------------------
// Counting distinct values

/// A fast string hash (wyhash-style folded multiplies, 16 bytes a step): the
/// tables compare the bytes anyway, the hash only has to spread them.
#[inline]
pub(crate) fn hash(b: &[u8]) -> u64 {
    const P0: u64 = 0xa076_1d64_78bd_642f;
    const P1: u64 = 0xe703_7ed1_a0b4_28db;
    #[inline]
    fn mix(a: u64, b: u64) -> u64 {
        let r = (a as u128).wrapping_mul(b as u128);
        (r as u64) ^ ((r >> 64) as u64)
    }
    let word = |x: &[u8]| u64::from_le_bytes(x.try_into().unwrap());
    let mut h = (b.len() as u64) ^ P0;
    let (blocks, r) = b.as_chunks::<16>();
    for x in blocks {
        h = mix(word(&x[..8]) ^ P1, word(&x[8..]) ^ h);
    }
    if !r.is_empty() {
        let mut buf = [0u8; 16];
        buf[..r.len()].copy_from_slice(r);
        h = mix(word(&buf[..8]) ^ P1, word(&buf[8..]) ^ h);
    }
    mix(h ^ P1, P0)
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Ent {
    pub hash: u64,
    pub off: u32,
    pub len: u32,
    pub count: u32,
    /// Where the value was first met (a position in the rows read).
    pub first: u32,
}

/// Values and their counts, in order of first insertion.
#[derive(Default)]
pub(crate) struct Counter {
    arena: Vec<u8>,
    pub ents: Vec<Ent>,
    table: HashTable<u32>,
}

impl Counter {
    #[inline]
    pub fn bytes(&self, e: &Ent) -> &[u8] {
        &self.arena[e.off as usize..e.off as usize + e.len as usize]
    }

    #[inline]
    pub fn str(&self, e: &Ent) -> &str {
        // SAFETY: the arena only ever receives whole `&str`s.
        unsafe { std::str::from_utf8_unchecked(self.bytes(e)) }
    }

    #[inline]
    pub fn find(&self, h: u64, s: &[u8]) -> Option<usize> {
        let (arena, ents) = (&self.arena, &self.ents);
        self.table
            .find(h, |&i| {
                let e = &ents[i as usize];
                e.hash == h && &arena[e.off as usize..e.off as usize + e.len as usize] == s
            })
            .map(|&i| i as usize)
    }

    /// Adds `n` to the value; a new one is kept unless `cap` values are
    /// held already (false then).
    #[inline]
    pub fn add(&mut self, s: &[u8], h: u64, n: u32, first: u32, cap: usize) -> bool {
        if let Some(i) = self.find(h, s) {
            let e = &mut self.ents[i];
            e.count += n;
            e.first = e.first.min(first);
            return true;
        }
        if self.ents.len() >= cap {
            return false;
        }
        let i = self.ents.len() as u32;
        self.ents.push(Ent { hash: h, off: self.arena.len() as u32, len: s.len() as u32, count: n, first });
        self.arena.extend_from_slice(s);
        let ents = &self.ents;
        self.table.insert_unique(h, i, |&j| ents[j as usize].hash);
        true
    }

    /// Another counter's values added to this one's.
    pub fn absorb(&mut self, o: &Counter) {
        for e in &o.ents {
            self.add(o.bytes(e), e.hash, e.count, e.first, usize::MAX);
        }
    }
}

/// Counters split by hash: merging the chunks' counts is then one parallel
/// job per shard instead of one long serial merge (a column of e-mails has as
/// many values as rows).
const NSH: usize = 64;

pub(crate) struct Sharded(Vec<Counter>);

impl Sharded {
    pub fn new() -> Sharded {
        Sharded((0..NSH).map(|_| Counter::default()).collect())
    }

    #[inline]
    pub fn add(&mut self, s: &str, first: u32) {
        self.add_n(s, 1, first);
    }

    /// `n` rows holding `s`, the first at position `first`.
    #[inline]
    pub fn add_n(&mut self, s: &str, n: u32, first: u32) {
        let h = hash(s.as_bytes());
        // Bits the tables use neither for their buckets (low) nor their tags (top 7).
        self.0[(h >> 40) as usize & (NSH - 1)].add(s.as_bytes(), h, n, first, usize::MAX);
    }

    /// The chunks' counts as one, shard by shard in parallel.
    pub fn merge(parts: Vec<Sharded>) -> Vec<Counter> {
        let mut by: Vec<Vec<Counter>> = (0..NSH).map(|_| Vec::with_capacity(parts.len())).collect();
        for p in parts {
            for (s, c) in p.0.into_iter().enumerate() {
                by[s].push(c);
            }
        }
        by.into_par_iter()
            .map(|mut cs| {
                // The biggest one absorbs the others: the fewest strings copied.
                let Some(big) = (0..cs.len()).max_by_key(|&i| cs[i].ents.len()) else { return Counter::default() };
                let mut base = cs.swap_remove(big);
                for c in &cs {
                    base.absorb(c);
                }
                base
            })
            .collect()
    }
}

/// A column's distinct values and how many rows hold each, in order of first
/// appearance among the rows counted.
pub struct ValueCounts {
    shards: Vec<Counter>,
    /// (shard, index) in order of first appearance.
    order: Vec<(u32, u32)>,
    /// Rows counted.
    pub rows: usize,
}

impl ValueCounts {
    pub(crate) fn from_shards(shards: Vec<Counter>, rows: usize) -> ValueCounts {
        let mut order: Vec<(u32, u32, u32)> = shards
            .iter()
            .enumerate()
            .flat_map(|(s, c)| c.ents.iter().enumerate().map(move |(i, e)| (e.first, s as u32, i as u32)))
            .collect();
        order.par_sort_unstable_by_key(|x| x.0);
        ValueCounts { order: order.into_iter().map(|(_, s, i)| (s, i)).collect(), shards, rows }
    }

    pub fn len(&self) -> usize {
        self.order.len()
    }

    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    #[inline]
    fn ent(&self, i: usize) -> (&Counter, &Ent) {
        let (s, k) = self.order[i];
        let c = &self.shards[s as usize];
        (c, &c.ents[k as usize])
    }

    /// Value i (in order of first appearance).
    #[inline]
    pub fn value(&self, i: usize) -> &str {
        let (c, e) = self.ent(i);
        c.str(e)
    }

    #[inline]
    pub fn count(&self, i: usize) -> u32 {
        self.ent(i).1.count
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, u32)> + '_ {
        (0..self.len()).map(|i| (self.value(i), self.count(i)))
    }

    /// How many rows hold exactly `v`.
    pub fn count_of(&self, v: &str) -> u32 {
        let h = hash(v.as_bytes());
        let c = &self.shards[(h >> 40) as usize & (NSH - 1)];
        c.find(h, v.as_bytes()).map_or(0, |i| c.ents[i].count)
    }

    /// The values by count, most frequent first; ties in collation order —
    /// past 20 000 values (an ID column, every count 1) in order of first
    /// appearance, as the column panel lists them.
    pub fn by_count(&self) -> Vec<u32> {
        let mut ix: Vec<u32> = (0..self.len() as u32).collect();
        if self.len() > 20_000 {
            ix.par_sort_by(|&a, &b| self.count(b as usize).cmp(&self.count(a as usize)));
        } else {
            let keys = self.collation_keys();
            ix.par_sort_by(|&a, &b| {
                self.count(b as usize).cmp(&self.count(a as usize)).then_with(|| natural_cmp(keys.get(a as usize), keys.get(b as usize)))
            });
        }
        ix
    }

    /// The values in collation order (accents and case aside, digits as numbers).
    pub fn by_value(&self) -> Vec<u32> {
        let keys = self.collation_keys();
        let mut ix: Vec<u32> = (0..self.len() as u32).collect();
        ix.par_sort_by(|&a, &b| natural_cmp(keys.get(a as usize), keys.get(b as usize)));
        ix
    }

    /// Every value folded once, end to end: the sort compares without folding.
    fn collation_keys(&self) -> Arena {
        let parts: Vec<Arena> = (0..self.len())
            .into_par_iter()
            .with_min_len(4096)
            .fold(Arena::default, |mut a, i| {
                a.push_folded(self.value(i));
                a
            })
            .collect();
        Arena::concat(parts)
    }

    /// Among `ix`, the values containing `query` (accents and case aside).
    pub fn search(&self, ix: &[u32], query: &str) -> Vec<u32> {
        let q = crate::text::fold(query.trim());
        if q.is_empty() {
            return ix.to_vec();
        }
        let finder = memchr::memmem::Finder::new(q.as_bytes());
        ix.par_iter()
            .with_min_len(4096)
            .map_init(String::new, |buf, &i| {
                buf.clear();
                fold_into(self.value(i as usize), buf);
                finder.find(buf.as_bytes()).map(|_| i)
            })
            .flatten()
            .collect()
    }
}

/// Strings end to end with their ends.
#[derive(Default)]
struct Arena {
    text: String,
    ends: Vec<usize>,
}

impl Arena {
    fn push_folded(&mut self, s: &str) {
        fold_into(s, &mut self.text);
        self.ends.push(self.text.len());
    }

    fn get(&self, i: usize) -> &[u8] {
        &self.text.as_bytes()[if i == 0 { 0 } else { self.ends[i - 1] }..self.ends[i]]
    }

    fn concat(parts: Vec<Arena>) -> Arena {
        let mut out = Arena { text: String::with_capacity(parts.iter().map(|p| p.text.len()).sum()), ends: Vec::with_capacity(parts.iter().map(|p| p.ends.len()).sum()) };
        for p in parts {
            let base = out.text.len();
            out.text.push_str(&p.text);
            out.ends.extend(p.ends.iter().map(|e| e + base));
        }
        out
    }
}

/// Folded strings compared with their digit runs as numbers ("lot 2" < "lot 10"),
/// as the French numeric collator the panel used.
pub fn natural_cmp(a: &[u8], b: &[u8]) -> Ord {
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a[i].is_ascii_digit() && b[j].is_ascii_digit() {
            let (si, sj) = (i, j);
            while i < a.len() && a[i].is_ascii_digit() { i += 1; }
            while j < b.len() && b[j].is_ascii_digit() { j += 1; }
            let x = trim_zeros(&a[si..i]);
            let y = trim_zeros(&b[sj..j]);
            let o = x.len().cmp(&y.len()).then_with(|| x.cmp(y));
            if o != Ord::Equal { return o; }
            continue;
        }
        if a[i] != b[j] {
            return a[i].cmp(&b[j]);
        }
        i += 1;
        j += 1;
    }
    (a.len() - i).cmp(&(b.len() - j))
}

fn trim_zeros(d: &[u8]) -> &[u8] {
    let k = d.iter().position(|&c| c != b'0').unwrap_or(d.len());
    &d[k..]
}

/// The values of column `col` over rows `ids`, with their counts. `trim`:
/// counted trimmed (" Lyon" is "Lyon"); otherwise as written, as the column
/// panel lists them. None if cancelled.
pub fn value_counts(st: &State, ids: &[RowId], col: usize, trim: bool, cancel: &AtomicBool) -> Option<ValueCounts> {
    // A column with a dictionary (`colcache`): its codes counted, each distinct value
    // hashed once; only the rows edited or created here are read.
    if let Some(dc) = crate::colcache::dict_counts(st, col, ids, cancel) {
        let mut sh = Sharded::new();
        for (j, v) in dc.dict.values.iter().enumerate() {
            if dc.count[j] > 0 { sh.add_n(if trim { v.trim() } else { v }, dc.count[j], dc.first[j]); }
        }
        let mut tmp = Vec::new();
        for &p in &dc.live {
            st.with_cell(ids[p as usize], col, &mut tmp, |v| sh.add(if trim { v.trim() } else { v }, p));
        }
        return Some(ValueCounts::from_shards(Sharded::merge(vec![sh]), ids.len()));
    }
    let parts = chunked(ids.len(), cancel, || (Sharded::new(), Vec::new()), |(sh, tmp), p| {
        st.with_cell(ids[p], col, tmp, |v| sh.add(if trim { v.trim() } else { v }, p as u32));
    })?;
    let shards = Sharded::merge(parts.into_iter().map(|p| p.0).collect());
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    Some(ValueCounts::from_shards(shards, ids.len()))
}

// ---------------------------------------------------------------------------
// The column panel's profile

/// One bar of the panel's histogram: its values as written (smallest, largest) and how many.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HistBin {
    pub count: u64,
    pub first: String,
    pub last: String,
    /// The same two where the bars place them (a date: in seconds): what a filter on the bar keeps.
    pub lo: f64,
    pub hi: f64,
    /// An end bar gathering the values far from all the others, however far.
    pub tail: bool,
}

pub const PANEL_BINS: usize = 28;
/// Past the quartiles by this many times their gap, a value is far out (Tukey's outer fence).
const FAR_OUT: f64 = 3.0;

/// Past these, a value is far out: one definition, for the charts and Insights.
pub fn fences(q1: f64, q3: f64) -> (f64, f64) {
    (q1 - FAR_OUT * (q3 - q1), q3 + FAR_OUT * (q3 - q1))
}

/// Where a chart's line stops short of its ends.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cut {
    /// The fences, inside the values' ends.
    pub a: f64,
    pub z: f64,
    /// A side whose values go to its end bar.
    pub low: bool,
    pub high: bool,
}

/// The rule of every chart, on a line from `first` to `end`: past the fences of the quartiles
/// (they have no gap, most values alike: past `percentiles`, the 1st and 99th), a side is cut
/// when more of the line lies there than within the fences. The middle half of the values
/// then takes a good part of the width, however wild the extremes.
pub fn far_cut(first: f64, end: f64, (q1, q3): (f64, f64), percentiles: impl FnOnce() -> (f64, f64)) -> Cut {
    let (a, z) = if q3 > q1 { fences(q1, q3) } else { percentiles() };
    let (a, z) = (a.max(first), z.min(end));
    Cut { a, z, low: z > a && a - first > z - a, high: z > a && end - z > z - a }
}

/// What the column panel says of a column, from its value counts.
#[derive(Clone, Debug, Default)]
pub struct PanelProfile {
    /// Numbers or dates when ≥ 90 % of the filled cells are.
    pub kind: Option<Kind>,
    pub rows: usize,
    pub filled: u64,
    pub empty: u64,
    /// Distinct filled values.
    pub distinct: usize,
    /// Smallest and largest: (key, value as written, trimmed) — for text the
    /// key is the length in characters.
    pub min: Option<(f64, String)>,
    pub max: Option<(f64, String)>,
    pub sum: f64,
    pub count: u64,
    pub median: Option<f64>,
    /// Dates: the middle one as written, and the mean date.
    pub date_median: Option<String>,
    pub date_mean: Option<String>,
    /// Numbers or dates spread over PANEL_BINS bars, when they are not all one value. Values far
    /// out, when they would crush the others, go to the end bars (`tail`, `far_cut`).
    pub hist: Vec<HistBin>,
}

impl PanelProfile {
    pub fn avg(&self) -> Option<f64> {
        (self.count > 0).then(|| self.sum / self.count as f64)
    }
}

/// The profile the column panel shows, from the counts of the rows it looks at.
pub fn panel_profile(vc: &ValueCounts) -> PanelProfile {
    let mut p = PanelProfile { rows: vc.rows, ..Default::default() };
    // Every distinct value read once: its kind and its key.
    let ents: Vec<(Option<Kind>, u32)> = (0..vc.len()).into_par_iter().with_min_len(4096).map(|i| (cell_kind(vc.value(i)), vc.count(i))).collect();
    let (mut nums, mut dates) = (0u64, 0u64);
    for &(k, n) in &ents {
        match k {
            None => p.empty += n as u64,
            Some(k) => {
                p.distinct += 1;
                p.filled += n as u64;
                match k { Kind::Number => nums += n as u64, Kind::Date => dates += n as u64, Kind::Text => {} }
            }
        }
    }
    let kind = if p.filled > 0 && nums * 10 >= p.filled * 9 { Kind::Number } else if p.filled > 0 && dates * 10 >= p.filled * 9 { Kind::Date } else { Kind::Text };
    p.kind = (p.filled > 0).then_some(kind);
    if p.filled == 0 {
        return p;
    }
    let key = |v: &str| -> Option<f64> {
        let v = v.trim();
        match kind {
            Kind::Text => Some(v.chars().count() as f64),
            k => key_of(k, v).filter(|x| !x.is_nan()),
        }
    };
    let keyed: Vec<(f64, u32, u32)> = (0..vc.len())
        .into_par_iter()
        .with_min_len(4096)
        .filter_map(|i| if ents[i].0.is_some() { key(vc.value(i)).map(|k| (k, ents[i].1, i as u32)) } else { None })
        .collect();
    let (mut lo, mut hi) = (Best::NONE, Best::NONE);
    for &(k, n, i) in &keyed {
        lo.lower(k, i);
        hi.higher(k, i);
        p.sum += k * n as f64;
        p.count += n as u64;
    }
    if lo.pos == u32::MAX {
        return p;
    }
    p.min = Some((lo.key, vc.value(lo.pos as usize).trim().to_string()));
    p.max = Some((hi.key, vc.value(hi.pos as usize).trim().to_string()));
    // Where a value stands on the bars: dates by their time, keys jump from month to month.
    let place = |k: f64, i: u32| if kind == Kind::Date { crate::sparkline::time_key(vc.value(i as usize)).unwrap_or(k) } else { k };
    let (first, end) = (place(lo.key, lo.pos), place(hi.key, hi.pos));
    let mut cut = None;
    if kind != Kind::Text {
        // The middle of the values in order (the mean of the two middle ones for an even count).
        let mut ks: Vec<(f64, u32, u32)> = keyed.clone();
        ks.par_sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        let at = |pos: u64| {
            let mut s = 0u64;
            for &(k, n, i) in &ks {
                s += n as u64;
                if s > pos { return (k, i); }
            }
            (f64::NAN, 0)
        };
        let c = p.count;
        if kind == Kind::Number {
            p.median = Some(if c % 2 == 1 { at((c - 1) / 2).0 } else { (at(c / 2 - 1).0 + at(c / 2).0) / 2.0 });
        } else {
            // Keys are YYYYMMDDhhmmss: the mean is taken in seconds, a median is a date of the column.
            p.date_median = Some(vc.value(at((c - 1) / 2).1 as usize).trim().to_string());
            let (mut secs, mut n) = (0.0, 0u64);
            for &(_, k, i) in &keyed {
                if let Some(t) = crate::sparkline::time_key(vc.value(i as usize)) { secs += t * k as f64; n += k as u64; }
            }
            if n > 0 {
                let t = crate::sparkline::time_text(secs / n as f64);
                p.date_mean = t.split(' ').next().map(str::to_string);
            }
        }
        let q = |pos: u64| { let (k, i) = at(pos); place(k, i) };
        cut = Some(far_cut(first, end, (q(c / 4), q(c * 3 / 4)), || (q(c / 100), q(c * 99 / 100))));
    }
    let span = end - first;
    if let Some(Cut { a, z, low, high }) = cut.filter(|_| hi.key > lo.key && span > 0.0) {
        // The other bars cover the values left, end to end.
        let (mut from, mut to) = (first, end);
        if low || high {
            (from, to) = (f64::INFINITY, f64::NEG_INFINITY);
            for &(k, _, i) in &keyed {
                let x = place(k, i);
                if (!low || x >= a) && (!high || x <= z) { from = from.min(x); to = to.max(x); }
            }
        }
        let body = PANEL_BINS - low as usize - high as usize;
        let bar = |x: f64| {
            if x < from { 0 } else if x > to { PANEL_BINS - 1 } else { low as usize + (((x - from) / (to - from) * body as f64).floor().max(0.0) as usize).min(body - 1) }
        };
        let mut bins = vec![HistBin::default(); PANEL_BINS];
        let mut ends = vec![(Best::NONE, Best::NONE); PANEL_BINS];
        for &(k, n, i) in &keyed {
            let b = bar(place(k, i));
            bins[b].count += n as u64;
            ends[b].0.lower(k, i);
            ends[b].1.higher(k, i);
        }
        for (b, (f, l)) in bins.iter_mut().zip(ends) {
            if f.pos != u32::MAX {
                b.first = vc.value(f.pos as usize).trim().to_string();
                b.last = vc.value(l.pos as usize).trim().to_string();
                (b.lo, b.hi) = (place(f.key, f.pos), place(l.key, l.pos));
            }
        }
        bins[0].tail = low;
        bins[PANEL_BINS - 1].tail = high;
        p.hist = bins;
    }
    p
}

// ---------------------------------------------------------------------------
// The file profile

/// One column of the file profile.
#[derive(Clone, Debug, Default)]
pub struct ColProfile {
    pub filled: u64,
    pub empty: u64,
    pub nums: u64,
    pub dates: u64,
    pub texts: u64,
    /// Distinct filled values (trimmed), exact.
    pub distinct: u64,
    /// Smallest and largest of the column's kind: (key, as written); None for text.
    pub min: Option<(f64, String)>,
    pub max: Option<(f64, String)>,
    /// Sum and count of its numbers.
    pub sum: f64,
    pub cnt: u64,
    /// The first shortest and first longest filled values.
    pub short: Option<String>,
    pub long: Option<String>,
}

impl ColProfile {
    /// Numbers or dates when ≥ 90 % of the filled cells are; None: an empty column.
    pub fn kind(&self) -> Option<Kind> {
        if self.filled == 0 { None }
        else if self.nums * 10 >= self.filled * 9 { Some(Kind::Number) }
        else if self.dates * 10 >= self.filled * 9 { Some(Kind::Date) }
        else { Some(Kind::Text) }
    }

    /// Every filled cell different: a key?
    pub fn unique(&self) -> bool {
        self.filled > 0 && self.distinct == self.filled
    }

    pub fn avg(&self) -> Option<f64> {
        (self.cnt > 0).then(|| self.sum / self.cnt as f64)
    }
}

/// The smallest (or largest) key met and where: the first of equal ones.
#[derive(Clone, Copy)]
pub(crate) struct Best {
    pub key: f64,
    /// u32::MAX: none yet.
    pub pos: u32,
}

impl Best {
    pub const NONE: Best = Best { key: f64::NAN, pos: u32::MAX };
    #[inline]
    pub fn lower(&mut self, key: f64, pos: u32) {
        if self.pos == u32::MAX || key < self.key { *self = Best { key, pos }; }
    }
    #[inline]
    pub fn higher(&mut self, key: f64, pos: u32) {
        if self.pos == u32::MAX || key > self.key { *self = Best { key, pos }; }
    }
}

struct ProfAcc {
    p: ColProfile,
    nlo: Best,
    nhi: Best,
    dlo: Best,
    dhi: Best,
    short: Best,
    long: Best,
    set: Sharded,
    tmp: Vec<u8>,
}

/// Every column of the file at a glance, over rows `ids` (usually all of
/// them; an evenly spaced sample of them gives the JS's sampled profile):
/// one parallel pass per column — a column's distinct values are held only
/// while it is read. None if cancelled.
pub fn profile(st: &State, ids: &[RowId], cancel: &AtomicBool) -> Option<Vec<ColProfile>> {
    (0..st.ncols).map(|c| profile_col(st, ids, c, cancel)).collect()
}

impl ProfAcc {
    fn new() -> ProfAcc {
        ProfAcc { p: ColProfile::default(), nlo: Best::NONE, nhi: Best::NONE, dlo: Best::NONE, dhi: Best::NONE, short: Best::NONE, long: Best::NONE, set: Sharded::new(), tmp: Vec::new() }
    }

    /// One cell, of the row at `pos` among those profiled.
    #[inline]
    fn add(&mut self, v: &str, pos: u32) {
        let v = v.trim();
        let Some((k, x)) = cell_read(v) else {
            self.p.empty += 1;
            return;
        };
        self.p.filled += 1;
        self.set.add(v, pos);
        match k {
            Kind::Number => {
                self.p.nums += 1;
                self.p.sum += x;
                self.p.cnt += 1;
                self.nlo.lower(x, pos);
                self.nhi.higher(x, pos);
            }
            Kind::Date => {
                self.p.dates += 1;
                self.dlo.lower(x, pos);
                self.dhi.higher(x, pos);
            }
            Kind::Text => self.p.texts += 1,
        }
        let len = v.chars().count() as f64;
        self.short.lower(len, pos);
        self.long.higher(len, pos);
    }

    /// The chunks' accumulators (in row order) as the column's profile.
    fn finish(parts: Vec<ProfAcc>, st: &State, ids: &[RowId], col: usize) -> Option<ColProfile> {
        // In order: on ties the earlier chunk's value stays, as a single pass keeps the first.
        let mut it = parts.into_iter();
        let mut acc = it.next()?;
        let mut sets = Vec::new();
        for b in it {
            let (p, q) = (&mut acc.p, &b.p);
            p.filled += q.filled; p.empty += q.empty; p.nums += q.nums; p.dates += q.dates; p.texts += q.texts;
            p.sum += q.sum; p.cnt += q.cnt;
            for (x, y, lo) in [(&mut acc.nlo, b.nlo, true), (&mut acc.nhi, b.nhi, false), (&mut acc.dlo, b.dlo, true), (&mut acc.dhi, b.dhi, false), (&mut acc.short, b.short, true), (&mut acc.long, b.long, false)] {
                if y.pos != u32::MAX { if lo { x.lower(y.key, y.pos) } else { x.higher(y.key, y.pos) } }
            }
            sets.push(b.set);
        }
        sets.push(std::mem::replace(&mut acc.set, Sharded(Vec::new())));
        acc.p.distinct = Sharded::merge(sets).iter().map(|c| c.ents.len() as u64).sum();
        let mut tmp = Vec::new();
        let cell = |b: Best, tmp: &mut Vec<u8>| (b.pos != u32::MAX).then(|| (b.key, st.with_cell(ids[b.pos as usize], col, tmp, |v| v.trim().to_string())));
        let mut p = acc.p;
        match p.kind() {
            Some(Kind::Number) => { p.min = cell(acc.nlo, &mut tmp); p.max = cell(acc.nhi, &mut tmp); }
            Some(Kind::Date) => { p.min = cell(acc.dlo, &mut tmp); p.max = cell(acc.dhi, &mut tmp); }
            _ => {}
        }
        p.short = cell(acc.short, &mut tmp).map(|x| x.1);
        p.long = cell(acc.long, &mut tmp).map(|x| x.1);
        Some(p)
    }
}

pub fn profile_col(st: &State, ids: &[RowId], col: usize, cancel: &AtomicBool) -> Option<ColProfile> {
    let parts = chunked(ids.len(), cancel, ProfAcc::new, |a, p| {
        let mut tmp = std::mem::take(&mut a.tmp);
        st.with_cell(ids[p], col, &mut tmp, |v| a.add(v, p as u32));
        a.tmp = tmp;
    })?;
    ProfAcc::finish(parts, st, ids, col)
}

/// The profiles of columns `cols` (ascending) in one pass over the rows: each record
/// read and split once for all of them, instead of once per column — a big file's
/// profile is bound by reading its records. Their distinct values are held together.
pub fn profile_cols(st: &State, ids: &[RowId], cols: &[usize], cancel: &AtomicBool) -> Option<Vec<ColProfile>> {
    if cols.is_empty() { return Some(Vec::new()); }
    // Each record split once for all of them, moved or edited columns alike.
    let parts = chunked(ids.len(), cancel, || cols.iter().map(|_| ProfAcc::new()).collect::<Vec<_>>(), |accs, p| {
        st.visit_cols(ids[p], cols, |k, v| accs[k].add(v, p as u32));
    })?;
    // Chunk-major → column-major.
    let mut by: Vec<Vec<ProfAcc>> = cols.iter().map(|_| Vec::with_capacity(parts.len())).collect();
    for part in parts {
        for (k, acc) in part.into_iter().enumerate() { by[k].push(acc); }
    }
    by.into_iter().zip(cols).map(|(parts, &c)| ProfAcc::finish(parts, st, ids, c)).collect()
}

/// Of rows `0..n` (row `p` is `id(p)`), the first whose number in `col` is closest to `x`
/// (the column panel's "go to"), read in parallel. None if cancelled; Some(None): no number.
pub fn closest(st: &State, n: usize, id: impl Fn(usize) -> RowId + Sync + Send, col: usize, x: f64, cancel: &AtomicBool) -> Option<Option<usize>> {
    let parts = chunked(n, cancel, || (None::<(f64, usize)>, Vec::new()), |(best, tmp), p| {
        st.with_cell(id(p), col, tmp, |s| {
            if let Some(v) = num_cell(s) {
                let d = (v - x).abs();
                if best.is_none_or(|b| d < b.0) { *best = Some((d, p)); }
            }
        });
    })?;
    Some(parts.into_iter().filter_map(|p| p.0).min_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1))).map(|b| b.1))
}

/// The values at fractions `a` ≤ `b`: the second selected among the values
/// right of the first only.
pub fn quantiles(v: &mut [f64], a: f64, b: f64) -> (f64, f64) {
    let at = |p: f64| (p * (v.len() - 1) as f64).round() as usize;
    let (i, j) = (at(a), at(b));
    let (_, x, right) = v.select_nth_unstable_by(i, f64::total_cmp);
    let x = *x;
    if j <= i {
        return (x, x);
    }
    (x, *right.select_nth_unstable_by(j - i - 1, f64::total_cmp).1)
}

// ---------------------------------------------------------------------------
// Numbers as fr-FR writes them

/// `x` as fr-FR writes it, between `min_dec` and `max_dec` decimals:
/// `1 234,5` (narrow no-break spaces between thousands when `group`).
pub fn fmt_num(x: f64, min_dec: usize, max_dec: usize, group: bool) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "∞".into() } else { "-∞".into() };
    }
    let (int, mut frac) = round_dec(x.abs(), max_dec);
    frac.truncate(frac.trim_end_matches('0').len());
    while frac.len() < min_dec.min(max_dec) {
        frac.push('0');
    }
    let mut out = String::with_capacity(int.len() + frac.len() + 8);
    if x < 0.0 && (int.bytes().any(|c| c != b'0') || frac.bytes().any(|c| c != b'0')) {
        out.push('-');
    }
    let n = int.len();
    for (i, c) in int.chars().enumerate() {
        if group && i > 0 && (n - i) % 3 == 0 {
            out.push('\u{202f}');
        }
        out.push(c);
    }
    if !frac.is_empty() {
        out.push(',');
        out.push_str(&frac);
    }
    out
}

/// `x` (≥ 0) to `d` decimals as Intl rounds: its shortest decimal form, half
/// away from zero (2.675 → 2.68, where the binary value 2.67499… gives 2.67).
fn round_dec(x: f64, d: usize) -> (String, String) {
    let s = format!("{x}");
    let (int, frac) = s.split_once('.').unwrap_or((&s, ""));
    if frac.len() <= d {
        return (int.to_string(), frac.to_string());
    }
    let mut digits: Vec<u8> = int.bytes().chain(frac[..d].bytes()).collect();
    if frac.as_bytes()[d] >= b'5' {
        let mut i = digits.len();
        loop {
            if i == 0 {
                digits.insert(0, b'1');
                break;
            }
            i -= 1;
            if digits[i] == b'9' {
                digits[i] = b'0';
            } else {
                digits[i] += 1;
                break;
            }
        }
    }
    let k = digits.len() - d;
    let s = String::from_utf8(digits).unwrap();
    (s[..k].to_string(), s[k..].to_string())
}

/// A count as fr-FR writes it: `1 234 567`.
pub fn fmt_int(n: u64) -> String {
    fmt_num(n as f64, 0, 0, true)
}

/// A share as the charts write it: `60 %`, `2,5 %` under a tenth.
pub fn fmt_pct(x: f64) -> String {
    fmt_num(x * 100.0, 0, if x < 0.1 { 1 } else { 0 }, true) + " %"
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::{Base, OpenOptions};
    use crate::table::Table;
    use std::sync::Arc;

    pub(crate) fn table(s: &str) -> Table {
        Table::new(Arc::new(Base::from_bytes(s.as_bytes().to_vec(), OpenOptions::default())), None)
    }

    pub(crate) fn all(t: &Table) -> Vec<RowId> {
        (0..t.st.len()).map(|p| t.st.data_id(p)).collect()
    }

    const STATUTS: [&str; 4] = ["actif", "vip", "prospect", "inactif"];
    const MONTANTS: [&str; 4] = ["3", "12,5", "1 250,00", "47,10"];

    /// tests/test_totals.py's file.
    fn ventes() -> String {
        let mut s = String::from("id;statut;montant;date;note\n");
        for i in 1..=120 {
            let m = if i == 60 { "n/a" } else { MONTANTS[i % 4] };
            let d = if i % 10 != 0 { format!("2024-{:02}-{:02}", i % 12 + 1, i % 27 + 1) } else { String::new() };
            s += &format!("{i};{};{m};{d};texte {i}\n", STATUTS[i % 4]);
        }
        s
    }

    #[test]
    fn kinds_of_cells() {
        assert_eq!(cell_kind("  "), None);
        assert_eq!(cell_kind("12,5"), Some(Kind::Number));
        assert_eq!(cell_kind("2024-03-15"), Some(Kind::Date));
        assert_eq!(cell_kind("Lyon"), Some(Kind::Text));
        assert_eq!(cell_kind("12 rue"), Some(Kind::Text));
        assert_eq!(num_cell("1 250,00"), Some(1250.0));
    }

    #[test]
    fn formats() {
        assert_eq!(fmt_num(1631.2, 2, 2, true), "1\u{202f}631,20");
        assert_eq!(fmt_num(1234567.0, 0, 0, true), "1\u{202f}234\u{202f}567");
        assert_eq!(fmt_num(-0.001, 0, 2, true), "0");
        assert_eq!(fmt_num(-12.5, 0, 2, false), "-12,5");
        assert_eq!(fmt_num(0.25, 0, 1, true), "0,3");   // half away from zero, as Intl
        assert_eq!(fmt_num(2.675, 2, 2, true), "2,68");
        assert_eq!(fmt_num(9.999, 0, 2, true), "10");
        assert_eq!(fmt_num(999.96, 1, 1, true), "1\u{202f}000,0");
        assert_eq!(fmt_num(5.0, 2, 2, false), "5,00");
        assert_eq!(fmt_num(1e21, 0, 0, true).chars().count(), 22 + 7);   // no exponent
        assert_eq!(fmt_pct(0.6), "60 %");
        assert_eq!(fmt_pct(0.025), "2,5 %");
    }

    #[test]
    fn panel_profile_and_values() {
        let t = table("v;n\n b ;3\na;1\nb;2\n;2\nA;x\nlot 10;4\nlot 2;\n");
        let no = AtomicBool::new(false);
        let ids = all(&t);
        let vc = value_counts(&t.st, &ids, 0, false, &no).unwrap();
        assert_eq!(vc.iter().collect::<Vec<_>>(), vec![(" b ", 1), ("a", 1), ("b", 1), ("", 1), ("A", 1), ("lot 10", 1), ("lot 2", 1)]);
        let by: Vec<&str> = vc.by_value().iter().map(|&i| vc.value(i as usize)).collect();
        assert_eq!(by, vec!["", " b ", "a", "A", "b", "lot 2", "lot 10"]);
        assert_eq!(vc.search(&vc.by_count(), "LOT").len(), 2);
        let p = panel_profile(&vc);
        assert_eq!((p.kind, p.filled, p.empty, p.distinct), (Some(Kind::Text), 6, 1, 6));
        assert_eq!(p.min.unwrap().1, "b");
        assert_eq!(p.max.unwrap().1, "lot 10");
        let vc = value_counts(&t.st, &ids, 1, false, &no).unwrap();
        assert_eq!(vc.count_of("2"), 2);
        assert_eq!(vc.by_count()[0] as usize, 2);   // "2", twice
        let p = panel_profile(&vc);
        // 5 numbers of 6 filled: under 90 %, text.
        assert_eq!(p.kind, Some(Kind::Text));
        let t = table("n;x\n1;a\n2;a\n2;a\n10;a\n");
        let p = panel_profile(&value_counts(&t.st, &all(&t), 0, false, &no).unwrap());
        assert_eq!(p.kind, Some(Kind::Number));
        assert_eq!((p.sum, p.count, p.median), (15.0, 4, Some(2.0)));
        assert_eq!(p.hist.len(), PANEL_BINS);
        assert_eq!(p.hist[0], HistBin { count: 1, first: "1".into(), last: "1".into(), lo: 1.0, hi: 1.0, tail: false });
        assert_eq!(p.hist[3].count, 2);   // floor((2 - 1) / 9 × 28)
        assert_eq!(p.hist[27].first, "10");
        // Dates: the middle one as written, the mean in days (not in YYYYMMDD keys).
        let t = table("d;x\n2024-01-30;a\n2024-02-02;a\n2024-02-03;a\n");
        let p = panel_profile(&value_counts(&t.st, &all(&t), 0, false, &no).unwrap());
        assert_eq!(p.kind, Some(Kind::Date));
        assert_eq!((p.median, p.date_median.as_deref(), p.date_mean.as_deref()), (None, Some("2024-02-02"), Some("2024-02-01")));
        // The bars by time: the last days of January beside the first of February.
        assert_eq!(p.hist.iter().rposition(|b| b.count > 0), Some(27));
        assert_eq!(p.hist[21].count, 1);   // the 2nd, 3 days of 4: floor(3 / 4 × 28)
    }

    #[test]
    fn value_counts_from_a_dictionary_are_the_same() {
        let mut csv = String::from("a,b\n");
        for i in 0..40_000 { csv.push_str(&format!("{},{i}\n", ["Lyon", " Lyon", "Paris", "", "Nice "][i % 5])); }
        let edit = |t: &mut Table| t.set_cells(&[(7, 0, "Brest".into()), (8, 0, "Paris".into())]);
        // Two tables of the same bytes: one without dictionary, one with (the caches are per file).
        let (mut plain, mut fast) = (table(&csv), table(&csv));
        edit(&mut plain);
        edit(&mut fast);
        let no = AtomicBool::new(false);
        crate::colcache::ensure(&fast.st, 0, crate::colcache::Need::Dict, &no).unwrap();
        let ids: Vec<RowId> = all(&plain).into_iter().rev().collect();
        let dump = |t: &Table, trim: bool| value_counts(&t.st, &ids, 0, trim, &no).unwrap().iter().map(|(s, n)| format!("{s:?}={n}")).collect::<Vec<_>>();
        for trim in [false, true] {
            assert!(crate::colcache::get(&plain.st, 0).dict.is_none());
            assert_eq!(dump(&plain, trim), dump(&fast, trim));
        }
    }

    /// A few wild values leave the others their bars; the ends stay true; spread values lose nothing.
    #[test]
    fn far_values_go_to_the_end_bars() {
        let no = AtomicBool::new(false);
        let prof = |csv: &str| { let t = table(csv); panel_profile(&value_counts(&t.st, &all(&t), 0, false, &no).unwrap()) };
        let mut csv = String::from("n;x\n-90000;a\n");
        for i in 0..2000 { csv += &format!("{};a\n", 100 + i % 400); }
        for v in [22_039, 9_000, 15_000] { csv += &format!("{v};a\n"); }
        let p = prof(&csv);
        assert_eq!(p.hist.len(), PANEL_BINS);
        let (a, z) = (&p.hist[0], &p.hist[PANEL_BINS - 1]);
        assert!(a.tail && z.tail);
        assert_eq!((a.count, a.first.as_str(), a.last.as_str()), (1, "-90000", "-90000"));
        assert_eq!((z.count, z.first.as_str(), z.last.as_str(), z.lo, z.hi), (3, "9000", "22039", 9000.0, 22039.0));
        // Every value is in a bar; the others share theirs fairly.
        assert_eq!(p.hist.iter().map(|b| b.count).sum::<u64>(), 2004);
        let body = &p.hist[1..PANEL_BINS - 1];
        assert!(body.iter().all(|b| b.count > 0 && b.count < 200 && !b.tail), "{body:?}");
        assert_eq!((body[0].first.as_str(), body[body.len() - 1].last.as_str()), ("100", "499"));
        // Nothing wild, nothing cut: 1 to 100 evenly, or a normal-looking hump.
        let even: String = std::iter::once("n;x\n".to_string()).chain((1..=100).map(|i| format!("{i};a\n"))).collect();
        assert!(prof(&even).hist.iter().all(|b| !b.tail));
        // Most values alike: the fences are the percentiles, what is past the 99th goes to its bar.
        let mut csv = String::from("n;x\n");
        for i in 0..500 { csv += &format!("{};a\n", if i % 50 == 0 { 2 + i / 50 } else { 1 }); }
        csv += "1000000;a\n";
        let p = prof(&csv);
        assert!(p.hist[PANEL_BINS - 1].tail, "{:?}", p.hist);
        assert_eq!((p.hist[PANEL_BINS - 1].count, p.hist[PANEL_BINS - 1].first.as_str(), p.hist[PANEL_BINS - 1].last.as_str()), (5, "8", "1000000"));
        // All but a few alike, no spread at all: one bar and what is left, nothing cut.
        let mut csv = String::from("n;x\n");
        for _ in 0..999 { csv += "5;a\n"; }
        csv += "7000;a\n";
        assert!(prof(&csv).hist.iter().all(|b| !b.tail));
        // Dates, on the time line: a placeholder from long ago.
        let mut csv = String::from("d;x\n1900-01-01;a\n");
        for i in 0..800 { csv += &format!("2024-{:02}-{:02};a\n", i % 12 + 1, i % 28 + 1); }
        let p = prof(&csv);
        assert!(p.hist[0].tail && !p.hist[PANEL_BINS - 1].tail);
        assert_eq!((p.hist[0].count, p.hist[0].first.as_str()), (1, "1900-01-01"));
        assert_eq!(p.hist[0].lo, crate::sparkline::time_key("1900-01-01").unwrap());
        assert!(p.hist[1].first.starts_with("2024-"));
    }

    /// What a bar says it holds is what a filter on it keeps.
    #[test]
    fn a_range_keeps_what_the_bars_hold() {
        use crate::view::{Keeps, ValuePick};
        let keep = |kind, lo, hi| ValuePick { col: 0, keep: Keeps::Range { kind, lo, hi, label: "x".into() } };
        let k = keep(Kind::Number, 16.0, 120.5);
        assert!(k.test("16") && k.test(" 120.50 € ") && k.test("1 0") == k.test("10"));
        assert!(!k.test("15.99") && !k.test("120.51") && !k.test("") && !k.test("n/a"));
        let (a, z) = (crate::sparkline::time_key("2024-01-01").unwrap(), crate::sparkline::time_key("2024-02-01").unwrap());
        let k = keep(Kind::Date, a, z);
        assert!(k.test("2024-01-31") && k.test("2024-02-01") && !k.test("2024-02-02") && !k.test("3"));
        assert_eq!(k, keep(Kind::Date, a, z));
        assert_ne!(k, keep(Kind::Date, a, z + 1.0));
    }

    #[test]
    fn profile_in_one_pass_is_profile_by_column() {
        let mut t = table("a,b,c,d\n1,\"x, y\",2024-01-02,é\n2,short\n , \"q\"\"q\",2023-12-31,z\n4,x,,\n1.5,yy,2024-01-02,é\n");
        t.set_cells(&[(2, 3, "edited".into()), (3, 0, " 7 ".into())]);
        let ids = all(&t);
        let no = AtomicBool::new(false);
        let by_col: Vec<String> = (0..4).map(|c| format!("{:?}", profile_col(&t.st, &ids, c, &no).unwrap())).collect();
        for cols in [vec![0, 1, 2, 3], vec![1, 3], vec![2]] {
            let one = profile_cols(&t.st, &ids, &cols, &no).unwrap();
            for (p, &c) in one.iter().zip(&cols) { assert_eq!(format!("{p:?}"), by_col[c], "column {c} of {cols:?}"); }
        }
    }

    #[test]
    fn file_profile() {
        let t = table(&ventes());
        let no = AtomicBool::new(false);
        let p = profile(&t.st, &all(&t), &no).unwrap();
        assert_eq!(p[0].kind(), Some(Kind::Number));
        assert!(p[0].unique());
        assert_eq!(p[0].min.as_ref().unwrap().1, "1");
        assert_eq!(p[0].max.as_ref().unwrap().1, "120");
        assert_eq!(p[0].sum, 7260.0);
        assert_eq!((p[1].kind(), p[1].distinct), (Some(Kind::Text), 4));
        assert_eq!(p[1].short.as_deref(), Some("vip"));
        assert_eq!(p[1].long.as_deref(), Some("prospect"));
        assert_eq!((p[3].kind(), p[3].empty), (Some(Kind::Date), 12));
        assert_eq!(p[3].min.as_ref().unwrap().1, "2024-01-01");
        assert_eq!(p[2].kind(), Some(Kind::Number));
        assert_eq!(p[2].texts, 1);
    }

    #[test]
    fn selections() {
        let v: Vec<f64> = (0..1001).map(|i| ((i * 37) % 1001) as f64).collect();
        assert_eq!(quantiles(&mut v.clone(), 0.02, 0.98), (20.0, 980.0));
    }

    #[test]
    fn big_counts_merge_exactly() {
        // Enough rows for many chunks and shards: every count exact, order of first appearance kept.
        // (A title found again in its column would read as data: "flag" over "x".)
        let mut s = String::from("k;flag\n");
        for i in 0..200_000 { s += &format!("v{};x\n", (i * 7919) % 50_000); }
        let t = table(&s);
        let no = AtomicBool::new(false);
        let vc = value_counts(&t.st, &all(&t), 0, true, &no).unwrap();
        assert_eq!(vc.len(), 50_000);
        assert!(vc.iter().all(|(_, n)| n == 4));
        assert_eq!(vc.value(0), "v0");
        assert_eq!(vc.value(1), "v7919");
        let p = profile_col(&t.st, &all(&t), 0, &no).unwrap();
        assert_eq!(p.distinct, 50_000);
    }

    /// Timings on the bench files: `cargo test -p tenet-grid-engine --release perf_stats -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn perf_stats() {
        let dir = std::env::var("TENET_GRID_BENCH").unwrap_or("../benchmark/data".into());
        for name in ["customers-1m.csv", "customers-5m.csv"] {
            let path = std::path::Path::new(&dir).join(name);
            if !path.exists() { eprintln!("{name}: missing"); continue; }
            let t0 = std::time::Instant::now();
            let t = Table::new(Arc::new(Base::open(&path, OpenOptions::default(), None).unwrap()), None);
            eprintln!("{name}: open {:?}, {} rows × {} cols", t0.elapsed(), t.st.len(), t.st.ncols);
            let no = AtomicBool::new(false);
            let ids = all(&t);
            let kinds = crate::view::detect_kinds(&t.st);
            let h = t.st.headers();
            let col = |n: &str| h.iter().position(|x| x == n).unwrap();
            let time = |what: &str, f: &dyn Fn() -> String| { let t0 = std::time::Instant::now(); let r = f(); eprintln!("  {what:<40} {:>9.1} ms  {r}", t0.elapsed().as_secs_f64() * 1e3); };
            for c in ["city", "email", "total_spent"] {
                time(&format!("value_counts {c}"), &|| { let vc = value_counts(&t.st, &ids, col(c), false, &no).unwrap(); format!("{} distinct", vc.len()) });
            }
            let vc = value_counts(&t.st, &ids, col("email"), false, &no).unwrap();
            time("by_count email", &|| format!("{}", vc.by_count().len()));
            time("panel_profile email", &|| format!("{:?}", panel_profile(&vc).kind));
            let vc = value_counts(&t.st, &ids, col("total_spent"), false, &no).unwrap();
            time("panel_profile total_spent", &|| format!("{:?}", panel_profile(&vc).median));
            time("profile (all columns)", &|| { let p = profile(&t.st, &ids, &no).unwrap(); format!("{} cols", p.len()) });
            use crate::sparkline::{spark_base, spark_filtered, refine, Pick, Sample};
            time("spark_base (JS sample)", &|| { let s = spark_base(&t.st, &kinds, Sample::Js, &no).unwrap(); format!("{} rows read", s.s) });
            time("spark_base (every row)", &|| { let s = spark_base(&t.st, &kinds, Sample::All, &no).unwrap(); format!("{} rows read", s.s) });
            let sp = spark_base(&t.st, &kinds, Sample::Js, &no).unwrap();
            let half: Vec<RowId> = ids.iter().copied().filter(|i| i % 3 == 0).collect();
            let lyon: Vec<RowId> = ids.iter().copied().filter(|&id| t.st.cell(id, col("city")) == "Lyon").collect();
            time("spark_filtered (JS sample, Lyon)", &|| { let f = spark_filtered(&t.st, &sp, &lyon, Sample::Js, &no).unwrap(); format!("{} of {}", f.s, f.n) });
            time("spark_filtered (every row, a third)", &|| { let f = spark_filtered(&t.st, &sp, &half, Sample::All, &no).unwrap(); format!("{} of {}", f.s, f.n) });
            let c = col("total_spent");
            time("refine total_spent bars 3..5", &|| format!("{} rows", refine(&t.st, &ids, c, &sp.keep(c, Pick::Bars(3, 5)), &no).unwrap().len()));
            time("heat total_spent", &|| format!("{:?}", crate::look::heat(&t.st, &ids, c, &no).unwrap().unwrap()));
            time("data_bars total_spent", &|| format!("{:?}", crate::look::data_bars(&t.st, &ids, c, &no).unwrap().unwrap()));
            let mut sorted = ids.clone();
            crate::view::sort(&t.st, &mut sorted, &[crate::view::SortKey { col: col("last_name"), desc: false }], &kinds, &no);
            let g = crate::look::StripGeom::new(900.0, 60.0, 28.0, sorted.len(), 0.0);
            time("strip labels (sorted by last_name)", &|| { let k = crate::look::sort_kind(&t.st, col("last_name")); crate::look::strip_labels(&t.st, &sorted, col("last_name"), k, &g.label_rows(sorted.len())).into_iter().map(|x| x.1).collect::<Vec<_>>().join("") });
            time("strip marks (every 7th row)", &|| { let b = crate::look::strip_marks(&sorted, &g, |id| (id % 7 == 0) as u8, &no).unwrap(); format!("{} runs", crate::look::mark_runs(&b).len()) });
            time("rich_cols + pills", &|| { let r = crate::look::rich_cols(&t.st, &kinds); let p = crate::look::pills_from_spark(&sp, &kinds, &r); format!("rich {:?} pills {:?}", r.iter().enumerate().filter_map(|(c, r)| r.as_ref().map(|r| (c, r.clone()))).collect::<Vec<_>>(), p.iter().enumerate().filter(|x| x.1.is_some()).map(|x| &h[x.0]).collect::<Vec<_>>()) });
        }
    }
}
