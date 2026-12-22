//! tess: a pager.
//!
//! It shows text from a file or a pipe as it comes, scrolled with less's
//! and vim's keys. Lines don't wrap, so long ones scroll sideways, and
//! the text can get syntax colors, in the language that `--lang` names
//! or that a file's name gives. `design/tess.md` explains how it works.

pub mod draw;
pub mod run;
pub mod search;
pub mod select;
pub mod text;

use std::ops::Range;
use std::path::PathBuf;
use std::time::Instant;

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};

use crate::config::Config;
use crate::highlight::{DRAW_LEX_BYTES, Kind, Language};
use crate::theme::{TerminalColors, Theme};
use crate::ui::textarea::{Outcome, TextArea};
use search::{Hit, Search};
use select::{Place, Selection};
use text::Text;

/// The blank columns on each side of the text.
pub const MARGIN: u16 = 1;

/// How far the sideways keys scroll, as in tergi.
const SIDEWAYS: usize = 8;

/// How much of a text gets colors: the lines in its first 16 MiB. Lexing
/// that takes about 60 ms, and its tokens take up to about 50 MB.
const LEX_LIMIT: usize = 16 << 20;

/// The text on screen, and where the reader is in it.
pub struct Viewer {
    /// What the text is called in the bar: the path it was opened with,
    /// or "standard input".
    pub name: String,
    /// The file to read again with `r`, if it's a file that can be.
    pub path: Option<PathBuf>,
    text: Text,
    /// Counts the times the text was replaced, as when the file changes,
    /// so that colors for one that was replaced aren't used.
    generation: u64,
    /// Whether more text may come, from a pipe that's still open.
    pub loading: bool,
    /// The language to color the text in, if any.
    pub lang: Option<Language>,
    /// The colors of the start of the text, from the last time it was
    /// lexed.
    colors: Option<Colors>,
    /// Whether lexing is running in the background.
    lexing: bool,
    pub cfg: Config,
    pub theme: Theme,
    terminal_colors: Option<TerminalColors>,
    /// Whether to show line numbers.
    pub numbers: bool,
    /// The first line on screen, and the columns scrolled off the left.
    pub scroll: usize,
    pub hscroll: usize,
    /// The columns and rows that the text had in the last frame.
    view: (u16, u16),
    /// Whether to keep the end of the text on screen as more comes, which
    /// going to the end starts and scrolling up stops.
    follow: bool,
    /// The count typed before a key, as in `20j` or `120g`.
    pub count: Option<usize>,
    /// Something to say in the bar until the next key, and whether it's
    /// an error.
    pub message: Option<(String, bool)>,
    pub quit: bool,
    /// Whether the user asked to stop, with Ctrl+Z.
    pub suspend: bool,
    /// Whether the user asked to read the file again.
    pub reload: bool,
    /// The search whose matches are marked, if there is one.
    pub search: Option<Search>,
    /// The search being typed in the bar, after `/` or `?`.
    pub prompt: Option<Prompt>,
    /// Where the mouse is, if it's over the terminal.
    mouse: Option<(u16, u16)>,
    /// Where the left button went down, while it's down.
    press: Option<Place>,
    /// The text selected by dragging the mouse.
    pub selection: Option<Selection>,
    /// Text for the main loop to copy to the clipboard.
    pub clipboard: Option<String>,
    /// The way the last wheel step scrolled, sideways or not, and when.
    last_scroll: Option<(bool, Instant)>,
}

/// A search being typed in the bar. The view follows the first match as
/// the query changes, from where it was when the prompt opened.
pub struct Prompt {
    pub field: TextArea,
    /// Whether it searches up the text, after `?`.
    pub back: bool,
    /// Where the view was, and the search before this one, which come
    /// back if the prompt is cancelled.
    scroll: usize,
    hscroll: usize,
    follow: bool,
    before: Option<Search>,
    /// Whether the first match is only past an end of the text.
    wrapped: bool,
    /// Whether the query, which isn't empty, has no match.
    pub missing: bool,
}

/// The tokens of the start of a text, as byte ranges.
#[derive(Debug)]
pub struct Colors {
    generation: u64,
    /// How much of the text was lexed.
    len: usize,
    tokens: Vec<(u32, u32, Kind)>,
}

impl Colors {
    fn lex(lang: Language, text: &str, generation: u64) -> Colors {
        // The text is at most `LEX_LIMIT` long, so its offsets fit.
        let tokens = lang
            .lex(text)
            .iter()
            .map(|(r, k)| (r.start as u32, r.end as u32, k))
            .collect();
        Colors {
            generation,
            len: text.len(),
            tokens,
        }
    }
}

/// Lexing to do in the background, for a text too large to lex while
/// drawing.
pub struct LexJob {
    lang: Language,
    generation: u64,
    text: String,
}

impl LexJob {
    pub fn run(self) -> Colors {
        Colors::lex(self.lang, &self.text, self.generation)
    }
}

