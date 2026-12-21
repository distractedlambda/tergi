//! Vim keys for the multi-line text boxes.
//!
//! The text box starts in insert mode, where it takes the keys of the
//! modeless text box. Esc switches to normal mode, which has Vim's
//! motions, operators, counts, undo and an unnamed register, and `v` and
//! `V` start visual mode, where the motions select text for an operator
//! to work on. The code
//! follows Vim's own functions closely, such as `fwd_word` and
//! `do_pending_operator`, down to their odd corners, and
//! `tests/vim_props.rs` checks it against Neovim. Where Vim and Neovim
//! differ, it follows Neovim's defaults, such as `nostartofline` and `Y`
//! meaning `y$`.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_segmentation::UnicodeSegmentation;

use super::{Outcome, TAB, TextArea, next_grapheme, prev_grapheme, snap};
use crate::ui::text::{cells, width};

/// The most a count can be. Commands repeat step by step, so a huge
/// count would take a long time.
const MAX_COUNT: usize = 9999;

/// The most undo steps a text box keeps.
const MAX_UNDO: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Insert,
    Normal,
    /// `v`, which selects characters.
    Visual,
    /// `V`, which selects whole lines.
    VisualLine,
}

impl Mode {
    pub fn is_visual(self) -> bool {
        matches!(self, Mode::Visual | Mode::VisualLine)
    }
}

/// What `~`, `u` and `U` do to the case of letters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Case {
    Toggle,
    Lower,
    Upper,
}

/// The text that `p` puts, shared by all the text boxes. Deletes and
/// yanks fill it.
#[derive(Debug, Clone, Default)]
pub struct Register {
    text: String,
    /// Whether it holds whole lines. Then `text` doesn't end with a
    /// newline.
    linewise: bool,
    /// Whether anything was put in it, even an empty yank. `p` from a
    /// register that was never set does nothing.
    set: bool,
}

