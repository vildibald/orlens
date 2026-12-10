//! Character-level selection in the log: carets, the highlight runs that
//! draw a selection and the hit-testing that turns a pointer into a caret.
//!
//! A row's selectable text is its timestamp (when shown), a space, then the
//! line; carets are byte offsets into that text.

use std::ops::Range;

use gpui_kit::*;

/// A caret before byte `col` of row `seq`'s selectable text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pos {
    pub seq: u64,
    pub col: usize,
}

impl Pos {
    pub const fn new(seq: u64, col: usize) -> Self {
        Self { seq, col }
    }
}

/// `a` and `b` in order.
pub fn ordered(a: Pos, b: Pos) -> (Pos, Pos) {
    if a <= b { (a, b) } else { (b, a) }
}

/// The bytes of row `seq` (its selectable text `len` bytes long) inside
/// the ordered span `lo..hi`; may be empty.
pub fn row_span(lo: Pos, hi: Pos, seq: u64, len: usize) -> Option<Range<usize>> {
    if seq < lo.seq || seq > hi.seq {
        return None;
    }
    let start = if seq == lo.seq { lo.col.min(len) } else { 0 };
    let end = if seq == hi.seq { hi.col.min(len) } else { len };
    Some(start..end.max(start))
}

/// `range` shifted to start at `offset`, clipped to `0..len`; None when
/// nothing of it is left.
pub fn clip(range: &Range<usize>, offset: usize, len: usize) -> Option<Range<usize>> {
    let start = range.start.max(offset) - offset;
    let end = range.end.saturating_sub(offset).min(len);
    (start < end).then_some(start..end)
}

/// The largest char boundary of `s` at or before `col`.
pub fn floor_boundary(s: &str, col: usize) -> usize {
    let mut col = col.min(s.len());
    while !s.is_char_boundary(col) {
        col -= 1;
    }
    col
}

/// The word (letters, digits, `_`) at caret `col` of `s`; a lone other
/// character is a word of its own.
pub fn word_at(s: &str, col: usize) -> Range<usize> {
    let col = floor_boundary(s, col);
    // At the end, the character before the caret.
    let Some((at, c)) = s[col..]
        .chars()
        .next()
        .map(|c| (col, c))
        .or_else(|| s[..col].char_indices().next_back())
    else {
        return col..col;
    };
    let word = |c: char| c.is_alphanumeric() || c == '_';
    if !word(c) {
        return at..at + c.len_utf8();
    }
    let start = s[..at]
        .char_indices()
        .rev()
        .take_while(|&(_, c)| word(c))
        .last()
        .map_or(at, |(i, _)| i);
    let end = s[at..]
        .char_indices()
        .find(|&(_, c)| !word(c))
        .map_or(s.len(), |(i, _)| at + i);
    start..end
}

/// `search` (sorted, disjoint) with `sel` laid over it in `style`, still
/// sorted and disjoint as `StyledText` wants them.
pub fn overlay(
    search: Vec<(Range<usize>, HighlightStyle)>,
    sel: Option<Range<usize>>,
    style: HighlightStyle,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let Some(sel) = sel.filter(|r| !r.is_empty()) else {
        return search;
    };
    let mut out = Vec::with_capacity(search.len() + 2);
    let mut placed = false;
    for (r, st) in search {
        if r.end <= sel.start {
            out.push((r, st));
            continue;
        }
        if !placed {
            if r.start < sel.start {
                out.push((r.start..sel.start, st));
            }
            out.push((sel.clone(), style));
            placed = true;
        }
        if r.end > sel.end {
            out.push((r.start.max(sel.end)..r.end, st));
        }
    }
    if !placed {
        out.push((sel, style));
    }
    out
}

/// The caret in `layout`'s text closest to `pos`; a point above, below or
/// beside the text lands on the nearest line, at its start or end.
pub fn hit(layout: &TextLayout, pos: Point<Pixels>) -> usize {
    if layout.len() == 0 {
        return 0;
    }
    let b = layout.bounds();
    let y = pos.y.clamp(b.top(), (b.bottom() - px(1.)).max(b.top()));
    let lines = layout.line_layouts();
    let ix = if let [line] = lines.as_slice() {
        let local = point(pos.x - b.left(), y - b.top());
        line.closest_index_for_position(local, layout.line_height())
    } else {
        layout.index_for_position(point(pos.x, y))
    };
    ix.unwrap_or_else(|ix| ix).min(layout.len())
}

