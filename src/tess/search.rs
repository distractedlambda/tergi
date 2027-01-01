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

    /// The matches in `line` that start before byte `end`, in order, as
    /// byte ranges. They don't overlap. There may be some that start later
    /// too.
    pub fn in_line(&self, line: &str, end: usize) -> Vec<Range<usize>> {
        // A character takes up to four bytes, and its lowercase at least
        // one, so a match that starts before `end` ends before this.
        let end = end.saturating_add(4 * self.needle.len());
        let line = &line[..line.ceil_char_boundary(end)];
        let mut out = Vec::new();
        self.find(line, &mut Folded::default(), &mut out);
        out
    }

    /// Whether `text`, which had no match in its first `old` bytes, has one
    /// now that more has come. It only looks at what's new, and at the end
    /// of the old text, where a match may start.
    pub fn arrived(&self, text: &str, old: usize) -> bool {
        // As in `in_line`, a match takes up to four times its bytes in
        // lowercase.
        let from = old.saturating_sub(4 * self.needle.len());
        let mut folded = Folded::default();
        let mut found = Vec::new();
        text[text.floor_char_boundary(from)..]
            .split('\n')
            .any(|line| {
                self.find(line, &mut folded, &mut found);
                !found.is_empty()
            })
    }

    fn find(&self, line: &str, folded: &mut Folded, out: &mut Vec<Range<usize>>) {
        out.clear();
        if self.needle.is_empty() {
            return;
        }
        let needle = self.needle.as_str();
        if self.fold && !line.is_ascii() {
            folded.fold(line);
            let found = folded.text.match_indices(needle);
            out.extend(found.map(|(i, m)| folded.source(i)..folded.source_end(i + m.len())));
            return;
        }
        // Lowercase ASCII is as long as the text it comes from, so the
        // matches are where they are in the line.
        let text = if self.fold {
            folded.text.clear();
            folded.text.push_str(line);
            folded.text.make_ascii_lowercase();
            &folded.text
        } else {
            line
        };
        out.extend(text.match_indices(needle).map(|(i, m)| i..i + m.len()));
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
        let start = match from {
            Some(h) => h.line,
            None if back => rows.end.min(n).saturating_sub(1),
            None => rows.start.min(n - 1),
        };
        let mut folded = Folded::default();
        let mut found = Vec::new();
        // The line it starts from comes first, for the matches past the
        // one it's at, and again last, for all of them.
        for k in 0..=n {
            let line = (start + if back { n - k } else { k }) % n;
            self.find(text.line(line), &mut folded, &mut found);
            let past = |m: &&Range<usize>| match from {
                Some(h) if k == 0 && back => m.start < h.bytes.start,
                Some(h) if k == 0 => m.start > h.bytes.start,
                _ => true,
            };
            let next = if back {
                found.iter().rfind(past)
            } else {
                found.iter().find(past)
            };
            if let Some(bytes) = next.cloned() {
                let wrapped = k == n || if back { line > start } else { line < start };
                return Some((Hit { line, bytes }, wrapped));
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
    /// `text`, and where it is in the line, and then the ends of both.
    chars: Vec<(usize, usize)>,
}

impl Folded {
    fn fold(&mut self, line: &str) {
        self.text.clear();
        self.chars.clear();
        for (i, c) in line.char_indices() {
            self.chars.push((self.text.len(), i));
            self.text.extend(c.to_lowercase());
        }
        self.chars.push((self.text.len(), line.len()));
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
        self.chars[self.chars.partition_point(|&(f, _)| f < at)].1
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
            let found = s.in_line(line, line.len());
            found.iter().map(|r| (r.start, r.end)).collect()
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
    fn finds_a_match_that_arrives_in_pieces() {
        for (query, text) in [
            ("needle", "a\nsome Needle\nb"),
            ("日本", "日 日本 本"),
            // Its lowercase is longer.
            ("i\u{307}s", "an İs"),
            ("x", "-\nx"),
        ] {
            let s = Search::new(query.into(), false);
            let whole = |end: usize| {
                text[..end]
                    .lines()
                    .any(|l| !s.in_line(l, l.len()).is_empty())
            };
            let ends = (0..=text.len()).filter(|&i| text.is_char_boundary(i));
            for old in ends.clone().filter(|&i| !whole(i)) {
                for end in ends.clone().filter(|&i| i >= old) {
                    assert_eq!(
                        s.arrived(&text[..end], old),
                        whole(end),
                        "{query} {old} {end}"
                    );
                }
            }
        }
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
