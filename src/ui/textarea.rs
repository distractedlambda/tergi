//! A small text editing widget for commit messages, names and prompts.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use unicode_segmentation::UnicodeSegmentation;

use crate::ui::text::{self, cells};

mod vim;

pub use vim::{Mode, Register};

const TAB: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The key changed the text or moved the cursor.
    Handled,
    Submit,
    Cancel,
    /// Not a key the text area uses. The caller may handle it.
    Ignored,
}

#[derive(Debug, Clone, Default)]
pub struct TextArea {
    lines: Vec<String>,
    /// The cursor's row, and its byte offset in that row's line. The cursor
    /// always sits between two graphemes, so it moves over a letter and its
    /// accents, or a whole emoji sequence, in one step.
    row: usize,
    col: usize,
    scroll_row: usize,
    scroll_col: usize,
    pub multiline: bool,
    pub placeholder: String,
    /// The width that lines should stay within, as Vim's 'textwidth', in
    /// the boxes that edit commit messages. They draw a guide in the
    /// first column past it, and vim's `gq` breaks lines to fit.
    pub text_width: Option<usize>,
    /// The mode, the command being typed and the undo history, for vim
    /// keys.
    vim: vim::State,
}

/// The offset where the grapheme ending at `i` starts.
fn prev_grapheme(s: &str, i: usize) -> usize {
    s[..i]
        .grapheme_indices(true)
        .next_back()
        .map_or(0, |(j, _)| j)
}

/// The offset where the grapheme starting at `i` ends.
fn next_grapheme(s: &str, i: usize) -> usize {
    s[i..].graphemes(true).next().map_or(i, |g| i + g.len())
}

/// The first grapheme boundary at or after `i`. An edit can join the text
/// on both sides of the cursor into one grapheme, for example by deleting
/// a tab between a letter and a combining accent. The cursor then moves to
/// the end of that grapheme.
fn snap(s: &str, i: usize) -> usize {
    s.grapheme_indices(true)
        .map(|(j, _)| j)
        .find(|&j| j >= i)
        .unwrap_or(s.len())
}

fn is_word(g: &str) -> bool {
    g.chars().next().is_some_and(char::is_alphanumeric)
}

impl TextArea {
    pub fn new(multiline: bool) -> Self {
        TextArea {
            lines: vec![String::new()],
            multiline,
            ..Default::default()
        }
    }

    pub fn with_text(multiline: bool, text: &str) -> Self {
        let mut t = Self::new(multiline);
        t.set_text(text);
        t
    }

    pub fn text(&self) -> String {
        self.lines.join("\n")
    }

    pub fn is_empty(&self) -> bool {
        self.lines.iter().all(|l| l.trim().is_empty())
    }

