//! The text that tess shows, split into lines as it comes.
//!
//! Text can come all at once, from a file, or a piece at a time, from a
//! pipe. Either way it goes through `Text::push`, which decodes UTF-8
//! across the pieces, notes where each line starts and keeps the width
//! of the widest line, which sideways scrolling stops at.

use crate::ui::text::{cells, width};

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
}

impl Text {
    pub fn new(tab: usize) -> Text {
        Text {
            tab: tab.max(1),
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
        let joined;
        let mut rest = if self.pending.is_empty() {
            bytes
        } else {
            self.pending.extend_from_slice(bytes);
            joined = std::mem::take(&mut self.pending);
            &joined[..]
        };
        loop {
            match std::str::from_utf8(rest) {
                Ok(s) => {
                    self.push_str(s);
                    return;
                }
                Err(e) => {
                    let (valid, after) = rest.split_at(e.valid_up_to());
                    if let Ok(s) = std::str::from_utf8(valid) {
                        self.push_str(s);
                    }
                    match e.error_len() {
                        Some(n) => {
                            self.push_str("\u{FFFD}");
                            rest = &after[n..];
                        }
                        // The piece ends in the middle of a character.
                        None => {
                            self.pending = after.to_vec();
                            return;
                        }
                    }
                }
            }
        }
    }

    /// The input has ended, so a character that it ended in the middle
    /// of will never be finished.
    pub fn finish(&mut self) {
        if !std::mem::take(&mut self.pending).is_empty() {
            self.push_str("\u{FFFD}");
        }
    }

    fn push_str(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        let old = self.text.len();
        // A newline at the end of the text so far ends its last line, and
        // this starts a new one.
        if old == 0 || self.text.ends_with('\n') {
            self.starts.push(old);
        }
        // The last line may have grown, so its width is measured again.
        let first = self.starts.len() - 1;
        self.text.push_str(s);
        for (i, _) in s.match_indices('\n') {
            let next = old + i + 1;
            if next < self.text.len() {
                self.starts.push(next);
            }
        }
        for i in first..self.starts.len() {
            self.widest = self.widest.max(self.measure(i));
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

    /// Line `i`, without its newline, or the carriage return before it,
    /// which a file with Windows's line ends has. Past the last line,
    /// it's empty.
    pub fn line(&self, i: usize) -> &str {
        let Some(&start) = self.starts.get(i) else {
            return "";
        };
        let end = self.starts.get(i + 1).copied().unwrap_or(self.text.len());
        let line = &self.text[start..end];
        let line = line.strip_suffix('\n').unwrap_or(line);
        line.strip_suffix('\r').unwrap_or(line)
    }

    pub fn tab(&self) -> usize {
        self.tab
    }

    /// Measure the lines again with tabs that reach multiples of `tab`.
    pub fn set_tab(&mut self, tab: usize) {
        let tab = tab.max(1);
        if tab == self.tab {
            return;
        }
        self.tab = tab;
        self.widest = (0..self.len()).map(|i| self.measure(i)).max().unwrap_or(0);
    }

    /// How many columns the widest line takes up.
    pub fn widest(&self) -> usize {
        self.widest
    }

    /// How many columns line `i` takes up. Most lines are ASCII without
    /// tabs, which take a column for each byte, so they skip splitting
    /// into graphemes.
    pub fn measure(&self, i: usize) -> usize {
        let line = self.line(i);
        if line.is_ascii() && !line.contains('\t') {
            line.len()
        } else {
            width(line, self.tab)
        }
    }

    /// The column that byte `byte` of line `i` is drawn at, or the width
    /// of the line if the byte is past its end.
    pub fn col(&self, i: usize, byte: usize) -> usize {
        let line = self.line(i);
        cells(line, self.tab)
            .find(|c| c.byte + c.text.len() > byte)
            .map_or_else(|| width(line, self.tab), |c| c.col)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(t.col(0, 2), 2);
        assert_eq!(t.col(0, 3), 8);
        assert_eq!(t.col(0, 4), 9);
        assert_eq!(t.col(1, 3), 2);
        // A byte inside a letter is in its column.
        assert_eq!(t.col(1, 4), 2);
        assert_eq!(t.col(1, 6), 4);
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
    }
}