impl Register {
    /// A register holding `text`, as lines if `linewise`.
    pub fn new(text: &str, linewise: bool) -> Self {
        Register {
            text: text.to_string(),
            linewise,
            set: true,
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn linewise(&self) -> bool {
        self.linewise
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Delete,
    Change,
    Yank,
    /// `gq`, or `gw` with `keep`, which keeps the cursor where it was.
    Format {
        keep: bool,
    },
}

impl Op {
    fn keys(self) -> &'static str {
        match self {
            Op::Delete => "d",
            Op::Change => "c",
            Op::Yank => "y",
            Op::Format { keep: false } => "gq",
            Op::Format { keep: true } => "gw",
        }
    }

    /// The key that, typed after the operator, makes it work on lines,
    /// as `dd` and `gqq` do. `gw` has none, because `gww` is `gw` with
    /// the motion `w`.
    fn double(self) -> Option<char> {
        match self {
            Op::Delete => Some('d'),
            Op::Change => Some('c'),
            Op::Yank => Some('y'),
            Op::Format { keep: false } => Some('q'),
            Op::Format { keep: true } => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Find {
    forward: bool,
    /// `t` or `T`, which stop next to the character.
    till: bool,
    ch: char,
}

/// A key that needs another key after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Pending {
    #[default]
    None,
    G,
    Z,
    Find {
        forward: bool,
        till: bool,
    },
    Replace,
    Object {
        inner: bool,
    },
}

/// The text and cursor on one side of an undo step. The cursor is where
/// it was when the change started, on either side, as in Vim.
#[derive(Debug, Clone)]
struct Change {
    lines: Vec<String>,
    cursor: Pos,
    /// Whether the text was `emptied`, as Vim's `UH_EMPTYBUF`.
    emptied: bool,
    /// The lines that Vim saved for undo, if the change knows them: the
    /// first, and how many come after the last, which is the same on
    /// both sides. Formatting saves all the lines it works on, even those
    /// it leaves alone, and undo puts the cursor back if it was among
    /// them. Otherwise undo goes by the lines that changed.
    range: Option<(usize, usize)>,
}

#[derive(Debug, Clone, Default)]
pub(super) struct State {
    pub(super) mode: Mode,
    /// The count typed so far, or 0.
    count: usize,
    /// The operator waiting for a motion, with the count typed before it.
    op: Option<(Op, usize)>,
    /// Where the cursor was when `gq` or `gw` was typed, as Vim's
    /// `oap->cursor_start`. Undo goes back there, and `gw` keeps the
    /// cursor on the same text.
    format_start: Pos,
    pending: Pending,
    last_find: Option<Find>,
    /// The display column that `j` and `k` aim for, as Vim's
    /// `w_curswant`. `usize::MAX` means the end of the line.
    curswant: usize,
    /// Whether `curswant` is out of date, as Vim's `w_set_curswant`. It
    /// starts out false, so `fresh` is its opposite.
    curswant_fresh: bool,
    /// `curswant` when the current key came, which a linewise delete goes
    /// back to.
    old_col: usize,
    /// The text after `:` while it's being typed.
    pub(super) cmdline: Option<String>,
    /// The end of the visual selection that stays put while the cursor
    /// moves, as Vim's `VIsual`.
    visual: Pos,
    undo: Vec<Change>,
    redo: Vec<Change>,
    /// Whether the top of `undo` is a change that is still going on, such
    /// as typing in insert mode.
    open: bool,
    /// Whether to keep the open change even if the text comes out the
    /// same. Vim keeps an undo step for each command that saved the text
    /// before changing it, such as `~` on a tab, but not for keys in
    /// insert mode that change nothing.
    keep: bool,
    /// Whether deleting every line left the text empty, and nothing has
    /// been put in since, as Vim's `ML_EMPTY`. Deleting or changing the
    /// empty line then leaves the register alone.
    emptied: bool,
    /// Whether the next key that edits in insert mode starts an undo
    /// step even if it changes nothing, as Vim's `ins_need_undo`. That's
    /// the first such key after entering insert mode or after an arrow.
    need_undo: bool,
    /// Whether an arrow key moved the cursor in insert mode since the
    /// last key that edits, as Vim's `arrow_used`. Until then `curswant`
    /// stays as the arrow left it.
    arrow_used: bool,
}

impl State {
    /// What to show beside the text box: the mode and the keys of a
    /// command that isn't finished.
    pub(super) fn status(&self) -> String {
        if let Some(c) = &self.cmdline {
            return format!(":{c}");
        }
        let mode = match self.mode {
            Mode::Insert => "-- INSERT --",
            Mode::Normal => "-- NORMAL --",
            Mode::Visual => "-- VISUAL --",
            Mode::VisualLine => "-- VISUAL LINE --",
        };
        let mut keys = String::new();
        if let Some((op, n)) = self.op {
            if n > 0 {
                keys.push_str(&n.to_string());
            }
            keys.push_str(op.keys());
        }
        if self.count > 0 {
            keys.push_str(&self.count.to_string());
        }
        keys.push_str(match self.pending {
            Pending::None => "",
            Pending::G => "g",
            Pending::Z => "Z",
            Pending::Find {
                forward: true,
                till: false,
            } => "f",
            Pending::Find {
                forward: false,
                till: false,
            } => "F",
            Pending::Find {
                forward: true,
                till: true,
            } => "t",
            Pending::Find {
                forward: false,
                till: true,
            } => "T",
            Pending::Replace => "r",
            Pending::Object { inner: true } => "i",
            Pending::Object { inner: false } => "a",
        });
        if keys.is_empty() {
            mode.to_string()
        } else {
            format!("{mode} {keys}")
        }
    }

    /// Put the fixed end of the visual selection at `(row, col)`.
    pub(super) fn set_visual(&mut self, row: usize, col: usize) {
        self.visual = Pos { row, col };
    }

    pub(super) fn clear_command(&mut self) {
        self.count = 0;
        self.op = None;
        self.pending = Pending::None;
    }

    fn busy(&self) -> bool {
        self.count > 0 || self.op.is_some() || self.pending != Pending::None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
struct Pos {
    row: usize,
    col: usize,
}

/// What part of line `row` the visual selection covers, for drawing: the
/// byte range, and whether the line break after it is in it too. The
/// selection includes the character under the cursor.
pub(super) fn selected(t: &TextArea, row: usize) -> Option<(usize, usize, bool)> {
    let v = &t.vim;
    if !v.mode.is_visual() {
        return None;
    }
    // Paste and `set_text` leave visual mode, so the fixed end is on the
    // text, but don't trust that for drawing.
    let last = t.lines.len() - 1;
    let fixed = Pos {
        row: v.visual.row.min(last),
        col: v.visual.col.min(t.lines[v.visual.row.min(last)].len()),
    };
    let cursor = Pos {
        row: t.row,
        col: t.col,
    };
    let (start, end) = if fixed < cursor {
        (fixed, cursor)
    } else {
        (cursor, fixed)
    };
    if row < start.row || row > end.row {
        return None;
    }
    let line = &t.lines[row];
    if v.mode == Mode::VisualLine {
        return Some((0, line.len(), true));
    }
    let from = if row == start.row {
        snap(line, start.col)
    } else {
        0
    };
    if row < end.row {
        return Some((from, line.len(), true));
    }
    let col = snap(line, end.col);
    let to = next_grapheme(line, col);
    Some((from, to, col == line.len()))
}

/// What a motion tells the operator after it, as Vim's `oparg_T`.
#[derive(Debug, Clone, Copy, Default)]
struct Oap {
    /// Whether the operator works on a visual selection, as Vim's
    /// `is_VIsual`.
    visual: bool,
    linewise: bool,
    inclusive: bool,
    /// Vim's `CA_NO_ADJ_OP_END`: don't turn an exclusive motion that
    /// ends at the start of a line into one that ends on the line before.
    no_adjust_end: bool,
    /// Where a text object starts. Other motions go from the cursor.
    start: Option<Pos>,
}

/// Motions, named after Vim's functions for them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Motion {
    /// `h` and the left arrow, or Backspace, which goes on to the line
    /// before ('whichwrap' has `b`).
    Left {
        wrap: bool,
    },
    /// `l` and the right arrow, or Space, which goes on to the next line
    /// ('whichwrap' has `s`).
    Right {
        wrap: bool,
    },
    Down,
    Up,
    /// `+` and Enter, `-`: down or up to the first non-blank.
    DownStart,
    UpStart,
    Word {
        big: bool,
    },
    Back {
        big: bool,
    },
    End {
        big: bool,
    },
    LineStart,
    /// `|`, and Home, which is `|` whatever the count.
    Column {
        home: bool,
    },
    FirstNonBlank,
    LineEnd,
    /// `G`, or `gg` with `last` false.
    Goto {
        last: bool,
    },
    Find(Find),
    /// `;`, or `,` with `reverse`.
    Repeat {
        reverse: bool,
    },
    Para {
        forward: bool,
    },
    /// `dd`, `cc`, `yy` and `_`.
    Lines,
}

/// Vim's character classes: 0 for blanks, 1 for punctuation, 2 for word
/// characters, and others for some scripts and emoji.
fn class(g: &str, big: bool) -> u32 {
    let Some(c) = g.chars().next() else {
        return 0;
    };
    if c == ' ' || c == '\t' {
        return 0;
    }
    let n = c as u32;
    let cls = if n < 0x100 {
        if n == 0xa0 {
            0
        } else if c.is_ascii_alphanumeric() || c == '_' || n >= 0xc0 {
            2
        } else {
            1
        }
    } else if c.is_whitespace() {
        0
    } else {
        match n {
            0x3040..=0x309f => 0x3040,
            0x30a0..=0x30ff => 0x30a0,
            0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xf900..=0xfaff | 0x20000..=0x2ffff => 0x4e00,
            0xac00..=0xd7a3 => 0xac00,
            0x1f000..=0x1faff => 3,
            _ if c.is_alphanumeric() => 2,
            0x2000..=0x2bff | 0x3000..=0x303f | 0xfe30..=0xfe6f | 0xff00..=0xff20 => 1,
            _ => 2,
        }
    };
    if cls != 0 && big { 1 } else { cls }
}

fn is_blank(g: &str) -> bool {
    g == " " || g == "\t"
}

/// The length of the blanks a line starts with, as Vim's `skipwhite`
/// finds them.
fn blanks(line: &str) -> usize {
    line.len() - line.trim_start_matches([' ', '\t']).len()
}

/// Vim's `ascii_isspace`.
fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\x0b' | '\x0c' | '\r')
}

/// Vim's `get_number_indent` with gitcommit's 'formatlistpat',
/// `^\s*\d\+[\]:.)}]\s\+\|^\s*[-*+]\s\+`: if the line starts a list
/// item, such as `1. ` or `- `, the display column where the item's text
/// starts.
fn number_indent(line: &str) -> Option<usize> {
    let b = line.as_bytes();
    let blank = |i: usize| b.get(i).is_some_and(|&c| c == b' ' || c == b'\t');
    let skip_blanks = |mut i: usize| {
        while blank(i) {
            i += 1;
        }
        i
    };
    let start = skip_blanks(0);
    let mut i = start;
    while b.get(i).is_some_and(u8::is_ascii_digit) {
        i += 1;
    }
    // Just after the number and its punctuation, or the bullet.
    let after = if i > start && b.get(i).is_some_and(|c| b"]:.)}".contains(c)) {
        i + 1
    } else if i == start && b.get(start).is_some_and(|c| b"-*+".contains(c)) {
        start + 1
    } else {
        return None;
    };
    if !blank(after) {
        return None;
    }
    let end = skip_blanks(after);
    // A list marker with no text after it is no item.
    (end < b.len()).then(|| width(&line[..end], TAB))
}

/// Vim's `mark_col_adjust` for the one position that formatting keeps
/// track of, the cursor of `gw`: if it is on line `row` at or after
/// `mincol`, move it down `rows` lines and right `cols` columns, but not
/// before the start of the line. A position in the `spaces_removed`
/// blanks at the start of the line goes to where they were.
fn col_adjust(
    saved: &mut Option<Pos>,
    row: usize,
    mincol: usize,
    rows: isize,
    cols: isize,
    spaces_removed: isize,
) {
    let Some(p) = saved else { return };
    if p.row != row || p.col < mincol {
        return;
    }
    p.row = p.row.saturating_add_signed(rows);
    let col = p.col as isize;
    p.col = if cols < 0 && col <= -cols {
        0
    } else if col < spaces_removed {
        (cols + spaces_removed) as usize
    } else {
        (col + cols) as usize
    };
}

/// The character a key types, if it has no modifiers but Shift.
fn plain_char(k: &KeyEvent) -> Option<char> {
    match k.code {
        KeyCode::Char(c)
            if !k
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER) =>
        {
            Some(c)
        }
        _ => None,
    }
}

fn ctrl(k: &KeyEvent, c: char) -> bool {
    k.code == KeyCode::Char(c) && k.modifiers.contains(KeyModifiers::CONTROL)
}

/// A text box with the register, which the editing commands work on.
struct Ed<'a> {
    t: &'a mut TextArea,
    reg: &'a mut Register,
}

pub(super) fn handle_key(t: &mut TextArea, key: KeyEvent, reg: &mut Register) -> Outcome {
    let mut ed = Ed { t, reg };
    // Vim brings the column that `j` and `k` aim for up to date before
    // each command.
    ed.update_curswant();
    ed.t.vim.old_col = ed.t.vim.curswant;
    let out = match ed.t.vim.mode {
        Mode::Insert => ed.insert_key(key),
        Mode::Normal | Mode::Visual | Mode::VisualLine => ed.normal_key(key),
    };
    if ed.t.vim.mode != Mode::Insert {
        ed.sync_undo();
        ed.check_cursor();
    }
    let t = &mut ed.t;
    if t.vim.emptied && !(t.lines.len() == 1 && t.lines[0].is_empty()) {
        t.vim.emptied = false;
    }
    out
}

impl Ed<'_> {
    // The cursor, as Vim's `curwin->w_cursor`.

    fn pos(&self) -> Pos {
        Pos {
            row: self.t.row,
            col: self.t.col,
        }
    }

    fn set(&mut self, p: Pos) {
        self.t.row = p.row;
        self.t.col = p.col;
    }

    fn line(&self) -> &str {
        &self.t.lines[self.t.row]
    }

    fn last_row(&self) -> usize {
        self.t.lines.len() - 1
    }

    fn line_empty(&self) -> bool {
        self.line().is_empty()
    }

    /// The grapheme under the cursor, or "" at the end of the line.
    fn gchar(&self) -> &str {
        let line = self.line();
        &line[self.t.col..next_grapheme(line, self.t.col)]
    }

    fn gchar_at(&self, p: Pos) -> &str {
        let line = &self.t.lines[p.row];
        &line[p.col..next_grapheme(line, p.col)]
    }

    fn cls(&self, big: bool) -> u32 {
        class(self.gchar(), big)
    }

    /// Vim's `inc`: move forward one character, stopping on the end of
    /// each line. 0 is a move inside a line, 1 onto the next line, 2 onto
    /// the end of a line, and -1 means the cursor is at the end already.
    fn inc(&mut self) -> i32 {
        let len = self.line().len();
        if self.t.col < len {
            self.t.col = next_grapheme(self.line(), self.t.col);
            return if self.t.col < len { 0 } else { 2 };
        }
        if self.t.row < self.last_row() {
            self.t.row += 1;
            self.t.col = 0;
            return 1;
        }
        -1
    }

    /// Vim's `dec`, the other way. 1 means it moved onto the end of the
    /// line before.
    fn dec(&mut self) -> i32 {
        if self.t.col > 0 {
            self.t.col = prev_grapheme(self.line(), self.t.col);
            return 0;
        }
        if self.t.row > 0 {
            self.t.row -= 1;
            self.t.col = self.line().len();
            return 1;
        }
        -1
    }

    /// Vim's `incl`, which steps over the ends of lines.
    fn incl(&mut self) -> i32 {
        let r = self.inc();
        if r >= 1 && self.t.col > 0 {
            return self.inc();
        }
        r
    }

    /// Vim's `decl`.
    fn decl(&mut self) -> i32 {
        let r = self.dec();
        if r == 1 && self.t.col > 0 {
            return self.dec();
        }
        r
    }

    fn oneleft(&mut self) -> bool {
        if self.t.col == 0 {
            return false;
        }
        self.t.col = prev_grapheme(self.line(), self.t.col);
        true
    }

    /// Move right, but not onto the end of the line.
    fn oneright(&mut self) -> bool {
        let line = self.line();
        let next = next_grapheme(line, self.t.col);
        if next == self.t.col || next == line.len() {
            return false;
        }
        self.t.col = next;
        true
    }

    fn first_nonblank(&self, row: usize) -> usize {
        let line = &self.t.lines[row];
        line.len() - line.trim_start_matches([' ', '\t']).len()
    }

    /// Vim's `inindent(0)`: whether the cursor is at or before the first
    /// non-blank of its line.
    fn inindent(&self) -> bool {
        self.t.col <= self.first_nonblank(self.t.row)
    }

    /// The display column of the cursor. On a tab that's its first
    /// column, where the text box draws the cursor, as in Vim with 'list'
    /// set. Without 'list', Vim's normal mode puts it on the last.
    fn virtcol(&self) -> usize {
        width(&self.line()[..self.t.col], TAB)
    }

    fn update_curswant(&mut self) {
        if !self.t.vim.curswant_fresh {
            self.t.vim.curswant = self.virtcol();
            self.t.vim.curswant_fresh = true;
        }
    }

    fn set_curswant(&mut self) {
        self.t.vim.curswant_fresh = false;
    }

    fn visual(&self) -> bool {
        self.t.vim.mode.is_visual()
    }

    /// Put the cursor on the character at display column `want`. In
    /// normal mode it stays on the last character, and in insert and
    /// visual mode it can go past it.
    fn coladvance(&mut self, want: usize) {
        let insert = self.t.vim.mode != Mode::Normal;
        let line = &self.t.lines[self.t.row];
        let mut col = 0;
        let mut last = None;
        for c in cells(line, TAB) {
            if c.col > want {
                break;
            }
            last = Some(c.byte);
            if want < c.col + c.width {
                col = c.byte;
                last = None;
                break;
            }
        }
        if let Some(b) = last {
            col = if insert { line.len() } else { b };
        }
        self.t.col = col;
    }

    /// Vim's `beginline` with `BL_FIX`: go to the first non-blank with
    /// `white`, but not past the last character. With `sol`, Neovim's
    /// 'nostartofline' keeps the column instead.
    fn beginline(&mut self, white: bool, sol: bool) {
        if sol {
            self.coladvance(self.t.vim.curswant);
        } else {
            let line = self.line();
            self.t.col = if white {
                self.first_nonblank(self.t.row)
                    .min(line.len().saturating_sub(1))
            } else {
                0
            };
            self.set_curswant();
        }
    }

    /// Keep the cursor on a character in normal mode. A column inside a
    /// character moves to its start, as Vim's `mb_adjust_cursor` does.
    /// Visual mode lets it go past the last character, to take in the line
    /// break.
    fn check_cursor(&mut self) {
        self.t.row = self.t.row.min(self.last_row());
        let line = &self.t.lines[self.t.row];
        if self.t.vim.mode.is_visual() && self.t.col >= line.len() {
            self.t.col = line.len();
            return;
        }
        // The column may not even be on a character boundary, after undo
        // brings back a cursor from different text.
        let col = self.t.col.min(line.len().saturating_sub(1));
        self.t.col = line
            .grapheme_indices(true)
            .map(|(i, _)| i)
            .take_while(|&i| i <= col)
            .last()
            .unwrap_or(0);
    }

    // Undo. A change starts when the text is about to change, so that its
    // cursor is where the change was made, and ends after each command in
    // normal mode, or when insert mode ends.

    fn begin_change(&mut self) {
        let v = &mut self.t.vim;
        if !v.open {
            v.undo.push(Change {
                lines: self.t.lines.clone(),
                cursor: Pos {
                    row: self.t.row,
                    col: self.t.col,
                },
                emptied: v.emptied,
                range: None,
            });
            v.open = true;
            v.keep = v.mode == Mode::Normal;
        }
    }

    /// Vim's `u_save` for the rows from `top` through `bottom`: undo
    /// counts all of them as changed, even the ones that stay the same.
    fn save_rows(&mut self, top: usize, bottom: usize) {
        let after = self.last_row().saturating_sub(bottom);
        if let Some(c) = self.t.vim.undo.last_mut() {
            c.range = Some((top, after));
        }
    }

    fn sync_undo(&mut self) {
        let v = &mut self.t.vim;
        if !v.open {
            return;
        }
        v.open = false;
        if !v.keep && v.undo.last().is_some_and(|c| c.lines == self.t.lines) {
            v.undo.pop();
        } else {
            v.redo.clear();
            if v.undo.len() > MAX_UNDO {
                v.undo.remove(0);
            }
        }
    }

    fn undo(&mut self, count: usize, redo: bool) {
        self.sync_undo();
        // Even with nothing to undo.
        self.set_curswant();
        for _ in 0..count {
            let v = &mut self.t.vim;
            let from = if redo { &mut v.redo } else { &mut v.undo };
            let Some(c) = from.pop() else { break };
            let old = std::mem::replace(&mut self.t.lines, c.lines);
            let other = Change {
                lines: old,
                cursor: c.cursor,
                emptied: std::mem::replace(&mut self.t.vim.emptied, c.emptied),
                range: c.range,
            };
            self.place_after_undo(&other.lines, c.cursor, c.range);
            let v = &mut self.t.vim;
            if redo {
                v.undo.push(other);
            } else {
                v.redo.push(other);
            }
        }
    }

    /// Put the cursor where Vim's `u_undoredo` does: back where the change
    /// started if that is in or next to the lines that changed, and on the
    /// first changed line otherwise.
    fn place_after_undo(&mut self, old: &[String], cursor: Pos, range: Option<(usize, usize)>) {
        if let Some((top, after)) = range {
            return self.place_in_range(old, cursor, top, after);
        }
        let new = &self.t.lines;
        let same_start = old.iter().zip(new).take_while(|(a, b)| a == b).count();
        let same_end = |from: usize| {
            old[from.min(old.len())..]
                .iter()
                .rev()
                .zip(new[from.min(new.len())..].iter().rev())
                .take_while(|(a, b)| a == b)
                .count()
        };
        let new_size = new.len() - same_start - same_end(same_start);
        // Where equal lines were added or removed, the change could have
        // been anywhere among them. Vim knows, and the cursor is in or
        // next to the lines it changed, so count it in if it could be.
        let top = same_start.min(new.len().saturating_sub(same_end(0) + new_size));
        if old == new.as_slice() || (cursor.row + 1 >= top && cursor.row <= same_start + new_size) {
            self.t.row = cursor.row;
        } else {
            self.t.row = top;
        }
        if self.t.row > self.last_row() {
            // The lines it was on are gone.
            self.t.row = self.last_row();
            self.t.col = 0;
        } else if self.t.row == cursor.row {
            self.t.col = cursor.col;
        } else {
            self.beginline(false, true);
        }
        self.check_cursor();
    }

    /// `u_undoredo` for a change whose saved lines are known: from `top`
    /// to `after` lines before the end. The cursor goes back where the
    /// change started if that is in or next to them, and otherwise to the
    /// first line that changed.
    fn place_in_range(&mut self, old: &[String], cursor: Pos, top: usize, after: usize) {
        let new = &self.t.lines;
        let new_size = new.len() - top - after;
        let old_size = old.len() - top - after;
        // Vim numbers its lines from 1 and saves the line before them, so
        // its `top` is ours.
        let mut row = if cursor.row + 1 >= top && cursor.row <= top + new_size {
            cursor.row
        } else {
            let same = (0..new_size.min(old_size))
                .take_while(|&i| new[top + i] == old[top + i])
                .count();
            if same < new_size { top + same } else { top }
        };
        // Off by one line, as after `o`, it goes back too.
        if cursor.row + 1 == row && row > 0 {
            row -= 1;
        }
        self.t.row = row;
        if row > self.last_row() {
            self.t.row = self.last_row();
            self.t.col = 0;
        } else if row == cursor.row {
            self.t.col = cursor.col;
        } else {
            self.beginline(false, true);
        }
        self.check_cursor();
    }

    // Changing the text.

    fn text(&self, from: Pos, to: Pos) -> String {
        if from.row == to.row {
            return self.t.lines[from.row][from.col..to.col].to_string();
        }
        let mut s = self.t.lines[from.row][from.col..].to_string();
        for l in &self.t.lines[from.row + 1..to.row] {
            s.push('\n');
            s.push_str(l);
        }
        s.push('\n');
        s.push_str(&self.t.lines[to.row][..to.col]);
        s
    }

    fn remove(&mut self, from: Pos, to: Pos) {
        self.begin_change();
        let tail = self.t.lines[to.row][to.col..].to_string();
        self.t.lines.drain(from.row + 1..=to.row);
        let line = &mut self.t.lines[from.row];
        line.truncate(from.col);
        line.push_str(&tail);
        self.set(from);
    }

    /// Insert text at the cursor, leaving the cursor after it.
    fn insert(&mut self, s: &str) {
        self.begin_change();
        self.t.insert_str(s);
    }

    // Keys in insert mode.

    fn insert_key(&mut self, key: KeyEvent) -> Outcome {
        let plain = key.modifiers.difference(KeyModifiers::SHIFT).is_empty();
        match key.code {
            KeyCode::Esc => {
                self.sync_undo();
                self.t.vim.mode = Mode::Normal;
                self.oneleft();
                self.set_curswant();
                return Outcome::Handled;
            }
            // The arrows move as in Vim, and start a new undo step.
            KeyCode::Left
            | KeyCode::Right
            | KeyCode::Up
            | KeyCode::Down
            | KeyCode::Home
            | KeyCode::End
                if plain =>
            {
                let before = self.pos();
                match key.code {
                    KeyCode::Left => {
                        if self.oneleft() {
                            self.set_curswant();
                        }
                    }
                    KeyCode::Right => {
                        let col = next_grapheme(self.line(), self.t.col);
                        if col != self.t.col {
                            self.t.col = col;
                            self.set_curswant();
                        }
                    }
                    KeyCode::Up | KeyCode::Down => {
                        self.update_curswant();
                        if key.code == KeyCode::Up && self.t.row > 0 {
                            self.t.row -= 1;
                        } else if key.code == KeyCode::Down && self.t.row < self.last_row() {
                            self.t.row += 1;
                        }
                        self.coladvance(self.t.vim.curswant);
                    }
                    KeyCode::Home => {
                        self.t.col = 0;
                        self.set_curswant();
                    }
                    _ => {
                        self.t.col = self.line().len();
                        self.t.vim.curswant = usize::MAX;
                        self.t.vim.curswant_fresh = true;
                    }
                }
                // Home and End always start a new undo step, the arrows
                // only if they moved.
                if self.pos() != before || matches!(key.code, KeyCode::Home | KeyCode::End) {
                    self.sync_undo();
                    self.t.vim.need_undo = true;
                    self.t.vim.arrow_used = true;
                }
                self.after_insert_key();
                return Outcome::Handled;
            }
            _ => {}
        }
        // On entering insert mode and after an arrow, Vim's `stop_arrow`
        // saves for undo before the keys that edit, except Backspace
        // where there's nothing before the cursor.
        let edits = match key.code {
            KeyCode::Char(_) => plain,
            KeyCode::Enter | KeyCode::Delete => plain,
            KeyCode::Backspace => {
                plain
                    && self.pos() != Pos { row: 0, col: 0 }
                    && !(self.t.lines.len() == 1 && self.t.lines[0].is_empty())
            }
            _ => false,
        };
        let force = self.t.vim.need_undo && edits;
        if edits {
            self.t.vim.need_undo = false;
            self.t.vim.arrow_used = false;
        }
        let opened = !self.t.vim.open;
        self.begin_change();
        if force {
            self.t.vim.keep = true;
        }
        let out = self.t.handle_key(key);
        let v = &mut self.t.vim;
        if v.undo.last().is_some_and(|c| c.lines == self.t.lines) {
            if opened && !force {
                v.undo.pop();
                v.open = false;
            }
        } else {
            // Once insert mode has changed the text, the step stays even
            // if the text goes back to how it was.
            v.keep = true;
        }
        self.after_insert_key();
        out
    }

    /// Vim's insert mode brings `curswant` up to date before each key,
    /// unless an arrow moved the cursor since the last edit.
    fn after_insert_key(&mut self) {
        if !self.t.vim.arrow_used {
            self.set_curswant();
        }
    }

    fn start_insert(&mut self) {
        self.t.vim.mode = Mode::Insert;
        self.t.vim.need_undo = true;
        self.t.vim.arrow_used = false;
        self.set_curswant();
    }

    // Keys in normal mode.

    fn normal_key(&mut self, key: KeyEvent) -> Outcome {
        if self.t.vim.cmdline.is_some() {
            return self.cmdline_key(key);
        }
        let ch = plain_char(&key);
        if key.code == KeyCode::Esc {
            // Vim's `nv_esc` leaves visual mode, even in the middle of a
            // command.
            if self.visual() {
                self.t.vim.clear_command();
                self.t.vim.mode = Mode::Normal;
                self.set_curswant();
                return Outcome::Handled;
            }
            if self.t.vim.busy() {
                self.t.vim.clear_command();
                return Outcome::Handled;
            }
            return Outcome::Cancel;
        }
        let mods = key.modifiers;
        if key.code == KeyCode::Enter
            && mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
            || ctrl(&key, 's')
        {
            self.t.vim.clear_command();
            return Outcome::Submit;
        }
        let pending = std::mem::take(&mut self.t.vim.pending);
        if pending != Pending::None {
            return self.pending_key(pending, ch);
        }
        // Del while typing a count takes back its last digit.
        if key.code == KeyCode::Delete && self.t.vim.count > 0 {
            self.t.vim.count /= 10;
            return Outcome::Handled;
        }
        if let Some(d) = ch.and_then(|c| c.to_digit(10))
            && (d > 0 || self.t.vim.count > 0)
        {
            let v = &mut self.t.vim;
            v.count = (v.count * 10 + d as usize).min(MAX_COUNT);
            return Outcome::Handled;
        }
        if let Some(m) = self.motion_for(&key, ch) {
            self.run_motion(m);
            return Outcome::Handled;
        }
        if self.t.vim.pending != Pending::None {
            return Outcome::Handled;
        }
        if let Some((op, _)) = self.t.vim.op {
            match ch {
                Some(c) if Some(c) == op.double() => self.run_motion(Motion::Lines),
                Some('i') => self.t.vim.pending = Pending::Object { inner: true },
                Some('a') => self.t.vim.pending = Pending::Object { inner: false },
                _ => self.t.vim.clear_command(),
            }
            return Outcome::Handled;
        }
        let count0 = std::mem::take(&mut self.t.vim.count);
        let count1 = count0.max(1);
        if self.visual() {
            return self.visual_key(&key, ch, count1);
        }
        let Some(c) = ch else {
            return match key.code {
                KeyCode::Delete => {
                    self.operate(Op::Delete, count0, Motion::Right { wrap: false });
                    Outcome::Handled
                }
                _ if ctrl(&key, 'r') => {
                    self.undo(count1, true);
                    Outcome::Handled
                }
                _ => Outcome::Ignored,
            };
        };
        match c {
            'd' => self.t.vim.op = Some((Op::Delete, count0)),
            'c' => self.t.vim.op = Some((Op::Change, count0)),
            'y' => self.t.vim.op = Some((Op::Yank, count0)),
            'x' => self.operate(Op::Delete, count0, Motion::Right { wrap: false }),
            'X' => self.operate(Op::Delete, count0, Motion::Left { wrap: false }),
            'D' => self.operate(Op::Delete, count0, Motion::LineEnd),
            'C' => self.operate(Op::Change, count0, Motion::LineEnd),
            's' => self.operate(Op::Change, count0, Motion::Right { wrap: false }),
            'S' => self.operate(Op::Change, count0, Motion::Lines),
            'Y' => self.operate(Op::Yank, count0, Motion::LineEnd),
            'p' => self.put(count1, true),
            'P' => self.put(count1, false),
            'J' => self.join(count0),
            '~' => self.swap_case(count1),
            'u' => self.undo(count1, false),
            'r' => {
                self.t.vim.count = count0;
                self.t.vim.pending = Pending::Replace;
            }
            'Z' => self.t.vim.pending = Pending::Z,
            ':' => self.t.vim.cmdline = Some(String::new()),
            // Vim's `n_start_visual_mode`. A count would select that many
            // characters, or the size of the last selection again, which
            // this leaves out.
            'v' | 'V' => {
                self.t.vim.mode = if c == 'v' {
                    Mode::Visual
                } else {
                    Mode::VisualLine
                };
                self.t.vim.visual = self.pos();
            }
            'i' => self.start_insert(),
            'a' => {
                if !self.gchar().is_empty() {
                    self.inc();
                }
                self.start_insert();
            }
            'I' => {
                // Unlike `^`, this goes past blanks at the end of the line.
                self.t.col = self.first_nonblank(self.t.row);
                self.start_insert();
            }
            'A' => {
                self.t.col = self.line().len();
                self.start_insert();
            }
            'o' | 'O' => {
                self.begin_change();
                let row = if c == 'o' { self.t.row + 1 } else { self.t.row };
                self.t.lines.insert(row, String::new());
                self.set(Pos { row, col: 0 });
                self.start_insert();
            }
            _ => return Outcome::Ignored,
        }
        Outcome::Handled
    }

    fn cmdline_key(&mut self, key: KeyEvent) -> Outcome {
        let Some(cmd) = &mut self.t.vim.cmdline else {
            return Outcome::Ignored;
        };
        match key.code {
            KeyCode::Esc => self.t.vim.cmdline = None,
            KeyCode::Backspace => {
                if cmd.pop().is_none() {
                    self.t.vim.cmdline = None;
                }
            }
            KeyCode::Enter => {
                let cmd = self.t.vim.cmdline.take().unwrap_or_default();
                match cmd.trim() {
                    "wq" | "wq!" | "x" | "x!" | "xit" | "exit" => return Outcome::Submit,
                    "q" | "q!" | "quit" | "quit!" | "cq" => return Outcome::Cancel,
                    _ => {}
                }
            }
            _ => {
                if let Some(c) = plain_char(&key) {
                    cmd.push(c);
                }
            }
        }
        Outcome::Handled
    }

    fn pending_key(&mut self, pending: Pending, ch: Option<char>) -> Outcome {
        let Some(c) = ch else {
            self.t.vim.clear_command();
            return Outcome::Handled;
        };
        match pending {
            Pending::None => {}
            Pending::G => match c {
                'g' => self.run_motion(Motion::Goto { last: false }),
                'q' | 'w' => self.format_key(c == 'w'),
                _ => self.t.vim.clear_command(),
            },
            Pending::Z => match c {
                'Z' => return Outcome::Submit,
                'Q' => return Outcome::Cancel,
                _ => self.t.vim.clear_command(),
            },
            Pending::Find { forward, till } => self.run_motion(Motion::Find(Find {
                forward,
                till,
                ch: c,
            })),
            Pending::Replace => {
                let count = std::mem::take(&mut self.t.vim.count).max(1);
                if self.visual() {
                    self.visual_replace(c);
                } else {
                    self.replace(count, c);
                }
            }
            Pending::Object { inner } => {
                if matches!(c, 'w' | 'W') && self.visual() {
                    self.visual_object(inner, c == 'W');
                } else if matches!(c, 'w' | 'W') {
                    self.run_object(inner, c == 'W');
                } else {
                    self.t.vim.clear_command();
                }
            }
        }
        Outcome::Handled
    }

    /// The motion a key starts, if any. Keys that need another key set
    /// `pending` and give `None`.
    fn motion_for(&mut self, key: &KeyEvent, ch: Option<char>) -> Option<Motion> {
        let m = match (key.code, ch) {
            (KeyCode::Left, _) | (_, Some('h')) => Motion::Left { wrap: false },
            (KeyCode::Backspace, _) => Motion::Left { wrap: true },
            _ if ctrl(key, 'h') => Motion::Left { wrap: true },
            (KeyCode::Right, _) | (_, Some('l')) => Motion::Right { wrap: false },
            (_, Some(' ')) => Motion::Right { wrap: true },
            (KeyCode::Down, _) | (_, Some('j')) => Motion::Down,
            _ if ctrl(key, 'n') || ctrl(key, 'j') => Motion::Down,
            (KeyCode::Up, _) | (_, Some('k')) => Motion::Up,
            _ if ctrl(key, 'p') => Motion::Up,
            (KeyCode::Enter, None) | (_, Some('+')) => Motion::DownStart,
            (_, Some('-')) => Motion::UpStart,
            (_, Some('_')) => Motion::Lines,
            (_, Some('w')) => Motion::Word { big: false },
            (_, Some('W')) => Motion::Word { big: true },
            (_, Some('b')) => Motion::Back { big: false },
            (_, Some('B')) => Motion::Back { big: true },
            (_, Some('e')) => Motion::End { big: false },
            (_, Some('E')) => Motion::End { big: true },
            (_, Some('0')) => Motion::LineStart,
            (KeyCode::Home, _) => Motion::Column { home: true },
            (_, Some('|')) => Motion::Column { home: false },
            (_, Some('^')) => Motion::FirstNonBlank,
            (KeyCode::End, _) | (_, Some('$')) => Motion::LineEnd,
            (_, Some('G')) => Motion::Goto { last: true },
            (_, Some(';')) => Motion::Repeat { reverse: false },
            (_, Some(',')) => Motion::Repeat { reverse: true },
            (_, Some('}')) => Motion::Para { forward: true },
            (_, Some('{')) => Motion::Para { forward: false },
            (_, Some(c @ ('f' | 'F' | 't' | 'T'))) => {
                self.t.vim.pending = Pending::Find {
                    forward: c.is_lowercase(),
                    till: c.eq_ignore_ascii_case(&'t'),
                };
                return None;
            }
            (_, Some('g')) => {
                self.t.vim.pending = Pending::G;
                return None;
            }
            _ => return None,
        };
        Some(m)
    }

    /// Run a motion on its own or after the pending operator.
    fn run_motion(&mut self, m: Motion) {
        let count0 = std::mem::take(&mut self.t.vim.count);
        match self.t.vim.op.take() {
            Some((op, n)) => {
                let count0 = if n == 0 {
                    count0
                } else {
                    (n * count0.max(1)).min(MAX_COUNT)
                };
                self.operate(op, count0, m);
            }
            None => {
                let mut oap = Oap::default();
                self.motion(m, count0, None, &mut oap);
            }
        }
        self.t.vim.clear_command();
    }

    fn run_object(&mut self, inner: bool, big: bool) {
        let count1 = std::mem::take(&mut self.t.vim.count).max(1);
        let Some((op, n)) = self.t.vim.op.take() else {
            return;
        };
        let count1 = (n.max(1) * count1).min(MAX_COUNT);
        let start = self.pos();
        let mut oap = Oap::default();
        self.set_curswant();
        // A text object that fails leaves the cursor where it stopped.
        if self.current_word(&mut oap, count1, !inner, big) {
            self.pending_operator(op, start, oap);
        }
        self.t.vim.clear_command();
    }

    fn operate(&mut self, op: Op, count0: usize, m: Motion) {
        let start = self.pos();
        let mut oap = Oap::default();
        if self.motion(m, count0, Some(op), &mut oap) {
            self.pending_operator(op, start, oap);
        }
    }

    /// Move the cursor. False means the motion failed, which cancels the
    /// operator. A failed motion on its own may still have moved the
    /// cursor, as in Vim.
    fn motion(&mut self, m: Motion, count0: usize, op: Option<Op>, oap: &mut Oap) -> bool {
        let count1 = count0.max(1);
        match m {
            Motion::Left { wrap } => {
                for n in (1..=count1).rev() {
                    if self.oneleft() {
                        continue;
                    }
                    if wrap && self.t.row > 0 {
                        self.t.row -= 1;
                        self.t.col = self.line().len();
                        if self.t.col > 0 && !self.visual() {
                            self.t.col = prev_grapheme(self.line(), self.t.col);
                        }
                        self.set_curswant();
                        if matches!(op, Some(Op::Delete | Op::Change)) && !self.line_empty() {
                            self.t.col = next_grapheme(self.line(), self.t.col);
                            oap.no_adjust_end = true;
                        }
                        continue;
                    }
                    if op.is_none() && n == count1 {
                        return false;
                    }
                    break;
                }
                self.set_curswant();
                true
            }
            Motion::Right { wrap } => {
                // Visual mode can go onto the end of the line, as Vim's
                // `past_line`.
                let past_line = self.visual();
                for n in (1..=count1).rev() {
                    if past_line && !self.gchar().is_empty() {
                        self.t.col = next_grapheme(self.line(), self.t.col);
                        continue;
                    }
                    if !past_line && self.oneright() {
                        continue;
                    }
                    if wrap && self.t.row < self.last_row() {
                        if op.is_some() && !oap.inclusive && !self.line_empty() {
                            oap.inclusive = true;
                        } else {
                            self.t.row += 1;
                            self.t.col = 0;
                            oap.inclusive = false;
                        }
                        continue;
                    }
                    if op.is_none() {
                        if n == count1 {
                            return false;
                        }
                    } else if !self.line_empty() {
                        oap.inclusive = true;
                    }
                    break;
                }
                self.set_curswant();
                true
            }
            Motion::Down | Motion::Up | Motion::DownStart | Motion::UpStart => {
                oap.linewise = true;
                let down = matches!(m, Motion::Down | Motion::DownStart);
                if !self.cursor_vertical(count1, down) {
                    return false;
                }
                if matches!(m, Motion::DownStart | Motion::UpStart) {
                    self.beginline(true, false);
                }
                true
            }
            Motion::Lines => {
                oap.linewise = true;
                if !self.cursor_vertical(count1 - 1, true) {
                    return false;
                }
                match op {
                    Some(Op::Delete) => self.beginline(false, true),
                    Some(Op::Yank) => {}
                    _ => self.beginline(true, false),
                }
                true
            }
            Motion::Word { big } => self.word_motion(count1, big, false, op, oap),
            Motion::End { big } => self.word_motion(count1, big, true, op, oap),
            Motion::Back { big } => {
                self.set_curswant();
                self.bck_word(count1, big, false)
            }
            Motion::LineStart => {
                self.t.col = 0;
                self.set_curswant();
                true
            }
            Motion::Column { home } => {
                let col = if home { 0 } else { count1 - 1 };
                self.t.vim.curswant = col;
                self.t.vim.curswant_fresh = true;
                self.coladvance(col);
                true
            }
            Motion::FirstNonBlank => {
                self.beginline(true, false);
                true
            }
            Motion::LineEnd => {
                oap.inclusive = true;
                self.t.vim.curswant = usize::MAX;
                self.t.vim.curswant_fresh = true;
                if !self.cursor_vertical(count1 - 1, true) {
                    return false;
                }
                // In Vim, the cursor is past the end of the line only
                // in insert and visual mode. `coladvance` put it there in
                // normal mode if the operator will change the text.
                if self.visual() {
                    return true;
                }
                let len = self.line().len();
                self.t.col = if len == 0 {
                    0
                } else {
                    prev_grapheme(self.line(), len)
                };
                true
            }
            Motion::Goto { last } => {
                oap.linewise = true;
                let mut row = if last { self.last_row() } else { 0 };
                if count0 > 0 {
                    row = count0 - 1;
                }
                self.t.row = row.min(self.last_row());
                self.beginline(false, true);
                true
            }
            Motion::Find(f) => {
                self.t.vim.last_find = Some(f);
                self.searchc(f, count1, false, oap)
            }
            Motion::Repeat { reverse } => {
                let Some(mut f) = self.t.vim.last_find else {
                    return false;
                };
                if reverse {
                    f.forward = !f.forward;
                }
                self.searchc(f, count1, true, oap)
            }
            Motion::Para { forward } => {
                self.set_curswant();
                self.findpar(&mut oap.inclusive, forward, count1)
            }
        }
    }

    /// Vim's `cursor_down` and `cursor_up`.
    fn cursor_vertical(&mut self, n: usize, down: bool) -> bool {
        self.update_curswant();
        if n > 0 {
            if down {
                if self.t.row >= self.last_row() {
                    return false;
                }
                self.t.row = (self.t.row + n).min(self.last_row());
            } else {
                if self.t.row == 0 {
                    return false;
                }
                self.t.row = self.t.row.saturating_sub(n);
            }
        }
        self.coladvance(self.t.vim.curswant);
        true
    }

    /// Vim's `nv_wordcmd`, for `w` and `e`.
    fn word_motion(
        &mut self,
        count1: usize,
        big: bool,
        mut word_end: bool,
        op: Option<Op>,
        oap: &mut Oap,
    ) -> bool {
        let start = self.pos();
        oap.inclusive = word_end;
        let mut stop = false;
        // `cw` changes to the end of the word, like `ce`, but only one
        // character when the cursor is on the last one of a word.
        if !word_end && op == Some(Op::Change) {
            let g = self.gchar();
            if !g.is_empty() && !is_blank(g) {
                oap.inclusive = true;
                word_end = true;
                stop = true;
            }
        }
        self.set_curswant();
        let ok = if word_end {
            self.end_word(count1, big, stop, false)
        } else {
            self.fwd_word(count1, big, op.is_some())
        };
        // Don't leave the cursor on the end of the line, unless it didn't
        // move forward or visual mode lets it be there.
        if start < self.pos() && self.t.col > 0 && self.gchar().is_empty() && !self.visual() {
            self.t.col = prev_grapheme(self.line(), self.t.col);
            oap.inclusive = true;
        }
        ok || op.is_some()
    }

    fn fwd_word(&mut self, count: usize, big: bool, eol: bool) -> bool {
        for k in (0..count).rev() {
            let sclass = self.cls(big);
            let last_line = self.t.row == self.last_row();
            let i = self.inc();
            if i == -1 || (i >= 1 && last_line) {
                return false;
            }
            if i >= 1 && eol && k == 0 {
                return true;
            }
            if sclass != 0 {
                while self.cls(big) == sclass {
                    let i = self.inc();
                    if i == -1 || (i >= 1 && eol && k == 0) {
                        return true;
                    }
                }
            }
            while self.cls(big) == 0 {
                if self.t.col == 0 && self.line_empty() {
                    break;
                }
                let i = self.inc();
                if i == -1 || (i >= 1 && eol && k == 0) {
                    return true;
                }
            }
        }
        true
    }

    /// Vim's `skip_chars`: move while the class stays the same. True means
    /// it hit the start or end of the text.
    fn skip_chars(&mut self, class: u32, big: bool, forward: bool) -> bool {
        while self.cls(big) == class {
            let r = if forward { self.inc() } else { self.dec() };
            if r == -1 {
                return true;
            }
        }
        false
    }

    fn end_word(&mut self, count: usize, big: bool, mut stop: bool, empty: bool) -> bool {
        for _ in 0..count {
            let sclass = self.cls(big);
            if self.inc() == -1 {
                return false;
            }
            let mut finished = false;
            if self.cls(big) == sclass && sclass != 0 {
                if self.skip_chars(sclass, big, true) {
                    return false;
                }
            } else if !stop || sclass == 0 {
                while self.cls(big) == 0 {
                    if self.t.col == 0 && self.line_empty() && empty {
                        finished = true;
                        break;
                    }
                    if self.inc() == -1 {
                        return false;
                    }
                }
                if !finished && self.skip_chars(self.cls(big), big, true) {
                    return false;
                }
            }
            if !finished {
                self.dec();
            }
            stop = false;
        }
        true
    }

    fn bck_word(&mut self, count: usize, big: bool, mut stop: bool) -> bool {
        'outer: for _ in 0..count {
            let sclass = self.cls(big);
            if self.dec() == -1 {
                return false;
            }
            if !stop || sclass == self.cls(big) || sclass == 0 {
                while self.cls(big) == 0 {
                    if self.t.col == 0 && self.line_empty() {
                        stop = false;
                        continue 'outer;
                    }
                    if self.dec() == -1 {
                        return true;
                    }
                }
                if self.skip_chars(self.cls(big), big, false) {
                    return true;
                }
            }
            self.inc();
            stop = false;
        }
        true
    }

