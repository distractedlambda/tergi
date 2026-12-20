//! Searching the document as it's drawn.
//!
//! A search looks through the text on screen, not the Markdown, so it
//! finds what the reader sees: a link's text and its address, but not
//! the `*` around a word. Quote bars, list markers and heading marks are
//! left out. A paragraph's lines are joined up again where they wrapped,
//! so a phrase is found wherever the wrap fell, and the matches are the
//! same at any width.

use std::ops::Range;

use crate::ui::markdown::{Rendered, Wrapped};
use crate::ui::text::cells;

/// The tab width to measure drawn lines with. The renderer replaced
/// their tabs with spaces already.
const TAB: usize = 4;

/// A place in the drawn document: a line, and a column in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Place {
    pub line: usize,
    pub col: usize,
}

/// Text that a search found, from the place it starts to the place just
/// past its last column. Where it goes on past a wrap, it ends on a
/// later line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Match {
    pub start: Place,
    pub end: Place,
}

impl Match {
    /// The columns it covers on `line`, a line whose text starts after
    /// `prefix` columns and ends at `width`.
    pub fn cols(&self, line: usize, prefix: usize, width: usize) -> Option<Range<usize>> {
        if line < self.start.line || line > self.end.line {
            return None;
        }
        let from = if line == self.start.line {
            self.start.col
        } else {
            prefix
        };
        let to = if line == self.end.line {
            self.end.col
        } else {
            width
        };
        Some(from..to.max(from))
    }
}

/// What the reader searched for, and what it found.
#[derive(Debug, Clone)]
pub struct Search {
    /// The text to find, as typed.
    pub query: String,
    /// Whether the search goes up the document, as after `?`. `n` goes on
    /// the same way, and `N` the other way.
    pub back: bool,
    /// What it found in the document as last drawn, in order.
    pub matches: Vec<Match>,
    /// The match the search is at, which stands out from the others.
    pub current: Option<usize>,
}

impl Search {
    pub fn new(query: String, back: bool) -> Search {
        Search {
            query,
            back,
            matches: Vec::new(),
            current: None,
        }
    }

    /// Look for the query in the document as drawn now. The current
    /// match keeps its number, which is the same match if only the width
    /// changed, since that doesn't change the matches.
    pub fn find(&mut self, doc: &Rendered) {
        self.matches = find(doc, &self.query);
        self.current = self.current.filter(|&i| i < self.matches.len());
    }

    /// The match to go to next, up the document if `back`, and whether
    /// the search went past an end and on from the other (`next`).
    pub fn next(&self, back: bool, rows: Range<usize>) -> Option<(usize, bool)> {
        next(
            self.matches.len(),
            |i| self.matches[i].start.line,
            self.current,
            back,
            rows,
        )
    }
}

/// Which of `n` things in order, each starting on the line that `line`
/// gives, to go to next, up the document if `back`, and whether that went
/// past an end and on from the other. It goes on from the `current` one
/// if that starts on one of the lines on screen, `rows`. Otherwise it
/// starts from the screen: down from its top line, or up from its bottom
/// one, so one on screen comes first. Search goes through its matches
/// this way, and Tab through the links.
pub fn next(
    n: usize,
    line: impl Fn(usize) -> usize,
    current: Option<usize>,
    back: bool,
    rows: Range<usize>,
) -> Option<(usize, bool)> {
    if n == 0 {
        return None;
    }
    let at = current.filter(|&i| i < n && rows.contains(&line(i)));
    // The first one on line `l` or below it.
    let first_from = |l: usize| (0..n).position(|i| line(i) >= l).unwrap_or(n);
    Some(match (at, back) {
        (Some(i), false) if i + 1 < n => (i + 1, false),
        (Some(i), true) if i > 0 => (i - 1, false),
        (Some(_), false) => (0, true),
        (Some(_), true) => (n - 1, true),
        (None, false) => {
            let i = first_from(rows.start);
            if i < n { (i, false) } else { (0, true) }
        }
        (None, true) => {
            let i = first_from(rows.end);
            if i > 0 { (i - 1, false) } else { (n - 1, true) }
        }
    })
}

