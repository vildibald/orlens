//! The Logs tab's lines: a ring buffer capped by line count and bytes, and
//! the search matches in it.
//!
//! Every line gets a sequence number that never changes, so matches and the
//! active match stay valid while old lines are evicted.

use std::collections::VecDeque;
use std::ops::Range;

use gpui_kit::SharedString;
use k8s_openapi::jiff::Timestamp;

use crate::backend::logs::RawLine;

/// Default caps: whichever is reached first evicts the oldest lines.
pub const MAX_LINES: usize = 50_000;
pub const MAX_BYTES: usize = 32 * 1024 * 1024;

pub struct LogLine {
    pub ts: Option<Timestamp>,
    pub text: SharedString,
}

impl LogLine {
    /// What the line costs against [`LogBuffer`]'s byte cap.
    fn cost(&self) -> usize {
        self.text.len() + size_of::<Self>()
    }
}

/// Search text: case-insensitive (ASCII) unless it has an uppercase letter.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    needle: String,
    case_sensitive: bool,
}

impl Query {
    pub fn new(text: &str) -> Self {
        Self {
            needle: text.to_owned(),
            case_sensitive: text.chars().any(char::is_uppercase),
        }
    }

    pub const fn is_empty(&self) -> bool {
        self.needle.is_empty()
    }

    /// Byte ranges of the non-overlapping matches in `hay`.
    pub fn ranges(&self, hay: &str) -> Vec<Range<usize>> {
        let (h, n) = (hay.as_bytes(), self.needle.as_bytes());
        let mut out = Vec::new();
        if n.is_empty() || n.len() > h.len() {
            return out;
        }
        let mut i = 0;
        while i + n.len() <= h.len() {
            let w = &h[i..i + n.len()];
            let hit = if self.case_sensitive {
                w == n
            } else {
                w.eq_ignore_ascii_case(n)
            };
            // Non-ASCII bytes compare exactly and `n` starts on a char, so
            // a hit starts and ends on char boundaries.
            if hit {
                out.push(i..i + n.len());
                i += n.len();
            } else {
                i += 1;
            }
        }
        out
    }

    fn hits(&self, hay: &str) -> bool {
        if self.case_sensitive {
            hay.contains(&self.needle)
        } else {
            !self.ranges(hay).is_empty()
        }
    }
}

pub struct LogBuffer {
    lines: VecDeque<LogLine>,
    /// Sequence number of `lines[0]`.
    first_seq: u64,
    bytes: usize,
    max_lines: usize,
    max_bytes: usize,
    query: Query,
    /// Sequence numbers of lines matching `query`, ascending.
    matches: VecDeque<u64>,
    /// After a reconnect from `since_time`: lines older than the timestamp,
    /// and the first `n` lines at it, are already here and get dropped.
    resume: Option<(Timestamp, usize)>,
    /// Sequence number of the longest line (by bytes), which sets how far
    /// unwrapped rows scroll sideways.
    longest: Option<u64>,
}

impl Default for LogBuffer {
    fn default() -> Self {
        Self::new(MAX_LINES, MAX_BYTES)
    }
}

/// What a [`LogBuffer::push`] changed: lines appended at the end, lines
/// evicted from the front.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pushed {
    pub added: usize,
    pub evicted: usize,
}