    /// Vim's `searchc`, for `f`, `F`, `t`, `T`, `;` and `,`.
    fn searchc(&mut self, f: Find, count: usize, repeat: bool, oap: &mut Oap) -> bool {
        oap.inclusive = f.forward;
        let line = self.line();
        let mut col = self.t.col;
        let mut buf = [0; 4];
        let target: &str = f.ch.encode_utf8(&mut buf);
        // `;` after `t` doesn't stop on the character right next to the
        // cursor, or it would never move.
        let mut stop = !(repeat && f.till && count == 1);
        for _ in 0..count {
            loop {
                if f.forward {
                    col = next_grapheme(line, col);
                    if col >= line.len() {
                        return false;
                    }
                } else {
                    if col == 0 {
                        return false;
                    }
                    col = prev_grapheme(line, col);
                }
                if stop && &line[col..next_grapheme(line, col)] == target {
                    break;
                }
                stop = true;
            }
        }
        if f.till {
            col = if f.forward {
                prev_grapheme(line, col)
            } else {
                next_grapheme(line, col)
            };
        }
        self.t.col = col;
        self.set_curswant();
        true
    }

    /// Vim's `findpar`, for `{` and `}`. A paragraph ends at an empty line.
    fn findpar(&mut self, inclusive: &mut bool, forward: bool, count: usize) -> bool {
        let mut curr = self.t.row;
        for k in (0..count).rev() {
            let mut did_skip = false;
            let mut first = true;
            loop {
                if !self.t.lines[curr].is_empty() {
                    did_skip = true;
                }
                if !first && did_skip && self.t.lines[curr].is_empty() {
                    break;
                }
                let next = if forward {
                    curr.checked_add(1).filter(|&r| r <= self.last_row())
                } else {
                    curr.checked_sub(1)
                };
                match next {
                    Some(r) => curr = r,
                    None => {
                        if k > 0 {
                            return false;
                        }
                        break;
                    }
                }
                first = false;
            }
        }
        self.t.row = curr;
        let len = self.line().len();
        if curr == self.last_row() && forward && len > 0 {
            self.t.col = prev_grapheme(self.line(), len);
            *inclusive = true;
        } else {
            self.t.col = 0;
        }
        true
    }