/// Whether a search for `query` ignores case, which it does unless the
/// query has a capital letter in it, as with vim's 'smartcase'.
fn ignores_case(query: &str) -> bool {
    !query.chars().any(char::is_uppercase)
}

fn lowercase(s: &str, out: &mut String) {
    out.extend(s.chars().flat_map(char::to_lowercase));
}

/// Where `query` is in the drawn document, in order. Matches don't
/// overlap.
pub fn find(doc: &Rendered, query: &str) -> Vec<Match> {
    let mut out = Vec::new();
    if query.is_empty() {
        return out;
    }
    let fold = ignores_case(query);
    let mut needle = String::new();
    if fold {
        lowercase(query, &mut needle);
    } else {
        needle.push_str(query);
    }
    let mut run = Run::default();
    let mut text = String::new();
    for (i, line) in doc.lines.iter().enumerate() {
        match doc.wrapped.get(i).copied().unwrap_or_default() {
            Wrapped::No => run.search(&needle, &mut out),
            // The space that the wrap took the place of. It ends the line
            // before, and takes up no room there.
            Wrapped::AtSpace => {
                if let Some(end) = run.end {
                    run.push(" ", end, 0, false);
                }
            }
            Wrapped::InWord => {}
        }
        text.clear();
        text.extend(line.spans.iter().map(|s| s.content.as_ref()));
        let prefix = doc.prefixes.get(i).copied().unwrap_or(0);
        for c in cells(&text, TAB).filter(|c| c.col >= prefix) {
            run.push(
                c.text,
                Place {
                    line: i,
                    col: c.col,
                },
                c.width,
                fold,
            );
        }
    }
    run.search(&needle, &mut out);
    out
}

/// The text of lines that go on from each other, as search sees it, and
/// where each grapheme of it is on screen.
#[derive(Default)]
struct Run {
    text: String,
    /// For each grapheme, its first byte in `text`, its place and its
    /// width.
    cells: Vec<(usize, Place, usize)>,
    /// The place just past the last grapheme.
    end: Option<Place>,
}

impl Run {
    fn push(&mut self, g: &str, at: Place, width: usize, fold: bool) {
        self.cells.push((self.text.len(), at, width));
        if fold {
            lowercase(g, &mut self.text);
        } else {
            self.text.push_str(g);
        }
        self.end = Some(Place {
            line: at.line,
            col: at.col + width,
        });
    }

    /// The grapheme that byte `at` of the text is in.
    fn cell(&self, at: usize) -> (Place, usize) {
        let i = self.cells.partition_point(|c| c.0 <= at);
        let (_, place, width) = self.cells[i.saturating_sub(1)];
        (place, width)
    }