impl LogBuffer {
    pub fn new(max_lines: usize, max_bytes: usize) -> Self {
        Self {
            lines: VecDeque::new(),
            first_seq: 0,
            bytes: 0,
            max_lines: max_lines.max(1),
            max_bytes,
            query: Query::default(),
            matches: VecDeque::new(),
            resume: None,
            longest: None,
        }
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn get(&self, ix: usize) -> Option<&LogLine> {
        self.lines.get(ix)
    }

    pub const fn query(&self) -> &Query {
        &self.query
    }

    pub const fn seq(&self, ix: usize) -> u64 {
        self.first_seq + ix as u64
    }

    /// Index of the line numbered `seq`, if it is still here.
    pub fn index_of(&self, seq: u64) -> Option<usize> {
        let ix = usize::try_from(seq.checked_sub(self.first_seq)?).ok()?;
        (ix < self.lines.len()).then_some(ix)
    }

    /// Index of the longest line.
    pub fn longest(&self) -> Option<usize> {
        self.index_of(self.longest?)
    }

    pub const fn matches(&self) -> &VecDeque<u64> {
        &self.matches
    }

    /// Append `raw`, evicting the oldest lines past either cap.
    pub fn push(&mut self, raw: Vec<RawLine>) -> Pushed {
        let old_len = self.lines.len();
        let mut added = 0;
        for r in raw {
            if self.skip_resumed(&r) {
                continue;
            }
            let line = LogLine {
                ts: r.ts,
                text: r.text.into(),
            };
            let seq = self.seq(self.lines.len());
            if !self.query.is_empty() && self.query.hits(&line.text) {
                self.matches.push_back(seq);
            }
            let longer = self
                .longest
                .and_then(|l| self.index_of(l))
                .is_none_or(|ix| line.text.len() > self.lines[ix].text.len());
            if longer {
                self.longest = Some(seq);
            }
            self.bytes += line.cost();
            self.lines.push_back(line);
            added += 1;
        }
        let mut evicted = 0;
        while self.lines.len() > self.max_lines
            || (self.bytes > self.max_bytes && self.lines.len() > 1)
        {
            let Some(old) = self.lines.pop_front() else {
                break;
            };
            self.bytes -= old.cost();
            self.first_seq += 1;
            evicted += 1;
        }
        while self.matches.front().is_some_and(|s| *s < self.first_seq) {
            self.matches.pop_front();
        }
        if self.longest.is_some_and(|s| s < self.first_seq) {
            self.longest = self
                .lines
                .iter()
                .enumerate()
                .max_by_key(|(_, l)| l.text.len())
                .map(|(ix, _)| self.seq(ix));
        }
        // Lines evicted in the same push they arrived in were never shown.
        let old_evicted = evicted.min(old_len);
        Pushed {
            added: added - (evicted - old_evicted),
            evicted: old_evicted,
        }
    }

    /// Whether `r` is a line already here, re-sent after a reconnect.
    fn skip_resumed(&mut self, r: &RawLine) -> bool {
        let Some((at, left)) = &mut self.resume else {
            return false;
        };
        match r.ts {
            Some(ts) if ts < *at => true,
            Some(ts) if ts == *at && *left > 0 => {
                *left -= 1;
                true
            }
            _ => {
                self.resume = None;
                false
            }
        }
    }

    /// Get ready for a reconnect that asks for lines since the last line's
    /// timestamp; returns that timestamp. Lines already here are dropped
    /// when they come again.
    pub fn begin_resume(&mut self) -> Option<Timestamp> {
        let last = self.lines.iter().rev().find_map(|l| l.ts)?;
        let at_last = self
            .lines
            .iter()
            .rev()
            .take_while(|l| l.ts.is_none_or(|t| t == last))
            .filter(|l| l.ts == Some(last))
            .count();
        self.resume = Some((last, at_last));
        Some(last)
    }

    /// Search for `text`, replacing the matches.
    pub fn set_query(&mut self, text: &str) {
        let q = Query::new(text);
        if q == self.query {
            return;
        }
        self.query = q;
        self.matches.clear();
        if self.query.is_empty() {
            return;
        }
        for (ix, l) in self.lines.iter().enumerate() {
            if self.query.hits(&l.text) {
                self.matches.push_back(self.first_seq + ix as u64);
            }
        }
    }

    /// Drop every line; sequence numbers keep counting.
    pub fn clear(&mut self) {
        self.first_seq += self.lines.len() as u64;
        self.lines.clear();
        self.matches.clear();
        self.bytes = 0;
        self.resume = None;
        self.longest = None;
    }

    /// The match after (`forward`) or before `from`, wrapping around;
    /// the first or last match without `from`.
    pub fn next_match(&self, from: Option<u64>, forward: bool) -> Option<u64> {
        let (first, last) = (*self.matches.front()?, *self.matches.back()?);
        let Some(from) = from else {
            return Some(if forward { first } else { last });
        };
        let pos = self.matches.partition_point(|s| *s <= from);
        if forward {
            Some(self.matches.get(pos).copied().unwrap_or(first))
        } else {
            let before = self.matches.partition_point(|s| *s < from);
            Some(if before == 0 {
                last
            } else {
                self.matches[before - 1]
            })
        }
    }

    /// 1-based position of `seq` among the matches.
    pub fn match_position(&self, seq: u64) -> Option<usize> {
        self.matches.binary_search(&seq).ok().map(|i| i + 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(text: &str) -> RawLine {
        RawLine {
            ts: None,
            text: text.to_owned(),
        }
    }

    fn at(secs: i64, text: &str) -> RawLine {
        RawLine {
            ts: Some(Timestamp::from_second(secs).unwrap()),
            text: text.to_owned(),
        }
    }

    fn texts(b: &LogBuffer) -> Vec<String> {
        (0..b.len())
            .map(|i| b.get(i).unwrap().text.to_string())
            .collect()
    }

    #[test]
    fn line_cap_evicts_oldest_and_keeps_seq() {
        let mut b = LogBuffer::new(3, usize::MAX);
        assert_eq!(
            b.push(vec![raw("a"), raw("b")]),
            Pushed {
                added: 2,
                evicted: 0
            }
        );
        assert_eq!(
            b.push(vec![raw("c"), raw("d")]),
            Pushed {
                added: 2,
                evicted: 1
            }
        );
        assert_eq!(texts(&b), ["b", "c", "d"]);
        assert_eq!(b.seq(0), 1);
        assert_eq!(b.index_of(3), Some(2));
        assert_eq!(b.index_of(0), None);
        assert_eq!(b.index_of(4), None);
    }

    #[test]
    fn byte_cap_evicts_but_keeps_one_line() {
        let cost = "x".repeat(100).len() + size_of::<LogLine>();
        let mut b = LogBuffer::new(usize::MAX, cost * 2);
        b.push(vec![raw(&"x".repeat(100)); 5]);
        assert_eq!(b.len(), 2);
        let mut b = LogBuffer::new(usize::MAX, 1);
        b.push(vec![raw("too big"), raw("still too big")]);
        assert_eq!(texts(&b), ["still too big"]);
    }

    #[test]
    fn push_bigger_than_cap() {
        let mut b = LogBuffer::new(2, usize::MAX);
        b.push(vec![raw("a")]);
        let p = b.push(vec![raw("b"), raw("c"), raw("d")]);
        assert_eq!(texts(&b), ["c", "d"]);
        assert_eq!(
            p,
            Pushed {
                added: 2,
                evicted: 1
            }
        );
    }

    #[test]
    fn incremental_and_full_matching_agree() {
        let lines = ["Error one", "ok", "an error", "ERROR", "fine"];
        let mut inc = LogBuffer::new(10, usize::MAX);
        inc.set_query("error");
        inc.push(lines.iter().map(|l| raw(l)).collect());
        let mut full = LogBuffer::new(10, usize::MAX);
        full.push(lines.iter().map(|l| raw(l)).collect());
        full.set_query("error");
        assert_eq!(inc.matches(), full.matches());
        assert_eq!(Vec::from(full.matches().clone()), [0, 2, 3]);
        // Smart case.
        full.set_query("ERROR");
        assert_eq!(Vec::from(full.matches().clone()), [3]);
    }

    #[test]
    fn eviction_drops_matches() {
        let mut b = LogBuffer::new(2, usize::MAX);
        b.set_query("x");
        b.push(vec![raw("x1"), raw("y"), raw("x2")]);
        assert_eq!(Vec::from(b.matches().clone()), [2]);
    }

    #[test]
    fn match_navigation_wraps() {
        let mut b = LogBuffer::new(10, usize::MAX);
        b.push(vec![raw("a"), raw("b"), raw("a"), raw("c"), raw("a")]);
        b.set_query("a");
        assert_eq!(b.next_match(None, true), Some(0));
        assert_eq!(b.next_match(None, false), Some(4));
        assert_eq!(b.next_match(Some(0), true), Some(2));
        assert_eq!(b.next_match(Some(4), true), Some(0));
        assert_eq!(b.next_match(Some(0), false), Some(4));
        assert_eq!(b.next_match(Some(3), false), Some(2));
        assert_eq!(b.match_position(2), Some(2));
    }

    #[test]
    fn ranges_are_char_safe() {
        let q = Query::new("é");
        assert_eq!(q.ranges("aéé"), [1..3, 3..5]);
        let q = Query::new("ab");
        assert_eq!(q.ranges("xAbaBab"), [1..3, 3..5, 5..7]);
    }

    #[test]
    fn resume_skips_resent_lines() {
        let mut b = LogBuffer::new(10, usize::MAX);
        b.push(vec![at(1, "a"), at(2, "b"), at(2, "c")]);
        assert_eq!(b.begin_resume(), Some(Timestamp::from_second(2).unwrap()));
        // The API resends from second 2 (it rounds since_time down).
        b.push(vec![
            at(1, "a"),
            at(2, "b"),
            at(2, "c"),
            at(2, "d"),
            at(3, "e"),
        ]);
        assert_eq!(texts(&b), ["a", "b", "c", "d", "e"]);
    }

    #[test]
    fn tracks_longest_through_eviction() {
        let mut b = LogBuffer::new(3, usize::MAX);
        b.push(vec![raw("long line"), raw("a"), raw("bb")]);
        assert_eq!(b.longest(), Some(0));
        b.push(vec![raw("c")]);
        assert_eq!(texts(&b), ["a", "bb", "c"]);
        assert_eq!(b.longest(), Some(1));
    }

    #[test]
    fn clear_keeps_counting() {
        let mut b = LogBuffer::new(10, usize::MAX);
        b.push(vec![raw("a"), raw("b")]);
        b.clear();
        b.push(vec![raw("c")]);
        assert_eq!(b.seq(0), 2);
    }
}