    /// Vim's `back_in_line`: go to the start of the word or blanks under
    /// the cursor.
    fn back_in_line(&mut self, big: bool) {
        let sclass = self.cls(big);
        while self.t.col > 0 {
            self.dec();
            if self.cls(big) != sclass {
                self.inc();
                break;
            }
        }
    }

    /// Vim's `bckend_word`, which `current_word` uses to grow a visual
    /// selection backward.
    fn bckend_word(&mut self, big: bool) -> bool {
        let sclass = self.cls(big);
        match self.dec() {
            -1 => return false,
            1 => return true,
            _ => {}
        }
        if sclass != 0 {
            while self.cls(big) == sclass {
                if self.dec() != 0 {
                    return true;
                }
            }
        }
        while self.cls(big) == 0 {
            if self.t.col == 0 && self.line_empty() {
                break;
            }
            if self.dec() != 0 {
                return true;
            }
        }
        true
    }

    /// Vim's `current_word`, for `iw`, `aw`, `iW` and `aW`. In visual
    /// mode, it selects the word if the selection is one character, and
    /// otherwise grows the selection by `count` words at the cursor's end.
    fn current_word(&mut self, oap: &mut Oap, mut count: usize, include: bool, big: bool) -> bool {
        let visual = self.visual();
        let mut inclusive = true;
        let mut include_white = false;
        let mut start = Pos::default();
        if !visual || self.pos() == self.t.vim.visual {
            self.back_in_line(big);
            start = self.pos();
            if (self.cls(big) == 0) == include {
                if !self.end_word(1, big, true, true) {
                    return false;
                }
            } else {
                self.fwd_word(1, big, true);
                if self.t.col == 0 {
                    self.decl();
                } else {
                    self.oneleft();
                }
                if include {
                    include_white = true;
                }
            }
            if visual {
                self.t.vim.visual = start;
            } else {
                oap.start = Some(start);
            }
            count -= 1;
        }
        while count > 0 {
            inclusive = true;
            if visual && self.pos() < self.t.vim.visual {
                // With the cursor at the start, grow backward.
                if self.decl() == -1 {
                    return false;
                }
                if include != (self.cls(big) != 0) {
                    if !self.bck_word(1, big, true) {
                        return false;
                    }
                } else {
                    if !self.bckend_word(big) {
                        return false;
                    }
                    self.incl();
                }
                count -= 1;
                continue;
            }
            if self.incl() == -1 {
                return false;
            }
            if include != (self.cls(big) == 0) {
                if !self.fwd_word(1, big, true) && count > 1 {
                    return false;
                }
                if !self.oneleft() {
                    inclusive = false;
                }
            } else if !self.end_word(1, big, true, true) {
                return false;
            }
            count -= 1;
        }
        if include_white && (self.cls(big) != 0 || (self.t.col == 0 && !inclusive)) {
            // Without blanks after the word, take the ones before it, but
            // not the indent.
            let end = self.pos();
            self.set(start);
            if self.oneleft() {
                self.back_in_line(big);
                if self.cls(big) == 0 && self.t.col > 0 {
                    if visual {
                        self.t.vim.visual = self.pos();
                    } else {
                        oap.start = Some(self.pos());
                    }
                }
            }
            self.set(end);
        }
        if visual {
            // A word is characters, even in a selection of lines.
            self.t.vim.mode = Mode::Visual;
        } else {
            oap.inclusive = inclusive;
        }
        true
    }

