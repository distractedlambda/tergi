//! Searching the text, a line at a time.
//!
//! A pager's text can be large and can keep growing, so a search doesn't
//! list its matches ahead of time, as terdown's does. It finds the next
//! one from a place when it's asked for, and drawing finds the ones on
//! screen, line by line. A match doesn't go past the end of a line.

use std::ops::Range;

use super::text::Text;

/// A match: its line, and its bytes in the line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub line: usize,
    pub bytes: Range<usize>,
}

/// What the reader searched for.
#[derive(Debug, Clone)]
pub struct Search {
    /// The text to find, as typed.
    pub query: String,
    /// Whether the search goes up the text, as after `?`. `n` goes on the
    /// same way, and `N` the other way.
    pub back: bool,
    /// The match the search is at, which stands out from the others.
    pub current: Option<Hit>,
    /// Whether it ignores case, which it does unless the query has a
    /// capital letter in it, as with vim's 'smartcase'.
    fold: bool,
    /// The query, in lowercase if `fold`.
    needle: String,
}

impl Search {
    pub fn new(query: String, back: bool) -> Search {
        let fold = !query.chars().any(char::is_uppercase);
        let needle = if fold {
            query.to_lowercase()
        } else {
            query.clone()
        };
        Search {
            query,
            back,
            current: None,
            fold,
            needle,
        }
    }

    /// The matches in `line`, in order, as byte ranges. They don't
    /// overlap.
    pub fn in_line(&self, line: &str) -> Vec<Range<usize>> {
        let mut out = Vec::new();
        self.find(line, &mut Folded::default(), &mut out);
        out
    }

    fn find(&self, line: &str, folded: &mut Folded, out: &mut Vec<Range<usize>>) {
        out.clear();
        if self.needle.is_empty() {
            return;
        }
        if !self.fold {
            out.extend(
                line.match_indices(self.needle.as_str())
                    .map(|(i, m)| i..i + m.len()),
            );
            return;
        }
        // Lowercase ASCII is as long as the text it comes from, so the
        // matches are where they are in the line.
        if line.is_ascii() {
            folded.text.clear();
            folded.text.push_str(line);
            folded.text.make_ascii_lowercase();
            out.extend(
                folded
                    .text
                    .match_indices(self.needle.as_str())
                    .map(|(i, m)| i..i + m.len()),
            );
            return;
        }
        folded.fold(line);
        for (i, m) in folded.text.match_indices(self.needle.as_str()) {
            out.push(folded.source(i)..folded.source_end(i + m.len()));
        }
    }

    /// The match to go to next, up the text if `back`, and whether the
    /// search went past an end and on from the other. It goes on from
    /// `from`, the match it's at, if that's on screen, and otherwise from
    /// the screen, the lines in `rows`: down from its top line, or up from
    /// its bottom one, so that a match on screen comes first. This is how
    /// terdown's `search::next` goes too.
    pub fn next(
        &self,
        text: &Text,
        from: Option<&Hit>,
        back: bool,
        rows: Range<usize>,
    ) -> Option<(Hit, bool)> {
        let n = text.len();
        if n == 0 || self.needle.is_empty() {
            return None;
        }
        let from = from.filter(|h| rows.contains(&h.line) && h.line < n);
        let mut folded = Folded::default();
        let mut found = Vec::new();
        let mut matches = |line: usize, found: &mut Vec<Range<usize>>| {
            self.find(text.line(line), &mut folded, found);
        };
        let hit = |line: usize, bytes: &Range<usize>| Hit {
            line,
            bytes: bytes.clone(),
        };
        if back {
            let start = from.map_or(rows.end.min(n).saturating_sub(1), |h| h.line);
            for line in (0..=start).rev() {
                matches(line, &mut found);
                let before = |m: &&Range<usize>| {
                    from.is_none_or(|h| line < h.line || m.start < h.bytes.start)
                };
                if let Some(m) = found.iter().rfind(before) {
                    return Some((hit(line, m), false));
                }
            }
            for line in (start..n).rev() {
                matches(line, &mut found);
                if let Some(m) = found.last() {
                    return Some((hit(line, m), true));
                }
            }
        } else {
            let start = from.map_or(rows.start, |h| h.line);
            for line in start..n {
                matches(line, &mut found);
                let after = |m: &&Range<usize>| {
                    from.is_none_or(|h| line > h.line || m.start > h.bytes.start)
                };
                if let Some(m) = found.iter().find(after) {
                    return Some((hit(line, m), false));
                }
            }
            for line in 0..=start.min(n - 1) {
                matches(line, &mut found);
                if let Some(m) = found.first() {
                    return Some((hit(line, m), true));
                }
            }
        }
        None
    }
}