    /// Replace the text, and move the cursor to its end. As in `insert_str`,
    /// a carriage return ends a line too, or belongs to the line feed
    /// after it.
    pub fn set_text(&mut self, text: &str) {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        self.lines = if self.multiline {
            text.split('\n').map(str::to_string).collect()
        } else {
            vec![text.replace('\n', " ")]
        };
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }
        self.row = self.lines.len() - 1;
        self.col = self.line_len();
        self.scroll_row = 0;
        self.scroll_col = 0;
        self.leave_visual();
    }

    /// Leave vim's visual mode, whose selection may no longer be on the
    /// text.
    fn leave_visual(&mut self) {
        if self.vim.mode.is_visual() {
            self.set_vim_mode(Mode::Normal);
        }
    }

    /// Insert pasted text at the cursor. In vim's visual mode, it goes
    /// in after leaving the mode, at the cursor.
    pub fn paste(&mut self, s: &str) {
        self.leave_visual();
        self.insert_str(s);
    }

    /// Put the cursor at the start of the text.
    pub fn move_to_start(&mut self) {
        self.row = 0;
        self.col = 0;
        self.scroll_row = 0;
        self.scroll_col = 0;
    }

    /// Put the cursor at the end of the text.
    pub fn move_to_end(&mut self) {
        self.row = self.lines.len() - 1;
        self.col = self.line_len();
    }

    /// Empty the box and start it over, in insert mode with nothing to
    /// undo.
    pub fn clear(&mut self) {
        self.set_text("");
        self.vim = vim::State::default();
    }

    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    fn line_len(&self) -> usize {
        self.lines[self.row].len()
    }

    /// The number of graphemes before the cursor, which Up and Down keep.
    fn grapheme_col(&self) -> usize {
        self.lines[self.row][..self.col].graphemes(true).count()
    }

    fn set_grapheme_col(&mut self, n: usize) {
        let line = &self.lines[self.row];
        self.col = line
            .grapheme_indices(true)
            .nth(n)
            .map_or(line.len(), |(i, _)| i);
    }

    /// Insert text at the cursor and move the cursor past it. The text is
    /// inserted as a whole before it is split into lines, so that it
    /// joins with the text around it the same way however it is broken up.
    pub fn insert_str(&mut self, s: &str) {
        let s = s.replace("\r\n", "\n").replace('\r', "\n");
        let s = if self.multiline {
            s
        } else {
            s.replace('\n', " ")
        };
        let line = &mut self.lines[self.row];
        line.insert_str(self.col, &s);
        let cursor = self.col + s.len();
        let Some(first_nl) = s.find('\n') else {
            self.col = snap(line, cursor);
            return;
        };
        let last_nl = self.col + s.rfind('\n').unwrap_or(first_nl);
        let rest = line.split_off(self.col + first_nl);
        let new: Vec<String> = rest[1..].split('\n').map(str::to_string).collect();
        let n = new.len();
        self.lines.splice(self.row + 1..self.row + 1, new);
        self.row += n;
        let line = &self.lines[self.row];
        self.col = snap(line, cursor - last_nl - 1);
    }

    fn newline(&mut self) {
        self.insert_str("\n");
    }

    fn backspace(&mut self) {
        if self.col > 0 {
            let line = &mut self.lines[self.row];
            let from = prev_grapheme(line, self.col);
            line.replace_range(from..self.col, "");
            self.col = snap(line, from);
        } else if self.row > 0 {
            let line = self.lines.remove(self.row);
            self.row -= 1;
            let prev = &mut self.lines[self.row];
            let at = prev.len();
            prev.push_str(&line);
            self.col = snap(prev, at);
        }
    }

    fn delete(&mut self) {
        if self.col < self.line_len() {
            let line = &mut self.lines[self.row];
            let to = next_grapheme(line, self.col);
            line.replace_range(self.col..to, "");
            self.col = snap(line, self.col);
        } else if self.row + 1 < self.lines.len() {
            let next = self.lines.remove(self.row + 1);
            let line = &mut self.lines[self.row];
            line.push_str(&next);
            self.col = snap(line, self.col);
        }
    }

    fn word_left(&self) -> usize {
        let line = &self.lines[self.row];
        let gs: Vec<(usize, &str)> = line[..self.col].grapheme_indices(true).collect();
        let mut k = gs.len();
        while k > 0 && !is_word(gs[k - 1].1) {
            k -= 1;
        }
        while k > 0 && is_word(gs[k - 1].1) {
            k -= 1;
        }
        gs.get(k).map_or(self.col, |&(i, _)| i)
    }

    fn word_right(&self) -> usize {
        let line = &self.lines[self.row];
        let mut gs = line[self.col..].grapheme_indices(true).peekable();
        while gs.next_if(|&(_, g)| !is_word(g)).is_some() {}
        while gs.next_if(|&(_, g)| is_word(g)).is_some() {}
        gs.peek().map_or(line.len(), |&(i, _)| self.col + i)
    }

    fn delete_range(&mut self, from: usize, to: usize) {
        let line = &mut self.lines[self.row];
        line.replace_range(from..to, "");
        self.col = snap(line, from);
    }

    /// Handle a key with vim keys, given their register, or without them.
    /// Only multi-line text boxes have vim keys. Single-line ones work like
    /// Vim's command line, where Esc cancels.
    pub fn handle_key_with(&mut self, key: KeyEvent, vim: Option<&mut Register>) -> Outcome {
        match vim {
            Some(reg) if self.multiline => vim::handle_key(self, key, reg),
            _ => self.handle_key(key),
        }
    }

    pub fn vim_mode(&self) -> Mode {
        self.vim.mode
    }

    /// Switch to a mode, dropping any command that was being typed. A
    /// visual mode selects from the cursor.
    pub fn set_vim_mode(&mut self, mode: Mode) {
        let (row, col) = (self.row, self.col);
        let v = &mut self.vim;
        v.mode = mode;
        v.set_visual(row, col);
        v.cmdline = None;
        v.clear_command();
    }

    /// What to show beside the box about its vim mode, if it takes vim
    /// keys, which only boxes with several lines do.
    pub fn vim_label(&self, vim_keys: bool) -> Option<String> {
        (vim_keys && self.multiline).then(|| self.vim_status())
    }

    /// The mode and the keys typed so far, for showing beside the box.
    pub fn vim_status(&self) -> String {
        self.vim.status()
    }

    /// The cursor's row, and its byte offset in that row's line.
    pub fn cursor(&self) -> (usize, usize) {
        (self.row, self.col)
    }

    /// Move the cursor, keeping it on the text.
    pub fn set_cursor(&mut self, row: usize, col: usize) {
        self.row = row.min(self.lines.len() - 1);
        let line = &self.lines[self.row];
        self.col = snap(line, col.min(line.len()));
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Outcome {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let super_ = key.modifiers.contains(KeyModifiers::SUPER);
        match key.code {
            KeyCode::Esc => return Outcome::Cancel,
            KeyCode::Enter if ctrl || alt || super_ || !self.multiline => return Outcome::Submit,
            KeyCode::Char('s') if ctrl => return Outcome::Submit,
            KeyCode::Enter => self.newline(),
            KeyCode::Char('j') if ctrl && self.multiline => self.newline(),
            KeyCode::Backspace if ctrl || alt => {
                let to = self.col;
                let from = self.word_left();
                self.delete_range(from, to);
            }
            KeyCode::Char('w') if ctrl => {
                let to = self.col;
                let from = self.word_left();
                self.delete_range(from, to);
            }
            KeyCode::Backspace | KeyCode::Char('h') if key.code == KeyCode::Backspace || ctrl => {
                self.backspace();
            }
            KeyCode::Delete | KeyCode::Char('d') if key.code == KeyCode::Delete || ctrl => {
                self.delete();
            }
            KeyCode::Char('u') if ctrl => {
                let to = self.col;
                self.delete_range(0, to);
            }
            KeyCode::Char('k') if ctrl => {
                let from = self.col;
                let to = self.line_len();
                if from == to {
                    self.delete();
                } else {
                    self.delete_range(from, to);
                }
            }
            KeyCode::Char('a') if ctrl => self.col = 0,
            KeyCode::Char('e') if ctrl => self.col = self.line_len(),
            KeyCode::Char('b') if alt => self.col = self.word_left(),
            KeyCode::Char('f') if alt => self.col = self.word_right(),
            KeyCode::Char(c) if !ctrl && !super_ => {
                let mut b = [0u8; 4];
                self.insert_str(c.encode_utf8(&mut b));
            }
            KeyCode::Left if ctrl || alt => self.col = self.word_left(),
            KeyCode::Right if ctrl || alt => self.col = self.word_right(),
            KeyCode::Left => {
                if self.col > 0 {
                    self.col = prev_grapheme(&self.lines[self.row], self.col);
                } else if self.row > 0 {
                    self.row -= 1;
                    self.col = self.line_len();
                }
            }
            KeyCode::Right => {
                if self.col < self.line_len() {
                    self.col = next_grapheme(&self.lines[self.row], self.col);
                } else if self.row + 1 < self.lines.len() {
                    self.row += 1;
                    self.col = 0;
                }
            }
            KeyCode::Up if self.multiline && self.row > 0 => {
                let n = self.grapheme_col();
                self.row -= 1;
                self.set_grapheme_col(n);
            }
            KeyCode::Down if self.multiline && self.row + 1 < self.lines.len() => {
                let n = self.grapheme_col();
                self.row += 1;
                self.set_grapheme_col(n);
            }
            KeyCode::Home if ctrl => {
                self.row = 0;
                self.col = 0;
            }
            KeyCode::End if ctrl => {
                self.row = self.lines.len() - 1;
                self.col = self.line_len();
            }
            KeyCode::Home => self.col = 0,
            KeyCode::End => self.col = self.line_len(),
            _ => return Outcome::Ignored,
        }
        Outcome::Handled
    }

    /// Where each grapheme of a line is drawn, as its byte offset, its
    /// column and its width.
    fn layout(&self, line: &str) -> Vec<(usize, usize, usize)> {
        cells(line, TAB).map(|c| (c.byte, c.col, c.width)).collect()
    }

    /// Move the cursor to a click at `(x, y)` relative to the widget.
    pub fn click(&mut self, x: u16, y: u16) {
        let row = (self.scroll_row + usize::from(y)).min(self.lines.len() - 1);
        self.row = row;
        let target = self.scroll_col + usize::from(x);
        let line = &self.lines[row];
        self.col = self
            .layout(line)
            .into_iter()
            .find(|&(_, col, w)| target < col + w)
            .map_or(line.len(), |(i, _, _)| i);
    }

    /// The column where the cursor is drawn, counted from the start of the
    /// line.
    fn cursor_x(&self) -> usize {
        let line = &self.lines[self.row];
        let layout = self.layout(line);
        layout.iter().find(|&&(i, _, _)| i >= self.col).map_or_else(
            || layout.last().map_or(0, |&(_, col, w)| col + w),
            |&(_, col, _)| col,
        )
    }

    /// Draw a line down the column just past the text width, as Vim's
    /// `colorcolumn=+1` marks it, where it isn't scrolled out of sight.
    /// It leaves out the rows of lines that reach past it, where it would
    /// look like a character between their words, and it leaves the
    /// background of its cells, which may show the selection.
    fn draw_guide(&self, buf: &mut Buffer, area: Rect, guide: Style) {
        let Some(tw) = self.text_width.filter(|&tw| tw > 0) else {
            return;
        };
        if tw < self.scroll_col || tw - self.scroll_col >= usize::from(area.width) {
            return;
        }
        let x = area.x + (tw - self.scroll_col) as u16;
        for (i, y) in (area.top()..area.bottom()).enumerate() {
            let long = self
                .lines
                .get(self.scroll_row + i)
                .is_some_and(|l| text::width(l, TAB) > tw);
            let cell = &mut buf[(x, y)];
            if long {
                continue;
            }
            if cell.symbol() == " " {
                cell.set_symbol("│").set_style(guide);
            }
        }
    }

    /// Draw the text and return where the terminal cursor should go. With
    /// vim keys on, `selection` is the style for vim's visual selection.
    /// With a text width, `guide` is the style of the line drawn in the
    /// column after it.
    pub fn render(
        &mut self,
        buf: &mut Buffer,
        area: Rect,
        style: Style,
        placeholder_style: Style,
        selection: Option<Style>,
        guide: Style,
    ) -> Position {
        // The area can be off screen when the window is very small.
        let area = area.intersection(buf.area);
        if area.width == 0 || area.height == 0 {
            return Position::new(area.x, area.y);
        }
        let h = usize::from(area.height);
        let w = usize::from(area.width);
        if self.row < self.scroll_row {
            self.scroll_row = self.row;
        }
        if self.row >= self.scroll_row + h {
            self.scroll_row = self.row + 1 - h;
        }
        let cursor_x = self.cursor_x();
        if cursor_x < self.scroll_col {
            self.scroll_col = cursor_x;
        }
        if cursor_x >= self.scroll_col + w {
            self.scroll_col = cursor_x + 1 - w;
        }
        buf.set_style(area, style);
        if self.lines.len() == 1 && self.lines[0].is_empty() && !self.placeholder.is_empty() {
            text::put(
                buf,
                area.x,
                area.y,
                &self.placeholder,
                area.width,
                placeholder_style,
            );
        }
        for (i, line) in self.lines.iter().skip(self.scroll_row).take(h).enumerate() {
            let y = area.y + i as u16;
            let sel =
                selection.and_then(|st| Some((st, vim::selected(self, self.scroll_row + i)?)));
            text::draw(
                buf,
                area.x,
                y,
                line,
                self.scroll_col,
                w,
                TAB,
                |c| match sel {
                    Some((st, (from, to, _))) if c.byte >= from && c.byte < to => st,
                    _ => Style::default(),
                },
            );
            // A selected line break shows as one more cell, as in Vim.
            if let Some((st, (_, _, true))) = sel {
                let x = text::width(line, TAB);
                if x >= self.scroll_col && x < self.scroll_col + w {
                    buf.set_style(
                        Rect::new(area.x + (x - self.scroll_col) as u16, y, 1, 1),
                        st,
                    );
                }
            }
        }
        self.draw_guide(buf, area, guide);
        Position::new(
            area.x + (cursor_x - self.scroll_col) as u16,
            area.y + (self.row - self.scroll_row) as u16,
        )
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::ui::text::width;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn carriage_returns_end_lines() {
        let mut t = TextArea::new(true);
        t.set_text("Subject\r\n\r\nBody\rmore\r\n");
        assert_eq!(t.text(), "Subject\n\nBody\nmore\n");
        let mut t = TextArea::new(false);
        t.set_text("one\r\ntwo");
        assert_eq!(t.text(), "one two");
    }

    #[test]
    fn editing() {
        let mut t = TextArea::new(true);
        for c in "hello".chars() {
            t.handle_key(key(KeyCode::Char(c)));
        }
        t.handle_key(key(KeyCode::Enter));
        t.insert_str("wörld");
        assert_eq!(t.text(), "hello\nwörld");
        t.handle_key(key(KeyCode::Home));
        t.handle_key(key(KeyCode::Backspace));
        assert_eq!(t.text(), "hellowörld");
        t.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(t.text(), "wörld");
        assert_eq!(
            t.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL)),
            Outcome::Submit
        );
    }

    #[test]
    fn single_line() {
        let mut t = TextArea::new(false);
        t.insert_str("a\nb");
        assert_eq!(t.text(), "a b");
        assert_eq!(t.handle_key(key(KeyCode::Enter)), Outcome::Submit);
    }

    #[test]
    fn cursor_moves_by_grapheme() {
        let mut t = TextArea::with_text(false, "ae\u{301}👍🏽");
        t.handle_key(key(KeyCode::Left));
        assert_eq!(&t.text()[t.col..], "👍🏽");
        t.handle_key(key(KeyCode::Left));
        t.handle_key(key(KeyCode::Delete));
        assert_eq!(t.text(), "a👍🏽");
        t.handle_key(key(KeyCode::End));
        t.handle_key(key(KeyCode::Backspace));
        assert_eq!(t.text(), "a");
    }

    fn drawn(t: &mut TextArea) -> Vec<String> {
        let area = Rect::new(0, 0, 8, 1);
        let mut buf = Buffer::empty(area);
        t.render(
            &mut buf,
            area,
            Style::default(),
            Style::default(),
            None,
            Style::default(),
        );
        buf.content()
            .iter()
            .map(|c| c.symbol().to_string())
            .collect()
    }

    #[test]
    fn combining_characters_stay_with_their_letter() {
        let mut t = TextArea::with_text(false, "e\u{301}\u{202e}x\x07日");
        assert_eq!(
            drawn(&mut t),
            ["e\u{301}", "x", "�", "日", "", " ", " ", " "]
        );
    }

    #[test]
    fn draws_the_visual_selection() {
        use ratatui::style::Color;
        let mut t = TextArea::with_text(true, "a日c\n\nxyz");
        let mut reg = Register::default();
        t.set_vim_mode(Mode::Normal);
        t.set_cursor(0, 1);
        for c in "vjj".chars() {
            t.handle_key_with(key(KeyCode::Char(c)), Some(&mut reg));
        }
        let area = Rect::new(0, 0, 6, 3);
        let sel = Style::default().bg(Color::Red);
        let picked = |buf: &Buffer| -> Vec<String> {
            (0..3)
                .map(|y| {
                    (0..6)
                        .map(|x| {
                            if buf[(x, y)].bg == Color::Red {
                                '#'
                            } else {
                                '.'
                            }
                        })
                        .collect()
                })
                .collect()
        };
        let mut buf = Buffer::empty(area);
        t.render(
            &mut buf,
            area,
            Style::default(),
            Style::default(),
            Some(sel),
            Style::default(),
        );
        // From the wide character to the `y` under the cursor, with a
        // cell for each line break in between.
        assert_eq!(picked(&buf), [".####.", "#.....", "##...."]);
        // Without vim keys there's no selection.
        let mut buf = Buffer::empty(area);
        t.render(
            &mut buf,
            area,
            Style::default(),
            Style::default(),
            None,
            Style::default(),
        );
        assert_eq!(picked(&buf), ["......"; 3]);
        // Whole lines and their line breaks in `V`.
        t.handle_key_with(key(KeyCode::Char('V')), Some(&mut reg));
        let mut buf = Buffer::empty(area);
        t.render(
            &mut buf,
            area,
            Style::default(),
            Style::default(),
            Some(sel),
            Style::default(),
        );
        assert_eq!(picked(&buf), ["#####.", "#.....", "####.."]);
    }

    /// Draw a box with a red guide, and give each row as its symbols, and
    /// whether each cell has the guide's color.
    fn drawn_with_guide(t: &mut TextArea, w: u16, h: u16) -> (Vec<String>, Vec<String>) {
        use ratatui::style::Color;
        let area = Rect::new(0, 0, w, h);
        let mut buf = Buffer::empty(area);
        t.render(
            &mut buf,
            area,
            Style::default(),
            Style::default(),
            Some(Style::default().bg(Color::Blue)),
            Style::default().fg(Color::Red),
        );
        let rows = (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect())
            .collect();
        let marks = (0..h)
            .map(|y| {
                (0..w)
                    .map(|x| match (buf[(x, y)].fg, buf[(x, y)].bg) {
                        (Color::Red, Color::Blue) => '+',
                        (Color::Red, _) => '|',
                        (_, Color::Blue) => '#',
                        _ => '.',
                    })
                    .collect()
            })
            .collect();
        (rows, marks)
    }

    #[test]
    fn draws_a_guide_past_the_text_width() {
        let mut t = TextArea::with_text(true, "abcdef\nab\tc");
        t.set_cursor(0, 0);
        // No text width, no guide.
        let (rows, _) = drawn_with_guide(&mut t, 8, 3);
        assert_eq!(rows, ["abcdef  ", "ab  c   ", "        "]);
        // The column after the width, on rows whose lines end before it.
        t.text_width = Some(3);
        let (rows, marks) = drawn_with_guide(&mut t, 8, 3);
        assert_eq!(rows, ["abcdef  ", "ab  c   ", "   │    "]);
        assert_eq!(marks, ["........", "........", "...|...."]);
        t.text_width = Some(5);
        let (rows, _) = drawn_with_guide(&mut t, 8, 3);
        assert_eq!(rows, ["abcdef  ", "ab  c│  ", "     │  "]);
        // Past the right edge it isn't drawn.
        t.text_width = Some(8);
        let (rows, _) = drawn_with_guide(&mut t, 8, 3);
        assert_eq!(rows, ["abcdef  ", "ab  c   ", "        "]);
    }

    #[test]
    fn the_guide_scrolls_sideways_with_the_text() {
        let mut t = TextArea::with_text(true, "abcdefghijkl\nx");
        t.text_width = Some(6);
        t.set_cursor(0, 12);
        // The cursor at the end scrolls the box 5 columns, which puts the
        // guide in its second column.
        let (rows, _) = drawn_with_guide(&mut t, 8, 2);
        assert_eq!(rows, ["fghijkl ", " │      "]);
        // Scrolled past it, there's none.
        t.text_width = Some(2);
        let (rows, _) = drawn_with_guide(&mut t, 8, 2);
        assert_eq!(rows, ["fghijkl ", "        "]);
    }

    #[test]
    fn the_guide_leaves_the_selection_showing() {
        let mut t = TextArea::with_text(true, "a");
        let mut reg = Register::default();
        t.text_width = Some(1);
        t.set_vim_mode(Mode::Normal);
        t.handle_key_with(key(KeyCode::Char('V')), Some(&mut reg));
        let (rows, marks) = drawn_with_guide(&mut t, 6, 1);
        assert_eq!(rows, ["a│    "]);
        assert_eq!(marks, ["#+...."]);
    }

    /// A simpler text area for comparison: the text is one string, with
    /// newlines in it, and the cursor is a byte offset into it.
    #[derive(Debug)]
    struct Model {
        text: String,
        cur: usize,
        multiline: bool,
    }

    impl Model {
        fn line_start(&self, at: usize) -> usize {
            self.text[..at].rfind('\n').map_or(0, |i| i + 1)
        }

        fn line_end(&self, at: usize) -> usize {
            self.text[at..]
                .find('\n')
                .map_or(self.text.len(), |i| at + i)
        }

        /// The graphemes of the cursor's line, with offsets into the text.
        fn graphemes(&self, start: usize) -> Vec<(usize, &str)> {
            let end = self.line_end(start);
            self.text[start..end]
                .grapheme_indices(true)
                .map(|(i, g)| (start + i, g))
                .collect()
        }

        fn word_left(&self) -> usize {
            let gs = self.graphemes(self.line_start(self.cur));
            let mut k = gs
                .iter()
                .position(|&(i, _)| i >= self.cur)
                .unwrap_or(gs.len());
            while k > 0 && !is_word(gs[k - 1].1) {
                k -= 1;
            }
            while k > 0 && is_word(gs[k - 1].1) {
                k -= 1;
            }
            gs.get(k).map_or(self.cur, |&(i, _)| i)
        }

        fn word_right(&self) -> usize {
            let gs = self.graphemes(self.line_start(self.cur));
            let mut k = gs
                .iter()
                .position(|&(i, _)| i >= self.cur)
                .unwrap_or(gs.len());
            while k < gs.len() && !is_word(gs[k].1) {
                k += 1;
            }
            while k < gs.len() && is_word(gs[k].1) {
                k += 1;
            }
            gs.get(k).map_or(self.line_end(self.cur), |&(i, _)| i)
        }

        fn insert(&mut self, s: &str) {
            let s = s.replace("\r\n", "\n").replace('\r', "\n");
            let s = if self.multiline {
                s
            } else {
                s.replace('\n', " ")
            };
            self.text.insert_str(self.cur, &s);
            self.cur += s.len();
        }

        /// Move to the same grapheme column on the line that starts at
        /// `start`.
        fn move_to_line(&mut self, start: usize) {
            let n = self.text[self.line_start(self.cur)..self.cur]
                .graphemes(true)
                .count();
            self.cur = self
                .graphemes(start)
                .get(n)
                .map_or(self.line_end(start), |&(i, _)| i);
        }

        fn key(&mut self, key: KeyEvent) {
            let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
            let alt = key.modifiers.contains(KeyModifiers::ALT);
            let (start, end) = (self.line_start(self.cur), self.line_end(self.cur));
            match key.code {
                KeyCode::Enter if !ctrl && !alt && self.multiline => self.insert("\n"),
                KeyCode::Char('a') if ctrl => self.cur = start,
                KeyCode::Char('b') if alt => self.cur = self.word_left(),
                KeyCode::Char(c) if !ctrl => self.insert(c.encode_utf8(&mut [0; 4])),
                KeyCode::Backspace if ctrl || alt => {
                    let from = self.word_left();
                    self.text.drain(from..self.cur);
                    self.cur = from;
                }
                KeyCode::Backspace if self.cur > 0 => {
                    let from = prev_grapheme(&self.text, self.cur);
                    self.text.drain(from..self.cur);
                    self.cur = from;
                }
                KeyCode::Delete if self.cur < self.text.len() => {
                    let to = next_grapheme(&self.text, self.cur);
                    self.text.drain(self.cur..to);
                }
                KeyCode::Char('u') if ctrl => {
                    self.text.drain(start..self.cur);
                    self.cur = start;
                }
                KeyCode::Char('k') if ctrl => {
                    if self.cur == end {
                        if self.cur < self.text.len() {
                            self.text.remove(self.cur);
                        }
                    } else {
                        self.text.drain(self.cur..end);
                    }
                }
                KeyCode::Left if ctrl || alt => self.cur = self.word_left(),
                KeyCode::Right if ctrl || alt => self.cur = self.word_right(),
                KeyCode::Left => self.cur = prev_grapheme(&self.text, self.cur),
                KeyCode::Right => self.cur = next_grapheme(&self.text, self.cur),
                KeyCode::Up if start > 0 => {
                    let prev = self.line_start(start - 1);
                    self.move_to_line(prev);
                }
                KeyCode::Down if end < self.text.len() => self.move_to_line(end + 1),
                KeyCode::Home if ctrl => self.cur = 0,
                KeyCode::End if ctrl => self.cur = self.text.len(),
                KeyCode::Home => self.cur = start,
                KeyCode::End => self.cur = end,
                _ => {}
            }
            self.cur = snap(&self.text, self.cur);
        }

        fn row_col(&self) -> (usize, usize) {
            let row = self.text[..self.cur].matches('\n').count();
            (row, self.cur - self.line_start(self.cur))
        }
    }

    #[derive(Debug, Clone)]
    enum Op {
        Key(KeyEvent),
        Paste(String),
    }

    /// Text with wide characters, tabs, word boundaries, combining
    /// accents and the parts of emoji sequences.
    const CHARS: &str = "[ab1_ .é日\t\u{301}\u{200d}\u{202e}👨\u{1f3fd}]";

    fn op() -> impl Strategy<Value = Op> {
        let code = prop_oneof![
            4 => CHARS.prop_map(|s| KeyCode::Char(s.chars().next().unwrap_or('a'))),
            1 => prop::sample::select(vec![
                KeyCode::Char('u'),
                KeyCode::Char('k'),
                KeyCode::Enter,
                KeyCode::Backspace,
                KeyCode::Delete,
                KeyCode::Left,
                KeyCode::Right,
                KeyCode::Up,
                KeyCode::Down,
                KeyCode::Home,
                KeyCode::End,
            ]),
        ];
        let mods = prop::sample::select(vec![
            KeyModifiers::NONE,
            KeyModifiers::CONTROL,
            KeyModifiers::ALT,
        ]);
        prop_oneof![
            8 => (code, mods).prop_map(|(c, m)| Op::Key(KeyEvent::new(c, m))),
            1 => "([ab1_ .é日\t\u{301}\u{200d}\u{202e}👨\u{1f3fd}]|\r|\n){0,6}".prop_map(Op::Paste),
        ]
    }

    proptest! {
        #[test]
        fn edits_like_a_flat_string(
            multiline in any::<bool>(),
            ops in prop::collection::vec(op(), 0..60),
            (w, h) in (1u16..12, 1u16..5),
        ) {
            let mut t = TextArea::new(multiline);
            let mut m = Model { text: String::new(), cur: 0, multiline };
            let area = Rect::new(2, 1, w, h);
            let mut buf = Buffer::empty(Rect::new(0, 0, 20, 8));
            for op in ops {
                match &op {
                    Op::Key(k) => {
                        // Keys that submit or cancel don't change anything.
                        if !matches!(t.handle_key(*k), Outcome::Submit | Outcome::Cancel) {
                            m.key(*k);
                        }
                    }
                    Op::Paste(s) => {
                        t.insert_str(s);
                        m.insert(s);
                        m.cur = snap(&m.text, m.cur);
                    }
                }
                prop_assert_eq!(t.text(), m.text.clone(), "after {:?}", op);
                prop_assert_eq!((t.row, t.col), m.row_col(), "after {:?}", op);

                // The cursor is drawn inside the area, and clicking there
                // puts it where it was drawn. Graphemes that draw nothing,
                // such as a lone bidi override, leave two places for the
                // cursor in the same column. A click can pick either one.
                let at = t.render(&mut buf, area, Style::default(), Style::default(), None, Style::default());
                prop_assert!(area.contains(at), "cursor {:?} outside {:?}", at, area);
                let before = t.col;
                t.click(at.x - area.x, at.y - area.y);
                prop_assert_eq!(t.render(&mut buf, area, Style::default(), Style::default(), None, Style::default()), at);
                prop_assert_eq!(t.row, m.row_col().0, "after clicking at the cursor");
                let line = &t.lines[t.row];
                let between = &line[before.min(t.col)..before.max(t.col)];
                prop_assert!(width(between, TAB) == 0, "clicking moved the cursor over {:?}", between);
                m.cur = m.line_start(m.cur) + t.col;
            }
        }
    }
}