    /// Vim's `do_pending_operator`, for an operator after the motion that
    /// moved the cursor from `startpos`.
    fn pending_operator(&mut self, op: Op, startpos: Pos, mut oap: Oap) {
        let old_col = self.t.vim.old_col;
        let cursor = self.pos();
        self.set_curswant();
        // A text object gives its own start, which can even come after
        // where it ends, as `diw` on an empty last line does.
        let from = oap.start.unwrap_or(startpos);
        let (start, mut end) = if from < cursor {
            (from, cursor)
        } else {
            (cursor, from)
        };
        let mut end_adjusted = false;
        self.set(start);
        // An exclusive motion that ends at the start of a line ends at the
        // end of the line before instead, and covers whole lines if it
        // started in the indent.
        if !oap.linewise
            && !oap.inclusive
            && !oap.no_adjust_end
            && end.col == 0
            && end.row > start.row
        {
            end_adjusted = true;
            end.row -= 1;
            if self.inindent() {
                oap.linewise = true;
            } else {
                let line = &self.t.lines[end.row];
                end.col = line.len();
                if end.col > 0 {
                    end.col = prev_grapheme(line, end.col);
                    oap.inclusive = true;
                }
            }
        }
        self.apply_op(op, start, end, oap, end_adjusted, old_col);
    }

    /// Whether an operator's region has nothing in it, as Vim's
    /// `oap->empty`.
    fn region_empty(&self, op: Op, start: Pos, end: Pos, oap: &Oap) -> bool {
        !oap.linewise
            && start == end
            && (!oap.inclusive || (op == Op::Yank && self.gchar_at(end).is_empty()))
    }

    /// The rest of Vim's `do_pending_operator`: run the operator from
    /// `start` to `end`, with the cursor on `start`.
    fn apply_op(
        &mut self,
        op: Op,
        start: Pos,
        end: Pos,
        mut oap: Oap,
        end_adjusted: bool,
        old_col: usize,
    ) {
        let empty = self.region_empty(op, start, end, &oap);
        match op {
            Op::Format { keep } => self.op_format(start.row, end.row, end_adjusted, keep),
            Op::Yank => {
                if oap.linewise {
                    self.yank_lines(start.row, end.row);
                } else {
                    self.yank_chars(start, end, oap.inclusive, oap.visual);
                }
                self.set(start);
            }
            Op::Delete | Op::Change => {
                self.delete(op, start, end, &mut oap, empty);
                if op == Op::Change {
                    self.start_insert();
                } else if oap.linewise && !end_adjusted {
                    // This sets `curswant`, but leaves it out of date, so
                    // the next command takes it from the cursor.
                    self.coladvance(old_col);
                    self.t.vim.curswant = old_col;
                }
            }
        }
    }

    fn inclusive_end(&self, end: Pos, inclusive: bool) -> Pos {
        if inclusive {
            Pos {
                row: end.row,
                col: next_grapheme(&self.t.lines[end.row], end.col),
            }
        } else {
            end
        }
    }

    /// Vim's `op_yank_reg` for characters. Characters from the start of a
    /// line to the start of a later one are whole lines, so the register
    /// holds them as lines, unless they were selected in visual mode.
    fn yank_chars(&mut self, start: Pos, end: Pos, inclusive: bool, visual: bool) {
        if !inclusive && !visual && start.col == 0 && end.col == 0 && end.row > start.row {
            return self.yank_lines(start.row, end.row - 1);
        }
        let to = self.inclusive_end(end, inclusive);
        *self.reg = Register::new(&self.text(start, to), false);
    }

    fn yank_lines(&mut self, from: usize, to: usize) {
        *self.reg = Register::new(&self.t.lines[from..=to].join("\n"), true);
    }

    /// Vim's `op_delete`, which `op_change` also uses.
    fn delete(&mut self, op: Op, start: Pos, end: Pos, oap: &mut Oap, empty: bool) {
        if self.t.vim.emptied {
            // Vim saves the empty text for undo before changing it, but
            // not before deleting it.
            if op == Op::Change {
                self.begin_change();
            }
            return;
        }
        if empty {
            self.begin_change();
            return;
        }
        // A delete over several lines that leaves only blanks after it
        // takes the whole lines, as `d}` does, but not a selection.
        if !oap.linewise
            && !oap.visual
            && end.row > start.row
            && op == Op::Delete
            && self.inindent()
        {
            let to = self.inclusive_end(end, oap.inclusive);
            let rest = &self.t.lines[to.row][to.col..];
            if rest.trim_start_matches([' ', '\t']).is_empty() {
                oap.linewise = true;
            }
        }
        if oap.linewise {
            self.yank_lines(start.row, end.row);
            // Vim deletes the lines after the first one with the cursor on
            // the second, so that's where undo puts it back.
            if op == Op::Change && end.row > start.row {
                self.t.row += 1;
            }
            self.begin_change();
            if op == Op::Change {
                self.t.lines.drain(start.row + 1..=end.row);
                self.t.lines[start.row].clear();
                self.set(Pos {
                    row: start.row,
                    col: 0,
                });
            } else {
                self.t.lines.drain(start.row..=end.row);
                if self.t.lines.is_empty() {
                    self.t.lines.push(String::new());
                    self.t.vim.emptied = true;
                }
                self.t.row = start.row.min(self.last_row());
                self.beginline(true, false);
            }
            return;
        }
        // Deleting nothing from an empty line leaves the register alone.
        if end.row == start.row && op == Op::Delete && self.t.lines[start.row].is_empty() {
            return;
        }
        self.yank_chars(start, end, oap.inclusive, oap.visual);
        self.remove(start, self.inclusive_end(end, oap.inclusive));
    }

    /// Vim's `do_put`, for `p` and `P`.
    fn put(&mut self, count: usize, after: bool) {
        let reg = self.reg.clone();
        self.put_reg(&reg, count, after, reg.linewise);
    }

    /// Put `reg`, as lines if `lines` even if it holds characters, as
    /// Vim's `PUT_LINE`.
    fn put_reg(&mut self, reg: &Register, count: usize, after: bool, lines: bool) {
        if lines {
            let lines: Vec<String> = reg.text.split('\n').map(str::to_string).collect();
            let row = if after { self.t.row + 1 } else { self.t.row };
            self.begin_change();
            let all = std::iter::repeat_n(lines, count).flatten();
            self.t.lines.splice(row..row, all);
            self.t.vim.emptied = false;
            self.t.row = row;
            self.beginline(true, false);
            self.set_curswant();
            return;
        }
        if !reg.set {
            return;
        }
        // Undo puts the cursor back where it was, not where the text went.
        self.begin_change();
        if reg.text.is_empty() {
            // Vim still forgets the column the cursor wanted.
            self.set_curswant();
            return;
        }
        if after && !self.gchar().is_empty() {
            self.t.col = next_grapheme(self.line(), self.t.col);
        }
        let start = self.pos();
        self.insert(&reg.text.repeat(count));
        self.t.vim.emptied = false;
        if reg.text.contains('\n') {
            self.set(start);
        } else {
            self.oneleft();
        }
        self.set_curswant();
    }

    // Formatting, for `gq` and `gw`. It follows Vim's `op_format`,
    // `format_lines` and `internal_format` with the settings of Neovim's
    // gitcommit ftplugin: 'textwidth' is the box's text width,
    // 'formatoptions' is `tjln`, 'formatlistpat' is gitcommit's,
    // 'nojoinspaces', and 'autoindent' and 'expandtab' are on.

