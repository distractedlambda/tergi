//! Text selected with the mouse.
//!
//! tess takes the mouse, for its wheel, so the terminal can't select
//! text in it. It selects text itself instead, as terdown does, as the
//! mouse drags, and copies it when the button comes up.

use std::ops::Range;

use super::text::Text;
use crate::ui::text::cells;

/// A place in the text: a line, and a column in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Place {
    pub line: usize,
    pub col: usize,
}

/// Text selected by dragging, from where the button went down to the
/// cell under the mouse. Both of their cells are in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    pub anchor: Place,
    pub head: Place,
}

impl Selection {
    /// Whether it's only where the button went down, as for a click.
    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }

    /// Its first cell and its last.
    fn ends(&self) -> (Place, Place) {
        if self.head < self.anchor {
            (self.head, self.anchor)
        } else {
            (self.anchor, self.head)
        }
    }

    /// The columns it covers on `line`, a line `width` columns wide.
    pub fn cols(&self, line: usize, width: usize) -> Option<Range<usize>> {
        let (start, end) = self.ends();
        if line < start.line || line > end.line {
            return None;
        }
        let from = if line == start.line { start.col } else { 0 };
        let to = if line == end.line { end.col + 1 } else { width };
        let to = to.min(width);
        (from < to).then_some(from..to)
    }

    /// The text it covers. The lines in it are whole, but for the first
    /// and the last, and each but the last ends with a newline. A cell
    /// that's partly in it, such as a tab's, is in it.
    pub fn text(&self, text: &Text) -> String {
        let (start, end) = self.ends();
        let mut out = String::new();
        if text.is_empty() {
            return out;
        }
        let last = end.line.min(text.len() - 1);
        for line in start.line..=last {
            if line > start.line {
                out.push('\n');
            }
            let from = if line == start.line { start.col } else { 0 };
            let to = if line == end.line {
                end.col + 1
            } else {
                usize::MAX
            };
            for c in cells(text.line(line), text.tab()) {
                if c.col + c.width > from && c.col < to {
                    out.push_str(c.text);
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn select(text: &Text, from: (usize, usize), to: (usize, usize)) -> String {
        let place = |(line, col)| Place { line, col };
        Selection {
            anchor: place(from),
            head: place(to),
        }
        .text(text)
    }

    #[test]
    fn copies_the_text_between_its_ends() {
        let t = Text::whole(b"fn main() {\n\tlet x = 1;  \n}\n", 4);
        // Both ends are in it, either way it was dragged.
        assert_eq!(select(&t, (0, 3), (0, 6)), "main");
        assert_eq!(select(&t, (0, 6), (0, 3)), "main");
        // Lines between the ends are whole, tabs and blanks too.
        assert_eq!(select(&t, (0, 10), (2, 0)), "{\n\tlet x = 1;  \n}");
        // A tab is in it from any of its columns.
        assert_eq!(select(&t, (1, 2), (1, 6)), "\tlet");
        // Past the end of a line, or of the text, is its end.
        assert_eq!(select(&t, (1, 14), (9, 40)), "  \n}");
        assert_eq!(select(&t, (0, 40), (0, 50)), "");
        assert_eq!(select(&Text::default(), (0, 0), (1, 1)), "");
        // A wide letter is in it from either of its columns.
        assert_eq!(
            select(&Text::whole("日本語".as_bytes(), 4), (0, 3), (0, 3)),
            "本"
        );
    }

    #[test]
    fn marks_the_columns_it_covers() {
        let s = Selection {
            anchor: Place { line: 2, col: 9 },
            head: Place { line: 0, col: 3 },
        };
        assert_eq!(s.cols(0, 20), Some(3..20));
        assert_eq!(s.cols(1, 15), Some(0..15));
        assert_eq!(s.cols(2, 6), Some(0..6));
        assert_eq!(s.cols(2, 20), Some(0..10));
        assert_eq!(s.cols(1, 0), None);
        assert_eq!(s.cols(3, 20), None);
    }
}