#[cfg(test)]
mod tests {
    use std::ops::Range;

    use gpui_kit::{FontWeight, HighlightStyle};

    use super::{Pos, clip, ordered, overlay, row_span, word_at};

    #[test]
    fn rows_of_a_span() {
        let (lo, hi) = ordered(Pos::new(7, 2), Pos::new(5, 3));
        assert_eq!((lo, hi), (Pos::new(5, 3), Pos::new(7, 2)));
        assert_eq!(row_span(lo, hi, 4, 10), None);
        assert_eq!(row_span(lo, hi, 5, 10), Some(3..10));
        assert_eq!(row_span(lo, hi, 6, 10), Some(0..10));
        assert_eq!(row_span(lo, hi, 7, 10), Some(0..2));
        assert_eq!(row_span(lo, hi, 8, 10), None);
        // A caret past the end (select all) stops at the end.
        let all = (Pos::new(1, 0), Pos::new(1, usize::MAX));
        assert_eq!(row_span(all.0, all.1, 1, 4), Some(0..4));
        // A caret past a short line's end selects nothing of it.
        assert_eq!(row_span(Pos::new(1, 9), Pos::new(2, 0), 1, 4), Some(4..4));
    }

    #[test]
    fn clips_to_a_part() {
        // A 4-byte timestamp, a space, then a 6-byte line from 5.
        assert_eq!(clip(&(2..8), 0, 4), Some(2..4));
        assert_eq!(clip(&(2..8), 5, 6), Some(0..3));
        assert_eq!(clip(&(4..5), 5, 6), None);
        assert_eq!(clip(&(0..3), 5, 6), None);
    }

    #[test]
    fn words() {
        let s = "level=info msg=\"héllo_wörld\" x";
        let at = |w: &str| s.find(w).unwrap();
        assert_eq!(&s[word_at(s, 2)], "level");
        assert_eq!(&s[word_at(s, 5)], "=");
        assert_eq!(&s[word_at(s, at("llo"))], "héllo_wörld");
        assert_eq!(&s[word_at(s, s.len())], "x");
        assert_eq!(&s[word_at(s, at("é") + 1)], "héllo_wörld");
        assert_eq!(word_at("", 0), 0..0);
    }

    #[test]
    #[allow(clippy::single_range_in_vec_init)]
    fn overlays_a_selection_on_matches() {
        let m = HighlightStyle {
            font_weight: Some(FontWeight::BOLD),
            ..HighlightStyle::default()
        };
        let s = HighlightStyle {
            font_weight: Some(FontWeight::LIGHT),
            ..HighlightStyle::default()
        };
        let runs = |search: Vec<Range<usize>>, sel: Option<Range<usize>>| {
            overlay(search.into_iter().map(|r| (r, m)).collect(), sel, s)
                .into_iter()
                .map(|(r, st)| (r, st == s))
                .collect::<Vec<_>>()
        };
        assert_eq!(runs(vec![0..2], None), [(0..2, false)]);
        assert_eq!(runs(vec![0..2], Some(3..3)), [(0..2, false)]);
        assert_eq!(
            runs(vec![0..2, 4..8, 10..12], Some(5..6)),
            [
                (0..2, false),
                (4..5, false),
                (5..6, true),
                (6..8, false),
                (10..12, false)
            ]
        );
        assert_eq!(
            runs(vec![0..4, 6..9], Some(2..7)),
            [(0..2, false), (2..7, true), (7..9, false)]
        );
        assert_eq!(runs(vec![0..2], Some(3..5)), [(0..2, false), (3..5, true)]);
        assert_eq!(runs(vec![6..8], Some(3..5)), [(3..5, true), (6..8, false)]);
        assert_eq!(runs(vec![3..4], Some(2..5)), [(2..5, true)]);
    }
}