    /// `gq` and `gw`, as Vim's `nv_g_cmd` and `nv_operator`: start the
    /// operator, or work on lines if it is the same one again, as `gqgq`.
    /// In visual mode, format the selected lines.
    fn format_key(&mut self, keep: bool) {
        let op = Op::Format { keep };
        self.t.vim.format_start = self.pos();
        if self.visual() {
            let (start, end, _) = self.visual_region(false, true);
            self.op_format(start.row, end.row, false, keep);
            self.t.vim.clear_command();
            return;
        }
        match self.t.vim.op {
            Some((o, _)) if o == op => self.run_motion(Motion::Lines),
            Some(_) => self.t.vim.clear_command(),
            None => {
                let count0 = std::mem::take(&mut self.t.vim.count);
                self.t.vim.op = Some((op, count0));
            }
        }
    }

    /// Vim's `comp_textwidth` for `gq`: the box's text width, or 79
    /// without one.
    fn textwidth(&self) -> usize {
        match self.t.text_width {
            Some(w) if w > 0 => w,
            _ => 79,
        }
    }

    /// Vim's `op_format`: format the lines from `start` to `end`. `gq`
    /// leaves the cursor on the first non-blank of the last line it
    /// formatted, and `gw` (`keep`) leaves it on the same text as before.
    fn op_format(&mut self, start: usize, end: usize, end_adjusted: bool, keep: bool) {
        let cursor_start = self.t.vim.format_start;
        // Undo puts the cursor back where the command was typed, and Vim
        // saves all the lines for it.
        self.set(cursor_start);
        self.begin_change();
        self.save_rows(start, end);
        let mut saved = keep.then_some(cursor_start);
        self.t.row = start;
        self.t.col = 0;
        self.format_lines(end - start + 1, &mut saved);
        // After a motion that stopped short of a line, as `gq}` does,
        // go on to that line.
        if end_adjusted && self.t.row < self.last_row() {
            self.t.row += 1;
        }
        self.beginline(true, false);
        if let Some(p) = saved {
            self.set(p);
            self.check_cursor();
        }
    }

    /// Vim's `fmt_check_par`: whether a line is not part of a paragraph,
    /// because it is blank, or starts with a form feed, as Vim's
    /// `startPS` sees it with 'paragraphs' and 'sections' empty.
    fn fmt_check_par(&self, row: usize) -> bool {
        let line = &self.t.lines[row];
        line.len() == blanks(line) || line.starts_with('\x0c')
    }

    /// Vim's `format_lines` for `count` lines from the cursor's. Each
    /// paragraph is joined into one line, which `internal_format` breaks
    /// again. A list item, which gitcommit's 'formatlistpat' finds,
    /// starts a new paragraph, and its other lines line up with its text.
    fn format_lines(&mut self, count: usize, saved: &mut Option<Pos>) {
        let tw = self.textwidth();
        // A line that grows longer than this is formatted before more is
        // joined to it.
        let max_len = tw * 3;
        let first_line = self.t.row;
        let mut is_not_par = first_line == 0 || self.fmt_check_par(first_line - 1);
        let mut next_is_not_par = self.fmt_check_par(first_line);
        let mut is_end_par = is_not_par || next_is_not_par;
        let mut prev_is_end_par = false;
        let mut next_is_start_par = false;
        let mut advance = true;
        let mut second_indent = None;
        let mut first_par_line = true;
        let mut need_set_indent = true;
        let mut force_format = false;
        for left in (1..=count).rev() {
            if advance {
                if left != count {
                    self.t.row += 1;
                }
                prev_is_end_par = is_end_par;
                is_not_par = next_is_not_par;
            }
            let row = self.t.row;
            let last = self.last_row();
            if left == 1 || row == last {
                next_is_not_par = true;
            } else {
                next_is_not_par = self.fmt_check_par(row + 1);
                next_is_start_par = number_indent(&self.t.lines[row + 1]).is_some_and(|n| n > 0);
            }
            advance = true;
            is_end_par = is_not_par || next_is_not_par || next_is_start_par;
            if is_not_par {
                continue;
            }
            // The first line of a list item sets the indent of its other
            // lines.
            if first_par_line && prev_is_end_par && row < last {
                second_indent = number_indent(&self.t.lines[row]);
            }
            if is_end_par || force_format {
                if need_set_indent {
                    let indent = width(&self.t.lines[row][..blanks(&self.t.lines[row])], TAB);
                    self.fmt_set_indent(row, indent, saved);
                }
                // Format from the last character that isn't a space.
                let line = &self.t.lines[row];
                let mut col = prev_grapheme(line, line.len());
                while col > 0 && line[col..].starts_with(is_space) {
                    col = prev_grapheme(line, col);
                }
                self.t.col = col;
                self.internal_format(tw, second_indent, saved);
                second_indent = None;
                need_set_indent = is_end_par;
                if is_end_par {
                    first_par_line = true;
                }
                force_format = false;
            }
            if !is_end_par {
                // Join the next line to this one.
                advance = false;
                let row = self.t.row;
                if second_indent.is_some_and(|n| n > 0) {
                    let n = blanks(&self.t.lines[row + 1]);
                    if n > 0 {
                        self.t.lines[row + 1].drain(..n);
                        col_adjust(saved, row + 1, 0, 0, -(n as isize), 0);
                    }
                }
                self.fmt_join(row, saved);
                first_par_line = false;
                force_format = self.t.lines[row].len() > max_len;
            }
        }
    }

    /// Vim's `internal_format`: break the cursor's line at blanks until
    /// the text up to the cursor fits in `tw` columns. The cursor stays
    /// on the same character, which ends up on the last line. The first
    /// new line is indented by `second_indent`, or by the indent a list
    /// item's text has, and the others as the line before them.
    fn internal_format(
        &mut self,
        tw: usize,
        mut second_indent: Option<usize>,
        saved: &mut Option<Pos>,
    ) {
        let mut first_line = true;
        loop {
            let line = &self.t.lines[self.t.row];
            let virtcol = cells(line, TAB)
                .find(|c| c.byte >= self.t.col)
                .map_or_else(|| width(line, TAB), |c| c.col + c.width);
            if virtcol <= tw {
                break;
            }
            let startcol = self.t.col;
            if startcol == 0 {
                break;
            }
            // The column where text would reach past the text width.
            let wantcol = cells(line, TAB)
                .find(|c| tw < c.col + c.width)
                .map_or(line.len(), |c| c.byte);
            // Look back from the cursor for the last blanks that start
            // within the text width, or failing that the first blanks.
            let blank = |col: usize| is_blank(&line[col..next_grapheme(line, col)]);
            let mut col = startcol;
            let mut foundcol = 0;
            loop {
                if blank(col) {
                    while col > 0 && blank(col) {
                        col = prev_grapheme(line, col);
                    }
                    if col == 0 && blank(col) {
                        // Only blanks before it, which are the indent.
                        break;
                    }
                    col = next_grapheme(line, col);
                    foundcol = col;
                    if col <= wantcol {
                        break;
                    }
                }
                if col == 0 {
                    break;
                }
                col = prev_grapheme(line, col);
            }
            if foundcol == 0 {
                // No blanks to break at.
                self.t.col = startcol;
                break;
            }
            let mut text = foundcol;
            while blank(text) {
                text = next_grapheme(line, text);
            }
            let startcol = startcol.saturating_sub(text);
            let mut newcol = self.fmt_open_line(foundcol, saved);
            let row = self.t.row;
            if first_line {
                if second_indent.is_none() {
                    second_indent = number_indent(&self.t.lines[row]);
                }
                if let Some(n) = second_indent
                    && self.fmt_set_indent(row + 1, n, saved)
                {
                    newcol = n;
                }
                first_line = false;
            }
            self.t.row = row + 1;
            self.t.col = (newcol + startcol).min(self.t.lines[row + 1].len());
        }
    }

    /// Vim's `set_indent` with 'expandtab': make the indent of line `row`
    /// `size` spaces.
    /// Returns whether that changed anything.
    fn fmt_set_indent(&mut self, row: usize, size: usize, saved: &mut Option<Pos>) -> bool {
        let line = &mut self.t.lines[row];
        let old = blanks(line);
        if old == size && line[..old].bytes().all(|b| b == b' ') {
            return false;
        }
        line.replace_range(..old, &" ".repeat(size));
        if let Some(p) = saved
            && p.row == row
        {
            if p.col >= old {
                p.col = p.col + size - old;
            } else if p.col >= size {
                p.col = size;
            }
        }
        true
    }

    /// Vim's `open_line` as `internal_format` uses it: break the cursor's
    /// line at `at`, dropping the blanks there, and indent the new line
    /// as the old one was, as 'autoindent' does. Returns the length of
    /// that indent.
    fn fmt_open_line(&mut self, at: usize, saved: &mut Option<Pos>) -> usize {
        let row = self.t.row;
        let line = &self.t.lines[row];
        let indent = width(&line[..blanks(line)], TAB);
        let mut skip = at;
        while is_blank(&line[skip..next_grapheme(line, skip)]) {
            skip = next_grapheme(line, skip);
        }
        let new = format!("{}{}", " ".repeat(indent), &line[skip..]);
        self.t.lines[row].truncate(at);
        self.t.lines.insert(row + 1, new);
        if let Some(p) = saved
            && p.row > row
        {
            p.row += 1;
        }
        // What came after the break moves to the new line.
        col_adjust(saved, row, skip, 1, indent as isize - skip as isize, 0);
        indent
    }

    /// Vim's `do_join` of line `row` and the next, with 'nojoinspaces',
    /// as formatting uses it.
    fn fmt_join(&mut self, row: usize, saved: &mut Option<Pos>) {
        let next = self.t.lines.remove(row + 1);
        let removed = blanks(&next);
        let rest = &next[removed..];
        let line = &mut self.t.lines[row];
        let end = line.chars().next_back();
        let space = !rest.is_empty()
            && !rest.starts_with(')')
            && !line.is_empty()
            && end != Some('\t')
            && end != Some(' ');
        let at = line.len() as isize;
        if space {
            line.push(' ');
        }
        line.push_str(rest);
        let spaces_removed = removed as isize - isize::from(space);
        col_adjust(saved, row + 1, 0, -1, at - spaces_removed, spaces_removed);
        if let Some(p) = saved
            && p.row > row + 1
        {
            p.row -= 1;
        }
    }

    /// Vim's `do_join`, for `J`.
    fn join(&mut self, count0: usize) {
        // A count past the last line joins the lines up to it, which
        // can be just the one the cursor is on.
        let mut count = count0.max(2);
        if self.t.row + count - 1 > self.last_row() {
            if count <= 2 {
                return;
            }
            count = self.last_row() - self.t.row + 1;
        }
        self.begin_change();
        let row = self.t.row;
        let parts: Vec<String> = self.t.lines.drain(row + 1..row + count).collect();
        let mut joined = std::mem::take(&mut self.t.lines[row]);
        // The last character of the line joined before, as Vim's
        // `endcurr1`. A space goes between the lines unless that line
        // ends in a blank, or the next one starts with `)`.
        let mut end = joined.chars().next_back();
        let mut col = 0;
        for p in parts {
            let rest = p.trim_start_matches([' ', '\t']);
            let space = !rest.is_empty()
                && !rest.starts_with(')')
                && !joined.is_empty()
                && end != Some('\t')
                && end != Some(' ');
            col = joined.len();
            if space {
                joined.push(' ');
            }
            joined.push_str(rest);
            end = rest.chars().next_back();
        }
        self.t.lines[row] = joined;
        // Vim puts the line back even when it joined nothing to it, and
        // the text is no longer `ML_EMPTY` after that.
        self.t.vim.emptied = false;
        self.t.col = col;
        self.set_curswant();
    }

    /// Vim's `n_swapchar`, for `~`.
    fn swap_case(&mut self, count: usize) {
        if self.line_empty() {
            return;
        }
        self.begin_change();
        for _ in 0..count {
            let line = &self.t.lines[self.t.row];
            let end = next_grapheme(line, self.t.col);
            let g = &line[self.t.col..end];
            let mut chars = g.chars();
            if let Some(c) = chars.next() {
                let swapped = convert(c, Case::Toggle);
                if swapped != c {
                    let mut s = String::from(swapped);
                    s.push_str(chars.as_str());
                    let col = self.t.col;
                    self.t.lines[self.t.row].replace_range(col..end, &s);
                }
            }
            self.inc();
            if self.gchar().is_empty() {
                break;
            }
        }
        self.set_curswant();
    }