impl Viewer {
    pub fn new(name: String, cfg: Config) -> Viewer {
        let theme = Theme::named(&cfg.theme).unwrap_or_default();
        Viewer {
            name,
            path: None,
            text: Text::new(cfg.tab_width),
            generation: 0,
            loading: false,
            lang: None,
            colors: None,
            lexing: false,
            cfg,
            theme,
            terminal_colors: None,
            numbers: false,
            scroll: 0,
            hscroll: 0,
            view: (0, 0),
            follow: false,
            count: None,
            message: None,
            quit: false,
            suspend: false,
            reload: false,
            search: None,
            prompt: None,
            mouse: None,
            press: None,
            selection: None,
            clipboard: None,
            last_scroll: None,
        }
    }

    pub fn text(&self) -> &Text {
        &self.text
    }

    /// Add the next piece of the text, from a pipe.
    pub fn push(&mut self, bytes: &[u8]) {
        self.text.push(bytes);
        self.clamp();
    }

    /// The pipe has closed, and no more text comes.
    pub fn end(&mut self) {
        self.text.finish();
        self.loading = false;
        self.clamp();
    }

    /// Show new text, such as the file after it changed, from the same
    /// line on, as near as the lines allow. The edit is most likely where
    /// the reader is.
    pub fn set_text(&mut self, bytes: &[u8]) {
        if bytes == self.text.as_str().as_bytes() {
            return;
        }
        self.text = Text::whole(bytes, self.cfg.tab_width);
        self.generation += 1;
        self.colors = None;
        // The matches move, and the next search goes on from the view.
        if let Some(s) = &mut self.search {
            s.current = None;
        }
        self.selection = None;
        self.press = None;
        self.clamp();
    }

    pub fn set_config(&mut self, cfg: Config) {
        self.text.set_tab(cfg.tab_width);
        self.cfg = cfg;
        self.theme =
            Theme::resolve(&self.cfg.theme, self.terminal_colors.as_ref()).unwrap_or_default();
        self.clamp();
    }

    pub fn set_terminal_colors(&mut self, colors: Option<TerminalColors>) {
        if self.terminal_colors == colors {
            return;
        }
        self.terminal_colors = colors;
        if self.theme.id == Theme::TERMINAL {
            self.theme = Theme::resolve(Theme::TERMINAL, colors.as_ref()).unwrap_or_default();
        }
    }

    /// Where the text to lex ends: the end of the last line that starts
    /// in the first `LEX_LIMIT` bytes.
    fn lex_end(&self) -> usize {
        let text = self.text.as_str();
        if text.len() <= LEX_LIMIT {
            return text.len();
        }
        text.as_bytes()[..LEX_LIMIT]
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(0, |i| i + 1)
    }

    /// Get colors for text that has none yet. A text small enough is
    /// lexed here and now, so that the frame has its colors. A larger one
    /// is lexed in the background, by the job this gives, whose result
    /// goes to `set_colors`. Only one job runs at a time.
    pub fn lex(&mut self) -> Option<LexJob> {
        let lang = self.lang?;
        let end = self.lex_end();
        let done = self
            .colors
            .as_ref()
            .is_some_and(|c| c.generation == self.generation && c.len >= end);
        if done || self.lexing {
            return None;
        }
        let text = &self.text.as_str()[..end];
        if end <= DRAW_LEX_BYTES {
            self.colors = Some(Colors::lex(lang, text, self.generation));
            return None;
        }
        self.lexing = true;
        Some(LexJob {
            lang,
            generation: self.generation,
            text: text.to_owned(),
        })
    }

    /// Take the colors that a `LexJob` found, unless the text was
    /// replaced since.
    pub fn set_colors(&mut self, colors: Colors) {
        self.lexing = false;
        if colors.generation != self.generation {
            return;
        }
        if self.colors.as_ref().is_none_or(|c| c.len <= colors.len) {
            self.colors = Some(colors);
        }
    }

    /// The tokens on line `i` that have colors, as byte ranges of the
    /// line, in order.
    pub fn tokens(&self, i: usize) -> Vec<(Range<usize>, Kind)> {
        let Some(c) = self
            .colors
            .as_ref()
            .filter(|c| c.generation == self.generation)
        else {
            return Vec::new();
        };
        let start = self.text.start(i);
        let end = start + self.text.line(i).len();
        let first = c.tokens.partition_point(|t| t.1 as usize <= start);
        let mut out = Vec::new();
        for &(s, e, kind) in &c.tokens[first..] {
            let (s, e) = (s as usize, e as usize);
            if s >= end {
                break;
            }
            out.push((s.max(start) - start..e.min(end) - start, kind));
        }
        out
    }

    /// How many columns the line numbers take, with a blank after them,
    /// or 0 without them.
    pub fn gutter(&self) -> u16 {
        if !self.numbers {
            return 0;
        }
        // Even the largest count of lines has few digits.
        self.text.len().max(1).ilog10() as u16 + 2
    }

    /// The column of the terminal that the text starts at.
    pub fn text_x(&self) -> u16 {
        MARGIN + self.gutter()
    }

    /// Get ready to draw in a view of `cols` by `rows`.
    pub fn layout(&mut self, cols: u16, rows: u16) {
        self.view = (cols, rows);
        self.clamp();
    }

    /// How many rows the text has.
    fn rows(&self) -> usize {
        usize::from(self.view.1)
    }