    /// Add the matches in the run to `out`, and start over with no text.
    fn search(&mut self, needle: &str, out: &mut Vec<Match>) {
        for (at, m) in self.text.match_indices(needle) {
            let (start, _) = self.cell(at);
            let (last, width) = self.cell(at + m.len() - 1);
            out.push(Match {
                start,
                end: Place {
                    line: last.line,
                    col: last.col + width,
                },
            });
        }
        self.text.clear();
        self.cells.clear();
        self.end = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Theme;
    use crate::ui::markdown::document;

    fn doc(text: &str, width: usize) -> Rendered {
        document(text, width, &Theme::default(), false)
    }

    fn place(line: usize, col: usize) -> Place {
        Place { line, col }
    }

    #[test]
    fn finds_text_where_it_wraps() {
        // "quick brown" wraps after "quick", and the long word breaks
        // in the middle.
        let d = doc("The quick brown fox. abcdefghijklmnopqrstuvwxyz", 16);
        let lines: Vec<String> = d.lines.iter().map(ToString::to_string).collect();
        assert_eq!(
            lines,
            ["The quick brown", "fox.", "abcdefghijklmnop", "qrstuvwxyz"]
        );
        assert_eq!(
            find(&d, "brown fox"),
            [Match {
                start: place(0, 10),
                end: place(1, 3),
            }]
        );
        assert_eq!(
            find(&d, "nopqr"),
            [Match {
                start: place(2, 13),
                end: place(3, 2),
            }]
        );
        // The space a wrap took the place of ends the line before.
        assert_eq!(find(&d, "fox. ")[0].end, place(1, 4));
        // Separate paragraphs aren't joined.
        assert!(find(&doc("One\n\nTwo", 0), "one two").is_empty());
        assert!(find(&doc("One  \nTwo", 0), "one two").is_empty());
    }

    #[test]
    fn ignores_case_unless_the_query_has_capitals() {
        let d = doc("Rust and rust, RUST.", 0);
        assert_eq!(find(&d, "rust").len(), 3);
        assert_eq!(find(&d, "Rust").len(), 1);
        assert_eq!(find(&d, "RUST")[0].start, place(0, 15));
        // Letters whose lowercase is longer still find their place.
        let d = doc("İstanbul and Ankara", 0);
        assert_eq!(find(&d, "ankara")[0].start, place(0, 13));
    }

    #[test]
    fn leaves_out_markers_bars_and_heading_marks() {
        let d = doc("# Title\n\n- item\n\n> some quoted words here", 18);
        let lines: Vec<String> = d.lines.iter().map(ToString::to_string).collect();
        assert_eq!(
            lines,
            ["# Title", "", "• item", "", "│ some quoted", "│ words here"]
        );
        assert!(find(&d, "#").is_empty());
        assert!(find(&d, "•").is_empty());
        assert!(find(&d, "│").is_empty());
        assert_eq!(find(&d, "item")[0].start, place(2, 2));
        let m = find(&d, "quoted words")[0];
        assert_eq!((m.start, m.end), (place(4, 7), place(5, 7)));
        assert_eq!(m.cols(4, 2, 13), Some(7..13));
        assert_eq!(m.cols(5, 2, 12), Some(2..7));
        assert_eq!(m.cols(3, 0, 0), None);
    }

    #[test]
    fn wide_letters_take_their_columns() {
        let d = doc("日本語のテキスト", 0);
        let m = find(&d, "語の")[0];
        assert_eq!((m.start, m.end), (place(0, 4), place(0, 8)));
    }

    fn search(matches: &[(usize, usize)], current: Option<usize>, back: bool) -> Search {
        Search {
            query: "x".into(),
            back,
            matches: matches
                .iter()
                .map(|&(line, col)| Match {
                    start: place(line, col),
                    end: place(line, col + 1),
                })
                .collect(),
            current,
        }
    }

    #[test]
    fn goes_on_from_the_current_match_or_the_screen() {
        let m = [(2, 0), (5, 0), (5, 4), (20, 0), (40, 0)];
        // With no current match, from the top of the screen down, or the
        // bottom up.
        let s = search(&m, None, false);
        assert_eq!(s.next(false, 0..10), Some((0, false)));
        assert_eq!(s.next(false, 3..13), Some((1, false)));
        assert_eq!(s.next(true, 3..13), Some((2, false)));
        assert_eq!(s.next(true, 0..2), Some((4, true)));
        assert_eq!(s.next(false, 41..51), Some((0, true)));
        // A current match on screen goes on to the next one.
        let s = search(&m, Some(1), false);
        assert_eq!(s.next(false, 0..10), Some((2, false)));
        assert_eq!(s.next(true, 0..10), Some((0, false)));
        // Off screen, it doesn't count.
        assert_eq!(s.next(false, 10..20), Some((3, false)));
        let s = search(&m, Some(4), false);
        assert_eq!(s.next(false, 35..45), Some((0, true)));
        let s = search(&m, Some(0), false);
        assert_eq!(s.next(true, 0..10), Some((4, true)));
        assert_eq!(search(&[], None, false).next(false, 0..10), None);
    }

    proptest::proptest! {
        /// The width a document wraps to doesn't change what search
        /// finds in it, only where.
        #[test]
        fn the_width_doesnt_change_the_matches(
            text in "([-*>#`_\\[\\]() \n]|ab|a b|日)*",
            width in 1usize..30,
        ) {
            let wide = doc(&text, 0);
            let narrow = doc(&text, width);
            for q in ["ab", "a b", "b a", "日a"] {
                proptest::prop_assert_eq!(find(&wide, q).len(), find(&narrow, q).len(), "{:?}", q);
            }
        }
    }
}