    /// Vim's `nv_replace`, for `r`.
    fn replace(&mut self, count: usize, c: char) {
        let line = self.line();
        let rest = &line[self.t.col..];
        if rest.graphemes(true).count() < count {
            return;
        }
        let end = rest
            .grapheme_indices(true)
            .nth(count)
            .map_or(line.len(), |(i, _)| self.t.col + i);
        self.begin_change();
        let col = self.t.col;
        let s: String = std::iter::repeat_n(c, count).collect();
        self.t.lines[self.t.row].replace_range(col..end, &s);
        self.t.col = col + s.len() - c.len_utf8();
        self.set_curswant();
    }

    // Visual mode. The motions work as in normal mode, but can put the
    // cursor on the end of a line. The other keys run an operator on the
    // selection, as Vim's `nv_*` functions do when `VIsual_active` is
    // set, and then `do_pending_operator` takes the selection for the
    // region.

    fn visual_key(&mut self, key: &KeyEvent, ch: Option<char>, count0: usize) -> Outcome {
        let Some(c) = ch else {
            if key.code == KeyCode::Delete {
                self.visual_operator(Op::Delete, false);
                return Outcome::Handled;
            }
            return Outcome::Ignored;
        };
        match c {
            'v' | 'V' => {
                let mode = if c == 'v' {
                    Mode::Visual
                } else {
                    Mode::VisualLine
                };
                // The same key again leaves visual mode.
                self.t.vim.mode = if self.t.vim.mode == mode {
                    Mode::Normal
                } else {
                    mode
                };
            }
            'o' | 'O' => {
                let cursor = self.pos();
                let fixed = std::mem::replace(&mut self.t.vim.visual, cursor);
                self.set(fixed);
                self.set_curswant();
            }
            // Vim's `v_visop`: the capitals work on whole lines.
            'd' | 'x' => self.visual_operator(Op::Delete, false),
            'X' | 'D' => self.visual_operator(Op::Delete, true),
            'c' | 's' => self.visual_operator(Op::Change, false),
            'C' | 'S' | 'R' => self.visual_operator(Op::Change, true),
            'y' => self.visual_operator(Op::Yank, false),
            'Y' => self.visual_operator(Op::Yank, true),
            'J' => {
                let (start, end, _) = self.visual_region(false, true);
                self.join(end.row - start.row + 1);
            }
            '~' => self.visual_case(Case::Toggle),
            'u' => self.visual_case(Case::Lower),
            'U' => self.visual_case(Case::Upper),
            'r' => self.t.vim.pending = Pending::Replace,
            'p' | 'P' => self.visual_put(count0.max(1), c == 'P'),
            'I' | 'A' => self.visual_insert(c == 'A'),
            'i' | 'a' => {
                self.t.vim.count = count0;
                self.t.vim.pending = Pending::Object { inner: c == 'i' };
            }
            ':' => {
                // Vim would run the command on the selected lines. These
                // commands only save or cancel, so leave visual mode.
                self.t.vim.mode = Mode::Normal;
                self.t.vim.cmdline = Some(String::new());
            }
            _ => return Outcome::Ignored,
        }
        Outcome::Handled
    }

    /// The visual part of Vim's `do_pending_operator`: leave visual mode
    /// and give the region the selection covers, with the cursor on its
    /// start. `lines` makes it whole lines, as the capitals do, and
    /// `on_lines` is for an operator that always works on lines, as Vim's
    /// `op_on_lines`.
    fn visual_region(&mut self, lines: bool, on_lines: bool) -> (Pos, Pos, Oap) {
        let lines = lines || self.t.vim.mode == Mode::VisualLine;
        self.t.vim.mode = Mode::Normal;
        let cursor = self.pos();
        let mut from = self.t.vim.visual;
        if lines {
            from.col = 0;
        }
        let (start, mut end) = if from < cursor {
            (from, cursor)
        } else {
            (cursor, from)
        };
        self.set(start);
        self.set_curswant();
        let mut oap = Oap {
            visual: true,
            linewise: lines,
            inclusive: true,
            ..Oap::default()
        };
        // A selection that ends on the end of a line takes the line break.
        if !lines && self.gchar_at(end).is_empty() {
            oap.inclusive = false;
            if !on_lines && end.row < self.last_row() {
                end = Pos {
                    row: end.row + 1,
                    col: 0,
                };
            }
        }
        (start, end, oap)
    }

    fn visual_operator(&mut self, op: Op, lines: bool) {
        let old_col = self.t.vim.old_col;
        let (start, end, oap) = self.visual_region(lines, false);
        self.apply_op(op, start, end, oap, false, old_col);
    }

    /// The first and last characters that `op_tilde` and `op_replace`
    /// change. The last one comes before the first when there are none.
    fn char_region(&self, start: Pos, mut end: Pos, oap: &Oap) -> (Pos, Pos) {
        if oap.linewise {
            let line = &self.t.lines[end.row];
            end.col = prev_grapheme(line, line.len());
            return (
                Pos {
                    row: start.row,
                    col: 0,
                },
                end,
            );
        }
        if !oap.inclusive {
            // Vim's `dec`.
            if end.col > 0 {
                end.col = prev_grapheme(&self.t.lines[end.row], end.col);
            } else if end.row > 0 {
                end.row -= 1;
                end.col = self.t.lines[end.row].len();
            }
        }
        (start, end)
    }

    /// Change each character from `from` through `to` with `f`, leaving
    /// the line breaks.
    fn map_graphemes(&mut self, from: Pos, to: Pos, mut f: impl FnMut(&str) -> String) {
        let rows = self.t.lines.iter_mut().enumerate();
        for (row, line) in rows.take(to.row + 1).skip(from.row) {
            let a = if row == from.row { from.col } else { 0 };
            let b = if row == to.row {
                next_grapheme(line, to.col)
            } else {
                line.len()
            };
            if a >= b {
                continue;
            }
            let mut out = line[..a].to_string();
            for g in line[a..b].graphemes(true) {
                out.push_str(&f(g));
            }
            out.push_str(&line[b..]);
            *line = out;
        }
    }

    /// Vim's `op_tilde`, for `~`, `u` and `U`. Like Vim, it changes the
    /// first `char` of each character and leaves composing ones alone.
    fn visual_case(&mut self, case: Case) {
        let (start, end, oap) = self.visual_region(false, false);
        self.begin_change();
        self.save_rows(start.row, end.row);
        let (from, to) = self.char_region(start, end, &oap);
        self.map_graphemes(from, to, |g| {
            let mut chars = g.chars();
            let mut out: String = chars.next().map(|c| convert(c, case)).into_iter().collect();
            out.push_str(chars.as_str());
            out
        });
    }

    /// Vim's `op_replace`, for `r`.
    fn visual_replace(&mut self, c: char) {
        let (start, end, oap) = self.visual_region(false, false);
        if self.t.vim.emptied || self.region_empty(Op::Delete, start, end, &oap) {
            return;
        }
        self.begin_change();
        self.save_rows(start.row, end.row);
        let (from, to) = self.char_region(start, end, &oap);
        self.map_graphemes(from, to, |_| c.to_string());
        self.set(from);
    }

    /// `I` and `A`, which `v_visop` makes work on lines. `op_insert` then
    /// starts insert mode where the first line of the selection starts, or
    /// after where its last line ends.
    fn visual_insert(&mut self, append: bool) {
        let to_end = self.t.vim.curswant == usize::MAX;
        let (start, end, _) = self.visual_region(true, false);
        if append {
            // Vim stays before the last character if it starts in the
            // display column the selection starts in. It only works that
            // out for one line that `$` didn't end, and otherwise uses
            // columns from an earlier command, which this takes to
            // differ.
            let line = &self.t.lines[end.row];
            let differ = end.row != start.row || to_end || {
                let start_col = width(&line[..start.col], TAB);
                let end_col = cells(line, TAB)
                    .find(|c| c.byte == end.col)
                    .map_or(width(&line[..end.col], TAB), |c| c.col + c.width - 1);
                start_col != end_col
            };
            self.set(end);
            self.check_cursor();
            if !self.line_empty() && differ {
                self.t.col = next_grapheme(self.line(), self.t.col);
            }
        }
        self.start_insert();
    }

    /// `iw`, `aw`, `iW` and `aW`, which select a word or grow the
    /// selection, as Vim's `nv_object`.
    fn visual_object(&mut self, inner: bool, big: bool) {
        let count1 = std::mem::take(&mut self.t.vim.count).max(1);
        self.current_word(&mut Oap::default(), count1, !inner, big);
        self.set_curswant();
        self.t.vim.clear_command();
    }

    /// Vim's `nv_put` in visual mode: replace the selection with the
    /// register. `p` leaves what it replaced in the register, and `P`
    /// leaves the register as it was.
    fn visual_put(&mut self, count: usize, keep: bool) {
        let reg = self.reg.clone();
        let lines = self.t.vim.mode == Mode::VisualLine;
        let (start, end, oap) = self.visual_region(false, false);
        let empty = self.region_empty(Op::Delete, start, end, &oap);
        self.apply_op(Op::Delete, start, end, oap, false, 0);
        if keep {
            *self.reg = reg.clone();
        }
        let emptied = self.t.vim.emptied;
        // Vim puts after the cursor when the delete left it before where
        // the selection started, at the end of a line or of the text.
        let mut after = false;
        if lines {
            after = self.t.row < start.row;
        } else if !empty && self.t.col > 0 && self.gchar().is_empty() {
            self.t.col = prev_grapheme(self.line(), self.t.col);
            after = true;
        }
        if !reg.set {
            return;
        }
        if reg.linewise && !lines {
            // Lines go between the two halves of the line, as Vim's
            // `PUT_LINE_SPLIT`.
            self.begin_change();
            let mut at = self.t.col;
            if after && !self.gchar().is_empty() {
                at = next_grapheme(self.line(), at);
            }
            let row = self.t.row;
            let tail = self.t.lines[row].split_off(at);
            self.t.lines.insert(row + 1, tail);
            after = true;
        }
        self.put_reg(&reg, count, after, reg.linewise || lines);
        // Deleting every line left an empty one, which goes now.
        if emptied && self.t.lines.len() > 1 && self.t.lines[self.last_row()].is_empty() {
            self.t.lines.pop();
            if self.t.row > self.last_row() {
                self.t.row = self.last_row();
                self.coladvance(usize::MAX);
            }
        }
    }
}