/// A line in lowercase, and where each character of it came from.
#[derive(Default)]
struct Folded {
    text: String,
    /// For each character of the line, where its lowercase starts in
    /// `text`, and where it is in the line.
    chars: Vec<(usize, usize)>,
    /// The length of the line.
    len: usize,
}

impl Folded {
    fn fold(&mut self, line: &str) {
        self.text.clear();
        self.chars.clear();
        self.len = line.len();
        for (i, c) in line.char_indices() {
            self.chars.push((self.text.len(), i));
            self.text.extend(c.to_lowercase());
        }
    }

    /// Where the character of the line that byte `at` of the lowercase
    /// comes from starts.
    fn source(&self, at: usize) -> usize {
        let i = self.chars.partition_point(|&(f, _)| f <= at);
        self.chars[i.saturating_sub(1)].1
    }

    /// Where the character of the line ends whose lowercase ends at byte
    /// `at`, or goes on past it.
    fn source_end(&self, at: usize) -> usize {
        let i = self.chars.partition_point(|&(f, _)| f < at);
        self.chars.get(i).map_or(self.len, |&(_, s)| s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(line: usize, bytes: Range<usize>) -> Hit {
        Hit { line, bytes }
    }

    #[test]
    fn ignores_case_unless_the_query_has_capitals() {
        let found = |query: &str, line: &str| -> Vec<(usize, usize)> {
            let s = Search::new(query.into(), false);
            s.in_line(line).iter().map(|r| (r.start, r.end)).collect()
        };
        let line = "Rust and rust, RUST.";
        assert_eq!(found("rust", line), [(0, 4), (9, 13), (15, 19)]);
        assert_eq!(found("Rust", line), [(0, 4)]);
        // Letters whose lowercase is longer still find their place.
        assert_eq!(found("ankara", "İstanbul and Ankara"), [(14, 20)]);
        assert_eq!(found("i\u{307}s", "İstanbul"), [(0, 3)]);
        // Matches don't overlap.
        assert_eq!(found("aa", "aaaaa"), [(0, 2), (2, 4)]);
        assert!(found("", "a").is_empty());
    }

    #[test]
    fn goes_on_from_the_current_match_or_the_screen() {
        let lines: Vec<String> = (0..50)
            .map(|i| match i {
                2 => "x".into(),
                5 => "x   x".into(),
                20 | 40 => "  x".into(),
                _ => "-".into(),
            })
            .collect();
        let text = Text::whole(lines.join("\n").as_bytes(), 4);
        let s = Search::new("x".into(), false);
        let next = |from: Option<Hit>, back, rows| s.next(&text, from.as_ref(), back, rows);
        // With no current match, from the top of the screen down, or the
        // bottom up.
        assert_eq!(next(None, false, 0..10), Some((hit(2, 0..1), false)));
        assert_eq!(next(None, false, 3..13), Some((hit(5, 0..1), false)));
        assert_eq!(next(None, true, 3..13), Some((hit(5, 4..5), false)));
        assert_eq!(next(None, true, 0..2), Some((hit(40, 2..3), true)));
        assert_eq!(next(None, false, 41..51), Some((hit(2, 0..1), true)));
        // A current match on screen goes on to the next one, in the same
        // line too.
        let at = || Some(hit(5, 0..1));
        assert_eq!(next(at(), false, 0..10), Some((hit(5, 4..5), false)));
        assert_eq!(next(at(), true, 0..10), Some((hit(2, 0..1), false)));
        // Off screen, it doesn't count.
        assert_eq!(next(at(), false, 10..20), Some((hit(20, 2..3), false)));
        let last = || Some(hit(40, 2..3));
        assert_eq!(next(last(), false, 35..45), Some((hit(2, 0..1), true)));
        assert_eq!(
            next(Some(hit(2, 0..1)), true, 0..10),
            Some((hit(40, 2..3), true))
        );
        // The only match comes round to itself.
        let text = Text::whole(b"a\nx\nb", 4);
        let one = Some(hit(1, 0..1));
        assert_eq!(
            s.next(&text, one.as_ref(), false, 0..3),
            Some((hit(1, 0..1), true))
        );
        assert_eq!(
            s.next(&text, one.as_ref(), true, 0..3),
            Some((hit(1, 0..1), true))
        );
        assert_eq!(
            Search::new("y".into(), false).next(&text, None, false, 0..3),
            None
        );
        assert_eq!(s.next(&Text::default(), None, false, 0..3), None);
    }
}
