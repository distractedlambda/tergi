//! The text that tess shows, split into lines as it comes.
//!
//! Text can come all at once, from a file, or a piece at a time, from a
//! pipe. Either way it goes through `Text::push`, which decodes UTF-8
//! across the pieces, notes where each line starts and keeps the width
//! of the widest line, which sideways scrolling stops at.

use std::ops::Range;

use crate::ui::text::{Cell, cells, cells_from};

/// The lines of a text, and how wide the widest one is.
#[derive(Debug, Default)]
pub struct Text {
    text: String,
    /// Where each line starts in `text`. A line ends with the newline
    /// before the next one starts, and the last one at the end of the
    /// text, which may be in the middle of a line that hasn't all come
    /// yet.
    starts: Vec<usize>,
    /// The bytes at the end of the input so far that start a character
    /// that the next piece may finish.
    pending: Vec<u8>,
    /// How many columns a tab reaches to.
    tab: usize,
    /// The width of the widest line.
    widest: usize,
    /// The start of the last cell of the last line, where measuring goes
    /// on when the line grows.
    last: Place,
}

/// A place in a line where a cell starts: its byte, and its column.
#[derive(Debug, Clone, Copy, Default)]
struct Place {
    byte: usize,
    col: usize,
}

impl Text {
    pub fn new(tab: usize) -> Text {
        Text {
            tab,
            ..Text::default()
        }
    }

    /// A text that has come all at once.
    pub fn whole(bytes: &[u8], tab: usize) -> Text {
        let mut t = Text::new(tab);
        t.push(bytes);
        t.finish();
        t
    }

    /// Add the next piece of the input. Bytes that aren't UTF-8 become
    /// U+FFFD, as `String::from_utf8_lossy` makes them, but a character
    /// that the piece ends in the middle of waits for the next one.
    pub fn push(&mut self, bytes: &[u8]) {
        let mut joined = std::mem::take(&mut self.pending);
        let bytes = if joined.is_empty() {
            bytes
        } else {
            joined.extend_from_slice(bytes);
            &joined
        };
        let old = self.text.len();
        // The standard library's method of the same name doesn't say
        // which chunks are cut off.
        for chunk in bstr::ByteSlice::utf8_chunks(bytes) {
            self.text.push_str(chunk.valid());
            if chunk.incomplete() {
                self.pending = chunk.invalid().to_vec();
            } else if !chunk.invalid().is_empty() {
                self.text.push(char::REPLACEMENT_CHARACTER);
            }
        }
        self.grew(old);
    }

    /// The input has ended, so a character that it ended in the middle
    /// of will never be finished.
    pub fn finish(&mut self) {
        if !std::mem::take(&mut self.pending).is_empty() {
            let old = self.text.len();
            self.text.push(char::REPLACEMENT_CHARACTER);
            self.grew(old);
        }
    }

    /// Split and measure the text from byte `old` on, which is new.
    fn grew(&mut self, old: usize) {
        if self.text.len() == old {
            return;
        }
        // A newline at the end of the text so far ends its last line, and
        // this starts a new one.
        if old == 0 || self.text.as_bytes()[old - 1] == b'\n' {
            self.starts.push(old);
            self.last = Place::default();
        }
        let first = self.starts.len() - 1;
        let new = self.text[old..]
            .match_indices('\n')
            .map(|(i, _)| old + i + 1);
        self.starts.extend(new.filter(|&n| n < self.text.len()));
        for i in first..self.starts.len() {
            // The last line so far may have grown. A line that has been
            // measured goes on from its last cell, which may have grown
            // too, as with an accent. So a long line that comes in many
            // pieces isn't measured from its start each time.
            let from = if i == first {
                self.last
            } else {
                Place::default()
            };
            let (last, width) = self.measure_from(self.line(i), from);
            self.last = last;
            self.widest = self.widest.max(width);
        }
    }