/// Change the case of a character, if it has one other case, as Vim's
/// `swapchar`. Vim makes `ß` into `ẞ`, where Rust gives `SS`.
fn convert(c: char, case: Case) -> char {
    fn single(mut it: impl Iterator<Item = char>) -> Option<char> {
        let c = it.next()?;
        it.next().is_none().then_some(c)
    }
    if c == 'ß' && case != Case::Lower {
        'ẞ'
    } else if c.is_lowercase() && case != Case::Lower {
        single(c.to_uppercase()).unwrap_or(c)
    } else if c.is_uppercase() && case != Case::Upper {
        single(c.to_lowercase()).unwrap_or(c)
    } else {
        c
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    /// A text box in normal mode with the cursor at `(row, col)`.
    fn normal(text: &str, row: usize, col: usize) -> (TextArea, Register) {
        let mut t = TextArea::with_text(true, text);
        t.set_vim_mode(Mode::Normal);
        t.set_cursor(row, col);
        (t, Register::default())
    }

    /// Send each character of `keys` as a key, and return the last
    /// outcome.
    fn send(t: &mut TextArea, reg: &mut Register, keys: &str) -> Outcome {
        let mut out = Outcome::Ignored;
        for c in keys.chars() {
            out = t.handle_key_with(key(KeyCode::Char(c)), Some(reg));
        }
        out
    }

    fn send_code(t: &mut TextArea, reg: &mut Register, code: KeyCode) -> Outcome {
        t.handle_key_with(key(code), Some(reg))
    }

    #[test]
    fn starts_in_insert_mode_and_esc_goes_to_normal() {
        let mut t = TextArea::new(true);
        let mut reg = Register::default();
        assert_eq!(t.vim_mode(), Mode::Insert);
        assert_eq!(t.vim_status(), "-- INSERT --");
        send(&mut t, &mut reg, "abc");
        assert_eq!(send_code(&mut t, &mut reg, KeyCode::Esc), Outcome::Handled);
        assert_eq!(t.vim_mode(), Mode::Normal);
        assert_eq!(t.vim_status(), "-- NORMAL --");
        // Esc moves back onto the last character typed.
        assert_eq!(t.cursor(), (0, 2));
        send(&mut t, &mut reg, "x");
        assert_eq!(t.text(), "ab");
    }

    #[test]
    fn single_line_boxes_have_no_modes() {
        let mut t = TextArea::new(false);
        let mut reg = Register::default();
        send(&mut t, &mut reg, "dd");
        assert_eq!(t.text(), "dd");
        assert_eq!(send_code(&mut t, &mut reg, KeyCode::Esc), Outcome::Cancel);
    }

    #[test]
    fn status_shows_the_unfinished_command() {
        let (mut t, mut reg) = normal("abc", 0, 0);
        send(&mut t, &mut reg, "2d3");
        assert_eq!(t.vim_status(), "-- NORMAL -- 2d3");
        // Esc drops the command without leaving the text box.
        assert_eq!(send_code(&mut t, &mut reg, KeyCode::Esc), Outcome::Handled);
        assert_eq!(t.vim_status(), "-- NORMAL --");
        send(&mut t, &mut reg, ":w");
        assert_eq!(t.vim_status(), ":w");
    }

    #[test]
    fn esc_in_normal_mode_cancels() {
        let (mut t, mut reg) = normal("abc", 0, 0);
        assert_eq!(send_code(&mut t, &mut reg, KeyCode::Esc), Outcome::Cancel);
    }

    #[test]
    fn ex_commands_submit_or_cancel() {
        for (cmd, out) in [
            (":wq", Outcome::Submit),
            (":x", Outcome::Submit),
            (":q", Outcome::Cancel),
            (":q!", Outcome::Cancel),
            (":cq", Outcome::Cancel),
            (":s", Outcome::Handled),
        ] {
            let (mut t, mut reg) = normal("abc", 0, 0);
            send(&mut t, &mut reg, cmd);
            assert_eq!(send_code(&mut t, &mut reg, KeyCode::Enter), out, "{cmd}");
            assert_eq!(t.text(), "abc");
            assert_eq!(t.vim_status(), "-- NORMAL --");
        }
        // Backspace past the colon leaves the command line.
        let (mut t, mut reg) = normal("abc", 0, 0);
        send(&mut t, &mut reg, ":");
        send_code(&mut t, &mut reg, KeyCode::Backspace);
        assert_eq!(t.vim_status(), "-- NORMAL --");
    }

    #[test]
    fn zz_submits_and_zq_cancels() {
        let (mut t, mut reg) = normal("abc", 0, 0);
        assert_eq!(send(&mut t, &mut reg, "ZZ"), Outcome::Submit);
        let (mut t, mut reg) = normal("abc", 0, 0);
        assert_eq!(send(&mut t, &mut reg, "ZQ"), Outcome::Cancel);
    }

    #[test]
    fn ctrl_enter_submits_in_both_modes() {
        let ctrl_enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL);
        let (mut t, mut reg) = normal("abc", 0, 0);
        assert_eq!(
            t.handle_key_with(ctrl_enter, Some(&mut reg)),
            Outcome::Submit
        );
        t.set_vim_mode(Mode::Insert);
        assert_eq!(
            t.handle_key_with(ctrl_enter, Some(&mut reg)),
            Outcome::Submit
        );
    }

    // Neovim caches a column for Home and `|` in a way that the tests
    // against it can't follow, so these check them here.

    #[test]
    fn home_goes_to_the_first_column_whatever_the_count() {
        let (mut t, mut reg) = normal("abcdef\nabcdef", 0, 4);
        send(&mut t, &mut reg, "3");
        send_code(&mut t, &mut reg, KeyCode::Home);
        assert_eq!(t.cursor(), (0, 0));
        // `j` aims for the column Home went to.
        send(&mut t, &mut reg, "j");
        assert_eq!(t.cursor(), (1, 0));
    }

    #[test]
    fn bar_goes_to_a_display_column() {
        let (mut t, mut reg) = normal("a\tbc\n日本語です", 0, 0);
        send(&mut t, &mut reg, "6|");
        assert_eq!(t.cursor(), (0, 3));
        // Column 5 is in the middle of a wide character, so `j` stops on
        // it.
        send(&mut t, &mut reg, "j");
        assert_eq!(t.cursor(), (1, 6));
        send(&mut t, &mut reg, "|");
        assert_eq!(t.cursor(), (1, 0));
        // Past the end it stops on the last character.
        send(&mut t, &mut reg, "99|");
        assert_eq!(t.cursor(), (1, 12));
        // Column 2 is in the middle of the first character.
        send(&mut t, &mut reg, "d2|");
        assert_eq!(t.text(), "a\tbc\nす");
        assert_eq!(reg.text(), "日本語で");
    }

    #[test]
    fn home_in_insert_mode() {
        let mut t = TextArea::with_text(true, "abc\nabcdef");
        let mut reg = Register::default();
        t.set_cursor(1, 5);
        send_code(&mut t, &mut reg, KeyCode::Home);
        assert_eq!(t.cursor(), (1, 0));
        send_code(&mut t, &mut reg, KeyCode::Up);
        assert_eq!(t.cursor(), (0, 0));
        send(&mut t, &mut reg, "x");
        assert_eq!(t.text(), "xabc\nabcdef");
        // Home ended the step before it, so undo takes back only the x.
        send_code(&mut t, &mut reg, KeyCode::Esc);
        send(&mut t, &mut reg, "u");
        assert_eq!(t.text(), "abc\nabcdef");
    }

    #[test]
    fn undo_and_redo() {
        let (mut t, mut reg) = normal("one\ntwo\nthree", 1, 1);
        send(&mut t, &mut reg, "ddp");
        assert_eq!(t.text(), "one\nthree\ntwo");
        send(&mut t, &mut reg, "uu");
        assert_eq!(t.text(), "one\ntwo\nthree");
        assert_eq!(t.cursor(), (1, 1));
        let ctrl_r = KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL);
        t.handle_key_with(ctrl_r, Some(&mut reg));
        assert_eq!(t.text(), "one\nthree");
        assert_eq!(reg.text(), "two");
        assert!(reg.linewise());
    }

    #[test]
    fn visual_mode_starts_switches_and_ends() {
        let (mut t, mut reg) = normal("abc def", 0, 0);
        send(&mut t, &mut reg, "v");
        assert_eq!(t.vim_mode(), Mode::Visual);
        assert_eq!(t.vim_status(), "-- VISUAL --");
        send(&mut t, &mut reg, "2i");
        assert_eq!(t.vim_status(), "-- VISUAL -- 2i");
        send_code(&mut t, &mut reg, KeyCode::Esc);
        assert_eq!(t.vim_mode(), Mode::Normal);
        send(&mut t, &mut reg, "V");
        assert_eq!(t.vim_status(), "-- VISUAL LINE --");
        send(&mut t, &mut reg, "v");
        assert_eq!(t.vim_mode(), Mode::Visual);
        // The same key again leaves it, and Esc leaves it without leaving
        // the box.
        send(&mut t, &mut reg, "v");
        assert_eq!(t.vim_mode(), Mode::Normal);
        send(&mut t, &mut reg, "v");
        assert_eq!(send_code(&mut t, &mut reg, KeyCode::Esc), Outcome::Handled);
        assert_eq!(t.vim_mode(), Mode::Normal);
        // `:` leaves it for the command line.
        send(&mut t, &mut reg, "v:");
        assert_eq!(t.vim_status(), ":");
        assert_eq!(send_code(&mut t, &mut reg, KeyCode::Esc), Outcome::Handled);
        assert_eq!(t.vim_mode(), Mode::Normal);
    }

    #[test]
    fn visual_mode_can_select_the_line_break() {
        let (mut t, mut reg) = normal("abc\ndef", 0, 1);
        send(&mut t, &mut reg, "v$");
        assert_eq!(t.cursor(), (0, 3));
        assert_eq!(selected(&t, 0), Some((1, 3, true)));
        assert_eq!(selected(&t, 1), None);
        send(&mut t, &mut reg, "d");
        assert_eq!(t.text(), "adef");
        assert_eq!(reg.text(), "bc\n");
        assert!(!reg.linewise());
        // Leaving visual mode puts the cursor back on a character.
        let (mut t, mut reg) = normal("abc\ndef", 0, 1);
        send(&mut t, &mut reg, "v$v");
        assert_eq!(t.cursor(), (0, 2));
    }

    #[test]
    fn visual_append_goes_after_the_selection() {
        for (keys, text, cursor) in [
            ("lvAx", "abxc\ndef", (0, 2)),
            ("vjAx", "abc\ndxef", (1, 1)),
            ("v$Ax", "abcx\ndef", (0, 3)),
            // Vim compares display columns, so a selection of one
            // narrow character inserts before it.
            ("vAx", "xabc\ndef", (0, 0)),
        ] {
            let (mut t, mut reg) = normal("abc\ndef", 0, 0);
            send(&mut t, &mut reg, keys);
            send_code(&mut t, &mut reg, KeyCode::Esc);
            assert_eq!(t.text(), text, "{keys}");
            assert_eq!(t.cursor(), cursor, "{keys}");
        }
    }

    #[test]
    fn visual_case_changes_eszett_as_vim_does() {
        let (mut t, mut reg) = normal("straße", 0, 0);
        send(&mut t, &mut reg, "v$U");
        assert_eq!(t.text(), "STRAẞE");
        send(&mut t, &mut reg, "v$u");
        assert_eq!(t.text(), "straße");
        send(&mut t, &mut reg, "4l~");
        assert_eq!(t.text(), "straẞe");
    }

    #[test]
    fn undoing_visual_case_and_replace_goes_back_to_the_first_row() {
        // Vim saves every row of the selection for undo, so the cursor
        // goes back to the first one even when only the last changed.
        for keys in ["ve~", "veU", "verx"] {
            let (mut t, mut reg) = normal("\n\né", 0, 0);
            send(&mut t, &mut reg, keys);
            assert_ne!(t.text(), "\n\né", "{keys}");
            send(&mut t, &mut reg, "u");
            assert_eq!(t.text(), "\n\né");
            assert_eq!(t.cursor(), (0, 0), "{keys}");
        }
    }

    #[test]
    fn paste_and_set_text_leave_visual_mode() {
        let (mut t, mut reg) = normal("abc", 0, 0);
        send(&mut t, &mut reg, "v$");
        t.paste("xy");
        assert_eq!(t.vim_mode(), Mode::Normal);
        assert_eq!(t.text(), "abcxy");
        send(&mut t, &mut reg, "V");
        t.set_text("a");
        assert_eq!(t.vim_mode(), Mode::Normal);
        assert_eq!(selected(&t, 0), None);
    }

    #[test]
    fn gq_wraps_paragraphs_at_the_text_width() {
        let (mut t, mut reg) = normal("one two three\nfour\n\n- five six seven", 0, 2);
        t.text_width = Some(8);
        send(&mut t, &mut reg, "gq");
        assert_eq!(t.vim_status(), "-- NORMAL -- gq");
        send(&mut t, &mut reg, "G");
        // A list item's other lines line up with its text.
        assert_eq!(t.text(), "one two\nthree\nfour\n\n- five\n  six\n  seven");
        // On the first non-blank of the last line it formatted.
        assert_eq!(t.cursor(), (6, 2));
        // The register is left alone.
        assert!(reg.text().is_empty());
        // Undo puts the cursor back where `gq` was typed.
        send(&mut t, &mut reg, "u");
        assert_eq!(t.text(), "one two three\nfour\n\n- five six seven");
        assert_eq!(t.cursor(), (0, 2));
    }

    #[test]
    fn gw_keeps_the_cursor_on_the_same_text() {
        let (mut t, mut reg) = normal("aa bb cc dd", 0, 9);
        t.text_width = Some(5);
        send(&mut t, &mut reg, "gww");
        assert_eq!(t.text(), "aa bb\ncc dd");
        assert_eq!(t.cursor(), (1, 3));
        // `gwgw` works on the line. The cursor was on the space where the
        // line broke, so it stays on the first line, at its end.
        send(&mut t, &mut reg, "ggJgwgw");
        assert_eq!(t.text(), "aa bb\ncc dd");
        assert_eq!(t.cursor(), (0, 4));
        // `gqq` too, which goes to the last line.
        send(&mut t, &mut reg, "Jgqq");
        assert_eq!(t.text(), "aa bb\ncc dd");
        assert_eq!(t.cursor(), (1, 0));
    }

    #[test]
    fn gq_without_a_text_width_wraps_at_79_columns() {
        let words = ["word"; 20].join(" ");
        let (mut t, mut reg) = normal(&words, 0, 0);
        send(&mut t, &mut reg, "Vgq");
        let lines: Vec<String> = t.text().split('\n').map(str::to_string).collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].len(), 79);
    }

    #[test]
    fn set_vim_mode_drops_the_unfinished_command() {
        let (mut t, mut reg) = normal("abc", 0, 0);
        send(&mut t, &mut reg, "2d");
        t.set_vim_mode(Mode::Insert);
        t.set_vim_mode(Mode::Normal);
        send(&mut t, &mut reg, "w");
        assert_eq!(t.text(), "abc");
    }
}