    /// The lines that are on screen.
    pub fn shown(&self) -> Range<usize> {
        self.scroll..(self.scroll + self.rows()).min(self.text.len())
    }

    pub fn max_scroll(&self) -> usize {
        self.text.len().saturating_sub(self.rows())
    }

    /// The columns that the text has on screen.
    pub fn room(&self) -> usize {
        usize::from(self.view.0.saturating_sub(2 * MARGIN + self.gutter()))
    }

    fn max_hscroll(&self) -> usize {
        self.text.widest().saturating_sub(self.room())
    }

    fn clamp(&mut self) {
        if self.follow {
            self.scroll = self.max_scroll();
        }
        self.scroll = self.scroll.min(self.max_scroll());
        self.hscroll = self.hscroll.min(self.max_hscroll());
    }

    /// Scroll down by `delta` lines, or up if it's negative. Reaching the
    /// end follows it, as more text comes, and going up stops that.
    fn scroll_by(&mut self, delta: isize) {
        self.follow = false;
        self.scroll = self.scroll.saturating_add_signed(delta);
        self.clamp();
        if delta > 0 && self.scroll == self.max_scroll() {
            self.follow = true;
        }
    }

    fn hscroll_by(&mut self, delta: isize) {
        self.hscroll = self.hscroll.saturating_add_signed(delta);
        self.clamp();
    }

    fn top(&mut self) {
        self.follow = false;
        self.scroll = 0;
    }

    fn bottom(&mut self) {
        self.follow = true;
        self.clamp();
    }

    /// Put line `n`, counting from 1, at the top, as far as the text goes.
    fn go_to_line(&mut self, n: usize) {
        self.follow = false;
        self.scroll = n.saturating_sub(1);
        self.clamp();
    }

    /// Scroll sideways to the end of the widest line on screen.
    fn scroll_to_line_ends(&mut self) {
        let widest = self
            .shown()
            .map(|i| self.text.measure(i))
            .max()
            .unwrap_or(0);
        self.hscroll = widest.saturating_sub(self.room());
        self.clamp();
    }

    /// Where the view is, as vim says it: `All` when the whole text fits,
    /// `Top`, `Bot`, or how far down it is.
    pub fn position(&self) -> String {
        let max = self.max_scroll();
        match self.scroll {
            _ if max == 0 => "All".into(),
            0 => "Top".into(),
            s if s >= max => "Bot".into(),
            s => format!("{}%", s * 100 / max),
        }
    }

    pub fn handle(&mut self, e: &Event) {
        match e {
            Event::Key(k) if k.kind != KeyEventKind::Release => self.key(*k),
            Event::Mouse(m) => self.mouse(*m),
            // The mouse is somewhere else now.
            Event::FocusLost => {
                self.mouse = None;
                self.press = None;
            }
            Event::Paste(s) => {
                if let Some(p) = &mut self.prompt {
                    p.field.paste(s);
                    self.typed();
                }
            }
            _ => {}
        }
    }

    fn key(&mut self, k: KeyEvent) {
        self.message = None;
        self.selection = None;
        if self.prompt.is_some() {
            self.prompt_key(k);
            return;
        }
        let count = self.count.take();
        let n = isize::try_from(count.unwrap_or(1)).unwrap_or(isize::MAX);
        let rows = isize::try_from(self.rows()).unwrap_or(isize::MAX).max(1);
        let half = (rows / 2).max(1);
        if k.modifiers.contains(KeyModifiers::CONTROL) {
            match k.code {
                KeyCode::Char('c') => self.quit = true,
                KeyCode::Char('z') => self.suspend = true,
                KeyCode::Char('e' | 'n') => self.scroll_by(n),
                KeyCode::Char('y' | 'p') => self.scroll_by(-n),
                KeyCode::Char('f') => self.scroll_by(rows),
                KeyCode::Char('b') => self.scroll_by(-rows),
                KeyCode::Char('d') => self.scroll_by(half),
                KeyCode::Char('u') => self.scroll_by(-half),
                KeyCode::Home => self.top(),
                KeyCode::End => self.bottom(),
                _ => {}
            }
            return;
        }
        let sideways = n.saturating_mul(SIDEWAYS as isize);
        let half_room = isize::try_from(self.room() / 2)
            .unwrap_or(isize::MAX)
            .max(1);
        match k.code {
            // A count, but `0` on its own goes to the left edge, as in vim.
            KeyCode::Char(c @ '0'..='9') if c != '0' || count.is_some() => {
                let digit = c.to_digit(10).map_or(0, |d| d as usize);
                let count = count.unwrap_or(0).saturating_mul(10).saturating_add(digit);
                self.count = Some(count);
            }
            KeyCode::Char('/') => self.open_prompt(false),
            KeyCode::Char('?') => self.open_prompt(true),
            KeyCode::Char('n') => self.next_match(false),
            KeyCode::Char('N') => self.next_match(true),
            // Esc gives up the count, and then the marks of a search,
            // before it quits.
            KeyCode::Esc if count.is_some() => {}
            KeyCode::Esc if self.search.is_some() => self.search = None,
            KeyCode::Char('q' | 'Q') | KeyCode::Esc => self.quit = true,
            KeyCode::Char('j') | KeyCode::Down | KeyCode::Enter => self.scroll_by(n),
            KeyCode::Char('k') | KeyCode::Up => self.scroll_by(-n),
            KeyCode::Char(' ' | 'f') | KeyCode::PageDown => self.scroll_by(rows),
            KeyCode::Char('b') | KeyCode::PageUp => self.scroll_by(-rows),
            KeyCode::Char('d') => self.scroll_by(half),
            KeyCode::Char('u') => self.scroll_by(-half),
            KeyCode::Char('g' | '<') | KeyCode::Home => match count {
                Some(line) => self.go_to_line(line),
                None => self.top(),
            },
            KeyCode::Char('G' | '>') | KeyCode::End => match count {
                Some(line) => self.go_to_line(line),
                None => self.bottom(),
            },
            KeyCode::Char('h') | KeyCode::Left => self.hscroll_by(-sideways),
            KeyCode::Char('l') | KeyCode::Right => self.hscroll_by(sideways),
            KeyCode::Char('H') => self.hscroll_by(-half_room),
            KeyCode::Char('L') => self.hscroll_by(half_room),
            KeyCode::Char('0') => self.hscroll = 0,
            KeyCode::Char('$') => self.scroll_to_line_ends(),
            KeyCode::Char('#') => {
                self.numbers = !self.numbers;
                self.clamp();
            }
            KeyCode::Char('r') => self.reload = true,
            _ => {}
        }
    }