    /// How many lines there are. A newline at the very end doesn't start
    /// another one.
    pub fn len(&self) -> usize {
        self.starts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.starts.is_empty()
    }

    /// The whole text.
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Where line `i` starts in the text.
    pub fn start(&self, i: usize) -> usize {
        self.starts.get(i).copied().unwrap_or(self.text.len())
    }

    /// The line that byte `byte` of the text is in.
    pub fn line_at(&self, byte: usize) -> usize {
        self.starts
            .partition_point(|&s| s <= byte)
            .saturating_sub(1)
    }

    /// Line `i`, without its newline, or the carriage return before it,
    /// which a file with Windows's line ends has. Past the last line,
    /// it's empty.
    pub fn line(&self, i: usize) -> &str {
        let line = &self.text[self.start(i)..self.start(i + 1)];
        let line = line.strip_suffix('\n').unwrap_or(line);
        line.strip_suffix('\r').unwrap_or(line)
    }

    pub fn tab(&self) -> usize {
        self.tab
    }

    /// Measure the lines again with tabs that reach multiples of `tab`.
    pub fn set_tab(&mut self, tab: usize) {
        if tab == self.tab {
            return;
        }
        self.tab = tab;
        self.widest = 0;
        for i in 0..self.len() {
            let (last, width) = self.measure_from(self.line(i), Place::default());
            self.last = last;
            self.widest = self.widest.max(width);
        }
    }

    /// How many columns the widest line takes up.
    pub fn widest(&self) -> usize {
        self.widest
    }

    /// How many columns line `i` takes up.
    pub fn measure(&self, i: usize) -> usize {
        self.measure_from(self.line(i), Place::default()).1
    }

    /// Measure `line` from the cell at `from` on: where its last cell
    /// starts, and how many columns the line takes up.
    fn measure_from(&self, line: &str, from: Place) -> (Place, usize) {
        let rest = &line[from.byte..];
        if rest.is_ascii() {
            // Its last byte is its last cell.
            let end = rest.len().saturating_sub(1);
            let last = Place {
                byte: from.byte + end,
                col: self.ascii_end(&rest[..end], from.col),
            };
            return (last, self.ascii_end(&rest[end..], last.col));
        }
        let last = cells_from(rest, self.tab, from.col).last();
        last.map_or((from, from.col), |c| {
            let last = Place {
                byte: from.byte + c.byte,
                col: c.col,
            };
            (last, c.col + c.width)
        })
    }

    /// The column that ASCII text ends at when it starts at column `col`.
    /// Within a line, each byte of it is a cell, and all but the tabs are
    /// one column wide. Most lines are ASCII, and this is much faster
    /// than splitting them into graphemes.
    fn ascii_end(&self, s: &str, col: usize) -> usize {
        let tab = self.tab.max(1);
        let mut parts = s.split('\t').map(str::len);
        let col = col + parts.next().unwrap_or(0);
        parts.fold(col, |col, len| col + tab - col % tab + len)
    }

    /// The columns that `bytes` of line `i` are drawn at.
    pub fn cols(&self, i: usize, bytes: &Range<usize>) -> Range<usize> {
        let line = self.line(i);
        if line.is_ascii() {
            let start = self.ascii_end(&line[..bytes.start], 0);
            return start..self.ascii_end(&line[bytes.clone()], start);
        }
        let mut width = 0;
        // The cells at the start and the end, or else the end of the line.
        let (mut start, mut end) = (None, None);
        for c in cells(line, self.tab) {
            width = c.col + c.width;
            let after = c.byte + c.text.len();
            if start.is_none() && after > bytes.start {
                start = Some(c.col);
            }
            if after > bytes.end {
                end = Some(c.col);
                break;
            }
        }
        start.unwrap_or(width)..end.unwrap_or(width)
    }

