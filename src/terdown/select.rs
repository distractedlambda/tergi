//! Text selected with the mouse.
//!
//! terdown takes the mouse, to follow the links that are clicked, so the
//! terminal can't select text in it. It selects text itself instead, as
//! the mouse drags, and copies it when the button comes up. Like search,
//! it goes by the drawn lines: quote bars, list markers, heading marks
//! and the indent of code are left out, and lines that wrapped are
//! joined again.

use std::ops::Range;

use super::search::{Match, Place};
use crate::ui::markdown::{Rendered, Wrapped};
use crate::ui::text::cells;

/// The tab width to measure drawn lines with, as in `search`.
const TAB: usize = 4;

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

    /// Where it starts, and the place just past its last cell.
    fn span(&self) -> Match {
        let (start, end) = if self.head < self.anchor {
            (self.head, self.anchor)
        } else {
            (self.anchor, self.head)
        };
        Match {
            start,
            end: Place {
                line: end.line,
                col: end.col + 1,
            },
        }
    }

    /// The columns it covers on `line`, a line whose text starts after
    /// `prefix` columns and ends at `width`.
    pub fn cols(&self, line: usize, prefix: usize, width: usize) -> Option<Range<usize>> {
        let cols = self.span().cols(line, prefix, width)?;
        let (from, to) = (cols.start.max(prefix), cols.end.min(width));
        (from < to).then_some(from..to)
    }

    /// The text it covers in `doc`, the document as drawn. Lines that
    /// wrapped are joined again, with a space where the wrap took the
    /// place of one, and others end with a newline, after which blanks
    /// at their ends are dropped.
    pub fn text(&self, doc: &Rendered) -> String {
        let Match { start, end } = self.span();
        let mut out = String::new();
        let last = end.line.min(doc.lines.len().saturating_sub(1));
        let mut line_text = String::new();
        for line in start.line..=last {
            let Some(drawn) = doc.lines.get(line) else {
                break;
            };
            if line > start.line {
                match doc.wrapped.get(line).copied().unwrap_or_default() {
                    Wrapped::No => {
                        out.truncate(out.trim_end_matches(' ').len());
                        out.push('\n');
                    }
                    Wrapped::AtSpace => out.push(' '),
                    Wrapped::InWord => {}
                }
            }
            line_text.clear();
            line_text.extend(drawn.spans.iter().map(|s| s.content.as_ref()));
            let prefix = doc.prefixes.get(line).copied().unwrap_or(0);
            let from = if line == start.line {
                start.col.max(prefix)
            } else {
                prefix
            };
            let to = if line == end.line {
                end.col
            } else {
                usize::MAX
            };
            for c in cells(&line_text, TAB) {
                if c.col + c.width > from && c.col < to {
                    out.push_str(c.text);
                }
            }
        }
        out.truncate(out.trim_end().len());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Theme;
    use crate::ui::markdown::document;

    fn select(doc: &Rendered, from: (usize, usize), to: (usize, usize)) -> String {
        let place = |(line, col)| Place { line, col };
        Selection {
            anchor: place(from),
            head: place(to),
        }
        .text(doc)
    }

    #[test]
    fn copies_text_as_it_reads() {
        let text = "Some words that wrap here.\n\n- An item\n- Next\n\n```\nlet x = 1;  \n```";
        let d = document(text, 16, &Theme::default(), false);
        let lines: Vec<String> = d.lines.iter().map(ToString::to_string).collect();
        assert_eq!(
            lines,
            [
                "Some words that",
                "wrap here.",
                "",
                "• An item",
                "• Next",
                "",
                "    let x = 1;  ",
            ]
        );
        // Both ends are in it, either way it was dragged, and a wrap is
        // a space again.
        assert_eq!(select(&d, (0, 5), (1, 3)), "words that wrap");
        assert_eq!(select(&d, (1, 3), (0, 5)), "words that wrap");
        // Markers and the indent of code are left out, even when the
        // drag starts on them, and so are blanks at the ends of lines.
        assert_eq!(
            select(&d, (1, 0), (6, 40)),
            "wrap here.\n\nAn item\nNext\n\nlet x = 1;"
        );
        assert_eq!(select(&d, (3, 0), (3, 2)), "A");
        assert_eq!(select(&d, (3, 0), (3, 0)), "");
        // Past the end of the document is its end.
        assert_eq!(select(&d, (6, 4), (60, 0)), "let x = 1;");
    }

    #[test]
    fn marks_the_columns_it_covers() {
        let s = Selection {
            anchor: Place { line: 2, col: 9 },
            head: Place { line: 0, col: 3 },
        };
        assert_eq!(s.cols(0, 0, 20), Some(3..20));
        assert_eq!(s.cols(1, 2, 15), Some(2..15));
        assert_eq!(s.cols(2, 2, 6), Some(2..6));
        assert_eq!(s.cols(2, 2, 20), Some(2..10));
        assert_eq!(s.cols(1, 0, 0), None);
        assert_eq!(s.cols(3, 0, 20), None);
        // A wide letter is in it from either of its columns.
        let d = document("日本語", 0, &Theme::default(), false);
        assert_eq!(select(&d, (0, 3), (0, 3)), "本");
    }
}
