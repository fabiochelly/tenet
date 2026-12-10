//! Blocks: the run of non-blank rows around a row, up to the blank line above and the blank
//! line below (a paragraph of a text file, a group of rows between empty ones).

use crate::table::{RowId, State};
use std::sync::atomic::{AtomicBool, Ordering};

/// Every cell of the row empty, or only spaces.
pub fn blank_row(st: &State, id: RowId, tmp: &mut Vec<u8>) -> bool {
    (0..st.ncols.max(1)).all(|c| st.with_cell(id, c, tmp, |s| s.trim().is_empty()))
}

/// The block around position `at` of `n` rows, first and last inclusive: from it up and down
/// to the rows before the nearest blank ones (or the ends). None on a blank row, or cancelled.
pub fn block_at(n: usize, at: usize, mut blank: impl FnMut(usize) -> bool, cancel: &AtomicBool) -> Option<(usize, usize)> {
    if at >= n || blank(at) { return None; }
    let mut start = at;
    while start > 0 && !blank(start - 1) {
        start -= 1;
        if start % 65_536 == 0 && cancel.load(Ordering::Relaxed) { return None; }
    }
    let mut end = at;
    while end + 1 < n && !blank(end + 1) {
        end += 1;
        if end % 65_536 == 0 && cancel.load(Ordering::Relaxed) { return None; }
    }
    Some((start, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str, line: usize) -> Option<(usize, usize)> {
        let lines: Vec<&str> = text.split('\n').collect();
        block_at(lines.len(), line, |i| lines[i].trim().is_empty(), &AtomicBool::new(false))
    }

    #[test]
    fn up_to_the_blank_lines() {
        let t = "a\nb\n\nc\nd\ne\n  \nf";
        assert_eq!(at(t, 0), Some((0, 1)));
        assert_eq!(at(t, 1), Some((0, 1)));
        for l in 3..=5 { assert_eq!(at(t, l), Some((3, 5)), "line {l}"); }
        // A line of spaces is blank too.
        assert_eq!(at(t, 7), Some((7, 7)));
    }

    #[test]
    fn on_a_blank_line_or_past_the_end_nothing() {
        let t = "a\n\nb";
        assert_eq!(at(t, 1), None);
        assert_eq!(at(t, 9), None);
    }

    #[test]
    fn no_blank_line_the_whole_file() {
        assert_eq!(at("a\nb\nc", 1), Some((0, 2)));
    }
}