    fn mouse(&mut self, m: MouseEvent) {
        let (x, y) = (m.column, m.row);
        self.mouse = Some((x, y));
        let mods = m.modifiers;
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.selection = None;
                if self.prompt.is_some() || usize::from(y) >= self.rows() {
                    return;
                }
                self.message = None;
                self.press = Some(self.place_at(x, y));
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let Some(anchor) = self.press else {
                    return;
                };
                // Dragging onto the top line or the bar scrolls, and so
                // does dragging past either side, to select more than a
                // screen.
                if y == 0 {
                    self.scroll_by(-1);
                } else if usize::from(y) >= self.rows() {
                    self.scroll_by(1);
                }
                let left = self.text_x();
                if x < left {
                    self.hscroll_by(-1);
                } else if usize::from(x - left) >= self.room() {
                    self.hscroll_by(1);
                }
                self.selection = Some(Selection {
                    anchor,
                    head: self.place_at(x, y),
                });
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if self.press.take().is_none() {
                    return;
                }
                match self.selection {
                    Some(s) if !s.is_empty() => {
                        self.clipboard = Some(s.text(&self.text));
                        self.message = Some(("Copied to the clipboard".into(), false));
                    }
                    _ => self.selection = None,
                }
            }
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                let down = m.kind == MouseEventKind::ScrollDown;
                let sideways = mods.contains(KeyModifiers::SHIFT);
                if self.scroll_axis_free(sideways) {
                    let step = if down { 1 } else { -1 };
                    if sideways {
                        self.hscroll_by(step);
                    } else {
                        self.scroll_by(step);
                    }
                }
            }
            MouseEventKind::ScrollRight | MouseEventKind::ScrollLeft
                if self.scroll_axis_free(true) =>
            {
                self.hscroll_by(if m.kind == MouseEventKind::ScrollRight {
                    1
                } else {
                    -1
                });
            }
            _ => {}
        }
    }

    /// Whether a wheel step on one axis should scroll, which it doesn't
    /// while the other one has scrolled within `SCROLL_LOCK`, as in tergi
    /// (`App::scroll_axis_free`), so a diagonal swipe on a trackpad
    /// scrolls one way.
    fn scroll_axis_free(&mut self, sideways: bool) -> bool {
        let now = Instant::now();
        if let Some((axis, t)) = self.last_scroll
            && axis != sideways
            && now.duration_since(t) < crate::app::input::SCROLL_LOCK
        {
            return false;
        }
        self.last_scroll = Some((sideways, now));
        true
    }

    /// The place in the text under a cell of the terminal, as near as
    /// there is one.
    fn place_at(&self, x: u16, y: u16) -> Place {
        let y = usize::from(y).min(self.rows().saturating_sub(1));
        Place {
            line: (self.scroll + y).min(self.text.len().saturating_sub(1)),
            col: self.hscroll + usize::from(x.saturating_sub(self.text_x())),
        }
    }

    /// The shape for the mouse pointer: a text cursor over the text,
    /// which can be selected.
    pub fn pointer(&self) -> &'static str {
        match self.mouse {
            Some((_, y)) if usize::from(y) < self.rows() => "text",
            _ => "default",
        }
    }

    /// The columns to mark as selected on line `i`.
    pub fn selected(&self, i: usize) -> Option<Range<usize>> {
        self.selection?.cols(i, self.text.measure(i))
    }

    /// The matches on line `i`, as byte ranges, and whether each one is
    /// the current match.
    pub fn marks(&self, i: usize) -> Vec<(Range<usize>, bool)> {
        let Some(s) = &self.search else {
            return Vec::new();
        };
        s.in_line(self.text.line(i))
            .into_iter()
            .map(|r| {
                let current = s.current.as_ref()
                    == Some(&Hit {
                        line: i,
                        bytes: r.clone(),
                    });
                (r, current)
            })
            .collect()
    }

    /// Start typing a search, which goes up the text if `back`.
    fn open_prompt(&mut self, back: bool) {
        self.prompt = Some(Prompt {
            field: TextArea::new(false),
            back,
            scroll: self.scroll,
            hscroll: self.hscroll,
            follow: self.follow,
            before: self.search.take(),
            wrapped: false,
            missing: false,
        });
    }

    fn prompt_key(&mut self, k: KeyEvent) {
        let Some(p) = &mut self.prompt else {
            return;
        };
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let outcome = match k.code {
            KeyCode::Char('c') if ctrl => Outcome::Cancel,
            KeyCode::Char('z') if ctrl => {
                self.suspend = true;
                Outcome::Ignored
            }
            // As in vim and less, deleting past the start gives up.
            KeyCode::Backspace if p.field.text().is_empty() => Outcome::Cancel,
            _ => p.field.handle_key(k),
        };
        match outcome {
            Outcome::Handled => self.typed(),
            Outcome::Submit => self.submit(),
            Outcome::Cancel => self.cancel(),
            Outcome::Ignored => {}
        }
    }

    /// Search for the query as typed so far, and show its first match
    /// from where the view was when the prompt opened, or show that view
    /// again if there's none.
    fn typed(&mut self) {
        let Some(p) = &self.prompt else {
            return;
        };
        let query = p.field.text();
        if self.search.as_ref().map(|s| s.query.as_str()) == Some(query.as_str()) {
            return;
        }
        let (scroll, back) = (p.scroll, p.back);
        self.scroll = scroll;
        self.hscroll = p.hscroll;
        self.follow = p.follow;
        self.search = None;
        let (mut wrapped, mut missing) = (false, false);
        if !query.is_empty() {
            let s = Search::new(query, back);
            let next = s.next(&self.text, None, back, scroll..scroll + self.rows());
            self.search = Some(s);
            match next {
                Some((hit, w)) => {
                    wrapped = w;
                    self.go(hit);
                }
                None => missing = true,
            }
        }
        if let Some(p) = &mut self.prompt {
            p.wrapped = wrapped;
            p.missing = missing;
        }
    }

    /// Keep the search typed in the prompt. With nothing typed, search
    /// again for what was searched for before, in the prompt's direction,
    /// as vim and less do.
    fn submit(&mut self) {
        let Some(p) = self.prompt.take() else {
            return;
        };
        if p.field.text().is_empty() {
            self.search = p.before.map(|mut s| {
                s.back = p.back;
                s
            });
            self.next_match(false);
            return;
        }
        match &self.search {
            Some(s) if p.missing => {
                self.message = Some((format!("Not found: {}", s.query), true));
            }
            Some(_) if p.wrapped => self.message = Some((wrapped_message(p.back), false)),
            _ => {}
        }
    }

    /// Put the view and the search back as they were before the prompt.
    fn cancel(&mut self) {
        let Some(p) = self.prompt.take() else {
            return;
        };
        self.scroll = p.scroll;
        self.hscroll = p.hscroll;
        self.follow = p.follow;
        self.search = p.before;
        self.clamp();
    }

    /// Go to the next match, in the search's direction or with `reverse`
    /// the other way.
    fn next_match(&mut self, reverse: bool) {
        let Some(s) = &self.search else {
            self.message = Some(("Nothing to search for yet: type / first".into(), false));
            return;
        };
        let back = s.back != reverse;
        let rows = self.scroll..self.scroll + self.rows();
        match s.next(&self.text, s.current.as_ref(), back, rows) {
            Some((hit, wrapped)) => {
                self.go(hit);
                if wrapped {
                    self.message = Some((wrapped_message(back), false));
                }
            }
            None => self.message = Some((format!("Not found: {}", s.query), true)),
        }
    }

    /// Make `hit` the current match, and bring it into view if it isn't
    /// all on screen, in the middle of it.
    fn go(&mut self, hit: Hit) {
        let from = self.text.col(hit.line, hit.bytes.start);
        let to = self.text.col(hit.line, hit.bytes.end);
        let line = hit.line;
        if let Some(s) = &mut self.search {
            s.current = Some(hit);
        }
        self.follow = false;
        let rows = self.rows();
        if line < self.scroll || line >= self.scroll + rows {
            self.scroll = line.saturating_sub(rows.saturating_sub(1) / 2);
        }
        let room = self.room();
        if from < self.hscroll || to > self.hscroll + room {
            self.hscroll = if to <= room {
                0
            } else {
                from.saturating_sub(room.saturating_sub(to - from) / 2)
            };
        }
        self.clamp();
    }

    /// The terminal's title: tess and the file's name.
    pub fn title(&self) -> Option<String> {
        if !self.cfg.terminal_title {
            return None;
        }
        let name = std::path::Path::new(&self.name)
            .file_name()
            .map_or_else(|| self.name.clone(), |n| n.to_string_lossy().into_owned());
        Some(crate::util::one_line(&format!("tess: {name}"), 200))
    }
}