    /// The part of line `i` that's drawn in the columns `cols`: its bytes,
    /// and the column it starts at. That's before `cols` if a tab or a wide
    /// letter is cut off there.
    pub fn part(&self, i: usize, cols: &Range<usize>) -> (Range<usize>, usize) {
        let line = self.line(i);
        // ASCII up to the byte after the part has a cell for each byte,
        // which nothing after it can change. Without tabs, they are its
        // columns too.
        let head = &line.as_bytes()[..line.len().min(cols.end + 1)];
        if head.is_ascii() && !head.contains(&b'\t') {
            let start = cols.start.min(line.len());
            return (start..cols.end.min(line.len()), start);
        }
        let mut cells = cells(line, self.tab).skip_while(|c| c.col + c.width <= cols.start);
        let Some(Cell { byte, col, .. }) = cells.next() else {
            return (line.len()..line.len(), cols.start);
        };
        let end = cells.find(|c| c.col >= cols.end);
        (byte..end.map_or(line.len(), |c| c.byte), col)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::text::width;

    fn lines(t: &Text) -> Vec<&str> {
        (0..t.len()).map(|i| t.line(i)).collect()
    }

    #[test]
    fn splits_lines() {
        assert!(Text::whole(b"", 4).is_empty());
        assert_eq!(lines(&Text::whole(b"a", 4)), ["a"]);
        assert_eq!(lines(&Text::whole(b"a\n", 4)), ["a"]);
        assert_eq!(lines(&Text::whole(b"a\n\n", 4)), ["a", ""]);
        assert_eq!(lines(&Text::whole(b"\n", 4)), [""]);
        // Windows's line ends, and a carriage return that isn't one.
        let t = Text::whole(b"one\r\ntwo\rthree\r\n", 4);
        assert_eq!(lines(&t), ["one", "two\rthree"]);
        assert_eq!(t.start(1), 5);
        assert_eq!(t.line(2), "");
    }

    #[test]
    fn comes_in_pieces() {
        let mut t = Text::new(4);
        t.push(b"first li");
        assert_eq!(lines(&t), ["first li"]);
        t.push(b"ne\n");
        assert_eq!(lines(&t), ["first line"]);
        t.push(b"\nthird");
        assert_eq!(lines(&t), ["first line", "", "third"]);
        assert_eq!(t.widest(), 10);
        // "é" is two bytes, and "日" three, split between pieces.
        let mut t = Text::new(4);
        t.push(b"caf\xc3");
        assert_eq!(t.as_str(), "caf");
        t.push(b"\xa9 \xe6\x97");
        t.push(b"\xa5\n");
        assert_eq!(lines(&t), ["café 日"]);
        assert_eq!(t.widest(), 7);
        // Bytes that can't be UTF-8, and a character the input ends in.
        let mut t = Text::new(4);
        t.push(b"a\xffb\xe6");
        t.finish();
        assert_eq!(t.as_str(), "a\u{FFFD}b\u{FFFD}");
    }

    #[test]
    fn measures_lines() {
        let mut t = Text::whole(b"ab\tc\n\xe6\x97\xa5\xe6\x9c\xac\nshort", 4);
        assert_eq!(t.measure(0), 5);
        assert_eq!(t.measure(1), 4);
        assert_eq!(t.widest(), 5);
        t.set_tab(8);
        assert_eq!(t.widest(), 9);
        // Columns of bytes, with a tab and wide letters.
        assert_eq!(t.cols(0, &(2..3)), 2..8);
        assert_eq!(t.cols(0, &(3..4)), 8..9);
        assert_eq!(t.cols(1, &(0..3)), 0..2);
        assert_eq!(t.cols(1, &(3..6)), 2..4);
        // The first accent goes with the letter before it, so a match on
        // it alone is in that letter's column.
        let t = Text::whole("ae\u{301}b".as_bytes(), 4);
        assert_eq!(t.cols(0, &(2..4)), 1..2);
    }

    #[test]
    fn finds_the_part_of_a_line_on_screen() {
        let part = |s: &str, cols: Range<usize>| {
            let t = Text::whole(s.as_bytes(), 4);
            let (bytes, col) = t.part(0, &cols);
            (t.line(0)[bytes].to_owned(), col)
        };
        assert_eq!(part("abcdefgh", 2..5), ("cde".into(), 2));
        assert_eq!(part("abcdefgh", 6..20), ("gh".into(), 6));
        assert_eq!(part("abc", 5..9), (String::new(), 3));
        // Letters past the part don't matter, but an accent on its last
        // letter does.
        assert_eq!(part("abcd日", 0..3), ("abc".into(), 0));
        assert_eq!(part("abce\u{301}f", 1..4), ("bce\u{301}".into(), 1));
        // A letter or a tab that the part starts in the middle of is in it.
        assert_eq!(part("日本語", 1..5), ("日本語".into(), 0));
        assert_eq!(part("日本語", 2..5), ("本語".into(), 2));
        assert_eq!(part("a\tbcdef", 2..6), ("\tbc".into(), 1));
        assert_eq!(part("a\tbcdef", 4..6), ("bc".into(), 4));
        assert_eq!(part("日", 4..9), (String::new(), 4));
    }

    /// Bytes that make lines, wide letters and tabs, and the pieces of
    /// characters, some of which can't go together.
    fn bytes() -> impl proptest::strategy::Strategy<Value = Vec<u8>> {
        let byte = proptest::sample::select(vec![
            b'a', b' ', b'\n', b'\r', b'\t', 0xc3, 0xa9, 0xe6, 0x97, 0xa5, 0xf0, 0x9f, 0x98, 0x80,
            0xff,
        ]);
        proptest::collection::vec(byte, 0..120)
    }

    proptest::proptest! {
        /// Where a pipe splits the text into pieces doesn't change it, and
        /// it reads bytes that aren't UTF-8 as the standard library does.
        #[test]
        fn pieces_make_the_same_text(
            bytes in bytes(),
            cuts in proptest::collection::vec(0usize..120, 0..8),
        ) {
            let whole = Text::whole(&bytes, 4);
            proptest::prop_assert_eq!(whole.as_str(), String::from_utf8_lossy(&bytes));
            let mut cuts: Vec<usize> = cuts.into_iter().map(|c| c.min(bytes.len())).collect();
            cuts.sort_unstable();
            let mut t = Text::new(4);
            let mut at = 0;
            for c in cuts.into_iter().chain([bytes.len()]) {
                t.push(&bytes[at..c]);
                at = c;
            }
            t.finish();
            proptest::prop_assert_eq!(t.as_str(), whole.as_str());
            proptest::prop_assert_eq!(lines(&t), lines(&whole));
            proptest::prop_assert_eq!(t.widest(), whole.widest());
            let widest = (0..t.len()).map(|i| width(t.line(i), 4)).max().unwrap_or(0);
            proptest::prop_assert_eq!(t.widest(), widest);
        }

        /// The part of a line in some columns has the cells that reach into
        /// them, where they are in the line.
        #[test]
        fn a_part_has_the_cells_in_its_columns(
            bytes in bytes(),
            start in 0usize..30,
            len in 0usize..30,
        ) {
            let t = Text::whole(&bytes, 4);
            let cols = start..start + len;
            let shown = |c: &Cell| c.col < cols.end && c.col + c.width > cols.start;
            for i in 0..t.len() {
                let line = t.line(i);
                let (part, col) = t.part(i, &cols);
                let place = |c: Cell, from: usize| (from + c.byte, c.text.to_owned(), c.col);
                let found: Vec<_> = cells_from(&line[part.clone()], 4, col)
                    .filter(shown)
                    .map(|c| place(c, part.start))
                    .collect();
                let all: Vec<_> = cells(line, 4)
                    .filter(shown)
                    .map(|c| place(c, 0))
                    .collect();
                proptest::prop_assert_eq!(found, all);
            }
        }
    }
}
