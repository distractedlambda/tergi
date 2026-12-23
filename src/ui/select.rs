//! Text selected with the mouse, in the tools that show one text.
//!
//! terdown and tess take the mouse, so the terminal can't select text in
//! them. They select text themselves instead, as the mouse drags, and
//! copy it when the button comes up. What a selection copies depends on
//! what the tool shows, so each has that in a module of its own.

use std::ops::Range;

/// A place in the lines that a tool shows: a line, and a column in it.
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

    /// The lines it's on.
    pub fn lines(&self) -> Range<usize> {
        let (start, end) = self.ends();
        start.line..end.line + 1
    }

    /// Its first cell and its last.
    fn ends(&self) -> (Place, Place) {
        if self.head < self.anchor {
            (self.head, self.anchor)
        } else {
            (self.anchor, self.head)
        }
    }

    /// The columns it covers on `line`, a line whose text starts after
    /// `prefix` columns and ends at `width`.
    pub fn cols(&self, line: usize, prefix: usize, width: usize) -> Option<Range<usize>> {
        let (start, end) = self.ends();
        if !(start.line..=end.line).contains(&line) {
            return None;
        }
        let from = if line == start.line { start.col } else { 0 };
        let to = if line == end.line { end.col + 1 } else { width };
        let (from, to) = (from.max(prefix), to.min(width));
        (from < to).then_some(from..to)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_the_columns_it_covers() {
        let s = Selection {
            anchor: Place { line: 2, col: 9 },
            head: Place { line: 0, col: 3 },
        };
        assert_eq!(s.lines(), 0..3);
        assert_eq!(s.cols(0, 0, 20), Some(3..20));
        assert_eq!(s.cols(1, 0, 15), Some(0..15));
        assert_eq!(s.cols(1, 2, 15), Some(2..15));
        assert_eq!(s.cols(2, 2, 6), Some(2..6));
        assert_eq!(s.cols(2, 2, 20), Some(2..10));
        assert_eq!(s.cols(1, 0, 0), None);
        assert_eq!(s.cols(3, 0, 20), None);
    }
}