/// What to say when a search goes on past an end of the text.
fn wrapped_message(back: bool) -> String {
    if back {
        "Hit the top, went on from the bottom".into()
    } else {
        "Hit the bottom, went on from the top".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn viewer(text: &str) -> Viewer {
        let mut v = Viewer::new("a.txt".into(), Config::default());
        v.push(text.as_bytes());
        v.end();
        v
    }

    fn numbered(n: usize) -> String {
        (1..=n).map(|i| format!("line {i}\n")).collect()
    }

    fn press(v: &mut Viewer, code: KeyCode) {
        v.handle(&Event::Key(KeyEvent::from(code)));
    }

    fn keys(v: &mut Viewer, keys: &str) {
        for c in keys.chars() {
            press(v, KeyCode::Char(c));
        }
    }

    #[test]
    fn scrolls_within_the_text() {
        let mut v = viewer(&numbered(40));
        v.layout(80, 10);
        assert_eq!(v.max_scroll(), 30);
        assert_eq!(v.position(), "Top");
        keys(&mut v, "j");
        assert_eq!(v.scroll, 1);
        keys(&mut v, " ");
        assert_eq!(v.scroll, 11);
        assert_eq!(v.position(), "36%");
        keys(&mut v, "G");
        assert_eq!((v.scroll, v.position().as_str()), (30, "Bot"));
        keys(&mut v, "j");
        assert_eq!(v.scroll, 30);
        keys(&mut v, "u");
        assert_eq!(v.scroll, 25);
        keys(&mut v, "g");
        assert_eq!(v.scroll, 0);
        keys(&mut v, "k");
        assert_eq!(v.scroll, 0);
        // A count goes that many lines, or to that line.
        keys(&mut v, "12j");
        assert_eq!(v.scroll, 12);
        keys(&mut v, "3k");
        assert_eq!(v.scroll, 9);
        keys(&mut v, "20g");
        assert_eq!(v.scroll, 19);
        keys(&mut v, "1G");
        assert_eq!(v.scroll, 0);
        keys(&mut v, "100g");
        assert_eq!(v.scroll, 30);
        // Esc gives up a count before it quits.
        keys(&mut v, "5");
        assert_eq!(v.count, Some(5));
        press(&mut v, KeyCode::Esc);
        assert!(v.count.is_none() && !v.quit);
        keys(&mut v, "q");
        assert!(v.quit);

        let mut v = viewer("Short.");
        v.layout(80, 10);
        assert_eq!(v.position(), "All");
        keys(&mut v, "jG");
        assert_eq!(v.scroll, 0);
    }

    #[test]
    fn scrolls_sideways_to_the_widest_line() {
        let long = format!("short\n{}\nshort\n", "x".repeat(100));
        let mut v = viewer(&long);
        // 40 columns less the margins leave 38 for the text.
        v.layout(40, 2);
        keys(&mut v, "l");
        assert_eq!(v.hscroll, 8);
        keys(&mut v, "3l");
        assert_eq!(v.hscroll, 32);
        keys(&mut v, "L");
        assert_eq!(v.hscroll, 51);
        keys(&mut v, "LL");
        assert_eq!(v.hscroll, 62);
        keys(&mut v, "H");
        assert_eq!(v.hscroll, 43);
        keys(&mut v, "0");
        assert_eq!(v.hscroll, 0);
        keys(&mut v, "$");
        assert_eq!(v.hscroll, 62);
        // `$` goes to the ends of the lines on screen.
        keys(&mut v, "0jj");
        assert_eq!(v.scroll, 1);
        v.scroll = 2;
        v.layout(40, 1);
        keys(&mut v, "$");
        assert_eq!(v.hscroll, 0);
        keys(&mut v, "h");
        assert_eq!(v.hscroll, 0);
        // Line numbers take columns from the text.
        keys(&mut v, "#");
        assert_eq!((v.gutter(), v.room()), (2, 36));
        keys(&mut v, "#");
        assert_eq!(v.gutter(), 0);
    }

    #[test]
    fn follows_the_end_as_more_comes() {
        let mut v = Viewer::new("standard input".into(), Config::default());
        v.loading = true;
        v.layout(80, 5);
        v.push(numbered(3).as_bytes());
        v.push(numbered(10).as_bytes());
        // The view stays at the top until it goes to the end.
        assert_eq!(v.scroll, 0);
        keys(&mut v, "G");
        assert_eq!(v.scroll, 8);
        v.push(b"more\nand more\n");
        assert_eq!(v.scroll, 10);
        // A partial line doesn't move it again until it's a new one.
        v.push(b"the last ");
        assert_eq!(v.scroll, 11);
        v.push(b"line\n");
        assert_eq!(v.scroll, 11);
        // Scrolling up stops following, and reaching the end again starts
        // it.
        keys(&mut v, "k");
        v.push(b"x\n");
        assert_eq!(v.scroll, 10);
        keys(&mut v, "jj");
        v.push(b"y\n");
        assert_eq!(v.scroll, 13);
        v.end();
        assert!(!v.loading);

        // A file that changes keeps the line on top, or the end if the
        // view follows it.
        let mut v = viewer(&numbered(40));
        v.layout(80, 10);
        keys(&mut v, "15g");
        v.set_text(numbered(50).as_bytes());
        assert_eq!(v.scroll, 14);
        v.set_text(numbered(20).as_bytes());
        assert_eq!(v.scroll, 10);
        keys(&mut v, "G");
        v.set_text(numbered(30).as_bytes());
        assert_eq!(v.scroll, 20);
    }

    #[test]
    fn searches_as_it_is_typed() {
        let lines: Vec<String> = (0..60)
            .map(|i| match i {
                5 => "a needle here".into(),
                45 => "and a Needle there".into(),
                _ => format!("line {i}"),
            })
            .collect();
        let mut v = viewer(&lines.join("\n"));
        v.layout(80, 10);
        keys(&mut v, "/needle");
        // The first match from the top of the screen is on it, so the
        // view stays.
        assert_eq!(v.scroll, 0);
        let s = v.search.as_ref().unwrap();
        assert_eq!(
            s.current,
            Some(Hit {
                line: 5,
                bytes: 2..8
            })
        );
        assert_eq!(v.marks(5), [(2..8, true)]);
        assert_eq!(v.marks(45), [(6..12, false)]);
        press(&mut v, KeyCode::Enter);
        assert!(v.prompt.is_none() && v.message.is_none());
        // `n` goes on to a match off screen, and puts it in the middle.
        keys(&mut v, "n");
        assert_eq!(v.scroll, 41);
        keys(&mut v, "n");
        assert_eq!(v.scroll, 1);
        assert_eq!(
            v.message.as_ref().unwrap().0,
            "Hit the bottom, went on from the top"
        );
        keys(&mut v, "N");
        assert_eq!(v.scroll, 41);

        // A capital letter makes it match case. With no match, the view
        // goes back to where it was.
        keys(&mut v, "g");
        keys(&mut v, "/Needle");
        assert_eq!(v.scroll, 41);
        press(&mut v, KeyCode::Char('x'));
        assert_eq!(v.scroll, 0);
        assert!(v.prompt.as_ref().unwrap().missing);
        press(&mut v, KeyCode::Enter);
        assert_eq!(
            v.message.as_ref().unwrap(),
            &("Not found: Needlex".into(), true)
        );

        // Esc in the prompt brings back the view and the search before.
        keys(&mut v, "/line 3");
        assert_eq!(v.search.as_ref().unwrap().current.as_ref().unwrap().line, 3);
        press(&mut v, KeyCode::Esc);
        assert_eq!(v.search.as_ref().unwrap().query, "Needlex");
        // Enter with nothing typed searches for it again, up the text.
        keys(&mut v, "/");
        press(&mut v, KeyCode::Backspace);
        assert!(v.prompt.is_none());
        keys(&mut v, "G?needle");
        press(&mut v, KeyCode::Enter);
        assert_eq!(v.scroll, 41);
        keys(&mut v, "?");
        press(&mut v, KeyCode::Enter);
        assert_eq!(v.search.as_ref().unwrap().current.as_ref().unwrap().line, 5);
        // Esc takes the marks away, and then quits.
        press(&mut v, KeyCode::Esc);
        assert!(v.search.is_none() && !v.quit);
        press(&mut v, KeyCode::Esc);
        assert!(v.quit);
    }

    #[test]
    fn a_match_comes_into_view_sideways() {
        let text = format!("{0}needle{0}\n", " ".repeat(100));
        let mut v = viewer(&text);
        v.layout(40, 3);
        keys(&mut v, "/needle");
        // The match is in the middle of the 38 columns.
        assert_eq!(v.hscroll, 84);
        press(&mut v, KeyCode::Esc);
        assert_eq!(v.hscroll, 0);
    }

    #[test]
    fn lexes_small_texts_at_once_and_large_ones_in_the_background() {
        let mut v = viewer("fn main() {}\n// done\n");
        assert!(v.tokens(0).is_empty());
        v.lang = Some(Language::Rust);
        assert!(v.lex().is_none());
        assert!(v.tokens(0).contains(&(0..2, Kind::Keyword)));
        assert_eq!(v.tokens(1), [(0..7, Kind::Comment)]);
        assert!(v.lex().is_none(), "nothing more to do");

        let big = "// a comment\n".repeat(DRAW_LEX_BYTES / 13 + 1);
        v.set_text(big.as_bytes());
        assert!(v.tokens(0).is_empty());
        let job = v.lex().unwrap();
        assert!(v.lex().is_none(), "one job at a time");
        // A job for a text that was replaced since is dropped.
        v.set_text(format!("{big}x").as_bytes());
        v.set_colors(job.run());
        assert!(v.tokens(0).is_empty());
        let job = v.lex().unwrap();
        v.set_colors(job.run());
        assert_eq!(v.tokens(0), [(0..12, Kind::Comment)]);
        assert!(v.lex().is_none());
    }

    #[test]
    fn selects_and_copies_with_the_mouse() {
        let mut v = viewer("first line\nsecond line\n");
        v.layout(40, 5);
        let mouse = |v: &mut Viewer, kind, column, row| {
            v.handle(&Event::Mouse(MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            }));
        };
        let left = MouseButton::Left;
        // From "line" on the first line to "second" on the next, past the
        // margin.
        mouse(&mut v, MouseEventKind::Down(left), 7, 0);
        mouse(&mut v, MouseEventKind::Drag(left), 6, 1);
        assert_eq!(v.selected(0), Some(6..10));
        assert_eq!(v.selected(1), Some(0..6));
        mouse(&mut v, MouseEventKind::Up(left), 6, 1);
        assert_eq!(v.clipboard.take().as_deref(), Some("line\nsecond"));
        // A click selects nothing, and a key takes the selection away.
        mouse(&mut v, MouseEventKind::Down(left), 3, 0);
        mouse(&mut v, MouseEventKind::Up(left), 3, 0);
        assert!(v.clipboard.is_none() && v.selection.is_none());
        mouse(&mut v, MouseEventKind::Down(left), 3, 0);
        mouse(&mut v, MouseEventKind::Drag(left), 4, 0);
        press(&mut v, KeyCode::Char('j'));
        assert!(v.selection.is_none());
        assert_eq!(v.pointer(), "text");
    }

    #[derive(Debug, Clone)]
    enum Step {
        Piece(String),
        End,
        Replace(String),
        Key(KeyCode),
        Size(u16, u16),
        Drag((u16, u16), (u16, u16)),
        Wheel(bool, bool),
    }

    fn steps() -> impl proptest::strategy::Strategy<Value = Vec<Step>> {
        use proptest::prelude::*;
        let text = "(fn|x|xxxxxxxxxxxxxxxxxxxx|日|\t|\"|//| |\n|\n|needle){0,30}";
        let mut keys: Vec<KeyCode> = "jkdubfgGhlHL0123$#nN/?q r"
            .chars()
            .map(KeyCode::Char)
            .collect();
        keys.extend([
            KeyCode::Enter,
            KeyCode::Esc,
            KeyCode::Backspace,
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::Home,
            KeyCode::End,
            KeyCode::PageUp,
            KeyCode::PageDown,
        ]);
        let place = (0u16..50, 0u16..12);
        let step = prop_oneof![
            2 => text.prop_map(Step::Piece),
            1 => Just(Step::End),
            1 => text.prop_map(Step::Replace),
            6 => proptest::sample::select(keys).prop_map(Step::Key),
            1 => (1u16..50, 1u16..12).prop_map(|(w, h)| Step::Size(w, h)),
            1 => (place.clone(), place).prop_map(|(a, b)| Step::Drag(a, b)),
            1 => (any::<bool>(), any::<bool>()).prop_map(|(d, s)| Step::Wheel(d, s)),
        ];
        proptest::collection::vec(step, 0..60)
    }

    proptest::proptest! {
        /// Whatever comes and whatever the reader does, the view stays in
        /// the text, following it stays at the end, and drawing doesn't
        /// panic.
        #[test]
        fn the_view_stays_in_the_text(steps in steps()) {
            use ratatui::Terminal;
            use ratatui::backend::TestBackend;

            let mut v = Viewer::new("standard input".into(), Config::default());
            v.loading = true;
            v.lang = Some(Language::Rust);
            let (mut w, mut h) = (30, 8);
            let mouse = |v: &mut Viewer, kind, (column, row): (u16, u16), modifiers| {
                v.handle(&Event::Mouse(MouseEvent {
                    kind,
                    column,
                    row,
                    modifiers,
                }));
            };
            for step in steps {
                match step {
                    Step::Piece(t) if v.loading => v.push(t.as_bytes()),
                    Step::Piece(t) | Step::Replace(t) => v.set_text(t.as_bytes()),
                    Step::End => v.end(),
                    Step::Key(k) => press(&mut v, k),
                    Step::Size(cols, rows) => (w, h) = (cols, rows),
                    Step::Drag(a, b) => {
                        let left = MouseButton::Left;
                        mouse(&mut v, MouseEventKind::Down(left), a, KeyModifiers::NONE);
                        mouse(&mut v, MouseEventKind::Drag(left), b, KeyModifiers::NONE);
                        mouse(&mut v, MouseEventKind::Up(left), b, KeyModifiers::NONE);
                    }
                    Step::Wheel(down, sideways) => {
                        let kind = if down {
                            MouseEventKind::ScrollDown
                        } else {
                            MouseEventKind::ScrollUp
                        };
                        let shift = if sideways { KeyModifiers::SHIFT } else { KeyModifiers::NONE };
                        // Past the lock that keeps a swipe to one way.
                        v.last_scroll = None;
                        mouse(&mut v, kind, (1, 1), shift);
                    }
                }
                if let Some(job) = v.lex() {
                    v.set_colors(job.run());
                }
                let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
                term.draw(|f| draw::draw(&mut v, f)).unwrap();
                proptest::prop_assert!(v.scroll <= v.max_scroll());
                proptest::prop_assert!(v.hscroll <= v.max_hscroll());
                proptest::prop_assert!(!v.follow || v.scroll == v.max_scroll());
                if let Some(hit) = v.search.as_ref().and_then(|s| s.current.as_ref()) {
                    proptest::prop_assert!(hit.line < v.text.len());
                }
            }
        }
    }
}
