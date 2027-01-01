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
use std::time::Instant;

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};

use crate::config::Config;
use crate::highlight::{DRAW_LEX_BYTES, Kind, Language, LineSpans};
use crate::theme::{TerminalColors, Theme};
use crate::ui::edge::{EdgeScroll, Edges};
use crate::ui::select::{Place, Selection};
use crate::ui::textarea::{Outcome, TextArea};
use crate::ui::wheel::{Step, Wheel};
use search::{Hit, Search};
use text::Text;

/// The blank columns on each side of the text.
pub const MARGIN: u16 = 1;

/// How far the sideways keys scroll, as in tergi.
const SIDEWAYS: usize = 8;

/// How much of a text gets colors: the lines in its first 16 MiB. Lexing
/// that takes about 60 ms, and its tokens take up to about 50 MB.
const LEX_LIMIT: usize = 16 << 20;

/// How much text that was lexed there should be below the screen while
/// more comes. The last token that was lexed may go on into what comes.
const LEX_AHEAD: usize = 64 << 10;

/// The text on screen, and where the reader is in it.
pub struct Viewer {
    /// What the text is called in the bar: the path it was opened with,
    /// or "standard input".
    pub name: String,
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
    wheel: Wheel,
    /// Scrolls while a drag is held at an edge.
    edge: EdgeScroll,
}

/// A search being typed in the bar. The view follows the first match as
/// the query changes, from where it was when the prompt opened.
pub struct Prompt {
    pub field: TextArea,
    /// Whether it searches up the text, after `?`.
    pub back: bool,
    /// Where the view was (`scroll`, `hscroll` and `follow`), and the
    /// search before this one, which come back if the prompt is cancelled.
    view: (usize, usize, bool),
    before: Option<Search>,
    /// What to say about the first match once the query is submitted, as
    /// in `Viewer::message`.
    note: Option<(String, bool)>,
}

impl Prompt {
    /// Whether the query, which isn't empty, has no match.
    pub fn missing(&self) -> bool {
        matches!(self.note, Some((_, true)))
    }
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
            wheel: Wheel::default(),
            edge: EdgeScroll::default(),
        }
    }

    pub fn text(&self) -> &Text {
        &self.text
    }

    /// Add the next piece of the text, from a pipe.
    pub fn push(&mut self, bytes: &[u8]) {
        let old = self.text.as_str().len();
        self.text.push(bytes);
        self.grew(old);
    }

    /// The pipe has closed, and no more text comes.
    pub fn end(&mut self) {
        let old = self.text.as_str().len();
        self.text.finish();
        self.loading = false;
        self.grew(old);
    }

    /// The text from byte `old` on is new. If it has the first match of
    /// the search being typed, go there, as if the query had been typed
    /// now.
    fn grew(&mut self, old: usize) {
        self.clamp();
        let missing = self.prompt.as_ref().is_some_and(Prompt::missing);
        let arrived = |s: &Search| s.arrived(self.text.as_str(), old);
        if missing && self.search.as_ref().is_some_and(arrived) {
            self.find_typed();
        }
    }

    /// Show new text, such as the file after it changed, from the same
    /// line on, as near as the lines allow. The edit is most likely where
    /// the reader is.
    pub fn set_text(&mut self, bytes: &[u8]) {
        // A log only grows, and what was there stays as it was.
        if let Some(more) = bytes.strip_prefix(self.text.as_str().as_bytes()) {
            let old = self.text.as_str().len();
            self.text.push(more);
            self.text.finish();
            self.grew(old);
            return;
        }
        self.text = Text::whole(bytes, self.cfg.tab_width);
        self.generation += 1;
        self.colors = None;
        // The matches move, and the next search goes on from the view. So
        // does the one that cancelling the prompt brings back.
        let before = self.prompt.as_mut().and_then(|p| p.before.as_mut());
        for s in self.search.iter_mut().chain(before) {
            s.current = None;
        }
        self.selection = None;
        self.press = None;
        self.clamp();
        // The search being typed may have its first match now, or none.
        self.find_typed();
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

    /// Where the text to lex ends: the end of the last line that's all in
    /// the first `LEX_LIMIT` bytes.
    fn lex_end(&self) -> usize {
        let len = self.text.as_str().len();
        if len <= LEX_LIMIT {
            return len;
        }
        self.text.start(self.text.line_at(LEX_LIMIT))
    }

    /// Whether the colors there are will do for now. While a pipe brings
    /// text a little at a time, they only have to reach past the screen.
    /// The rest gets its colors once there is twice as much, so that the
    /// text isn't lexed from its start each time a line comes, and when
    /// the pipe ends.
    fn colored(&self) -> bool {
        let Some(c) = &self.colors else {
            return false;
        };
        let end = self.lex_end();
        let shown = self.text.start(self.shown().end);
        c.len >= end || (self.loading && c.len >= shown + LEX_AHEAD && end < 2 * c.len)
    }

    /// Get colors for text that has none yet. A text small enough is
    /// lexed here and now, so that the frame has its colors. A larger one
    /// is lexed in the background, by the job this gives, whose result
    /// goes to `set_colors`. Only one job runs at a time.
    pub fn lex(&mut self) -> Option<LexJob> {
        let lang = self.lang?;
        if self.lexing || self.colored() {
            return None;
        }
        let end = self.lex_end();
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
        if colors.generation == self.generation {
            self.colors = Some(colors);
        }
    }

    /// The tokens that have colors in `part`, which is bytes of line `i`.
    /// They are whole, as far as they are on the line.
    pub fn tokens(&self, i: usize, part: &Range<usize>) -> LineSpans {
        let Some(c) = &self.colors else {
            return Vec::new();
        };
        let start = self.text.start(i);
        let end = start + self.text.line(i).len();
        let first = c
            .tokens
            .partition_point(|t| t.1 as usize <= start + part.start);
        c.tokens[first..]
            .iter()
            .map(|&(s, e, kind)| (s as usize, e as usize, kind))
            .take_while(|&(s, ..)| s < start + part.end)
            .map(|(s, e, kind)| {
                let (s, e) = (s.max(start) - start, e.min(end) - start);
                (s as u32, e as u32, kind)
            })
            .collect()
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
        self.follow = delta > 0 && self.scroll == self.max_scroll();
    }

    fn hscroll_by(&mut self, delta: isize) {
        self.hscroll = self.hscroll.saturating_add_signed(delta);
        self.clamp();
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
                self.edge.stop();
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
        // The selection comes back once the mouse moves, if the button is
        // still down.
        self.edge.stop();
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
                KeyCode::Home => self.go_to_line(1),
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
            KeyCode::Char('g' | '<') | KeyCode::Home => self.go_to_line(count.unwrap_or(1)),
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
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.selection = None;
                if self.prompt.is_some() || usize::from(y) >= self.rows() {
                    return;
                }
                self.message = None;
                self.press = Some(self.place_at(x, y));
                self.edge.start(self.edges_at(x, y));
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                self.drag(x, y, Instant::now());
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if self.press.take().is_none() {
                    return;
                }
                match self.selection {
                    Some(s) if !s.is_empty() => {
                        self.clipboard = Some(select::text(&s, &self.text));
                        self.message = Some(("Copied to the clipboard".into(), false));
                    }
                    _ => self.selection = None,
                }
            }
            // The button is up, even if the terminal didn't say so.
            MouseEventKind::Moved => self.edge.stop(),
            _ => match self.wheel.step(&m) {
                Some(Step::Lines(n)) => self.scroll_by(n),
                Some(Step::Columns(n)) => self.hscroll_by(n),
                None => {}
            },
        }
    }

    /// Select up to the cell under the mouse, and scroll if it's at an
    /// edge, to select more than a screen.
    fn drag(&mut self, x: u16, y: u16, now: Instant) {
        let Some(anchor) = self.press else {
            return;
        };
        let (cols, lines) = self.edge.step(self.edges_at(x, y), now);
        if lines != 0 {
            self.scroll_by(lines);
        }
        if cols != 0 {
            self.hscroll_by(cols);
        }
        self.selection = Some(Selection {
            anchor,
            head: self.place_at(x, y),
        });
    }

    /// When a drag that's held at an edge scrolls next, if there is one.
    /// The main loop calls `drag_on` then.
    pub fn drag_due(&self) -> Option<Instant> {
        self.press.and(self.edge.due())
    }

    /// Go on with a drag whose mouse stays where it is.
    pub fn drag_on(&mut self, now: Instant) {
        match self.mouse {
            Some((x, y)) => self.drag(x, y, now),
            None => self.edge.stop(),
        }
    }

    /// The edges that a cell of the terminal is at, where a drag scrolls:
    /// the top line, the bar, and the columns on each side of the text.
    fn edges_at(&self, x: u16, y: u16) -> Edges {
        let left = self.text_x();
        let cols = if x < left {
            -1
        } else {
            isize::from(usize::from(x - left) >= self.room())
        };
        let lines = if y == 0 {
            -1
        } else {
            isize::from(usize::from(y) >= self.rows())
        };
        (cols, lines)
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

    /// The columns to mark as selected on line `i`, which may go on past
    /// its end.
    pub fn selected(&self, i: usize) -> Option<Range<usize>> {
        self.selection?.cols(i, 0, usize::MAX)
    }

    /// The matches on line `i` that start before its byte `end`, as byte
    /// ranges, and whether each one is the current match.
    pub fn marks(&self, i: usize, end: usize) -> Vec<(Range<usize>, bool)> {
        let Some(s) = &self.search else {
            return Vec::new();
        };
        let at = s.current.as_ref().filter(|h| h.line == i);
        s.in_line(self.text.line(i), end)
            .into_iter()
            .map(|r| (r.clone(), at.is_some_and(|h| h.bytes == r)))
            .collect()
    }

    /// Start typing a search, which goes up the text if `back`.
    fn open_prompt(&mut self, back: bool) {
        self.prompt = Some(Prompt {
            field: TextArea::new(false),
            back,
            view: (self.scroll, self.hscroll, self.follow),
            before: self.search.take(),
            note: None,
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
        if self.search.as_ref().is_some_and(|s| s.query == query) {
            return;
        }
        let back = p.back;
        (self.scroll, self.hscroll, self.follow) = p.view;
        self.search = (!query.is_empty()).then(|| Search::new(query, back));
        self.find_typed();
    }

    /// Go to the first match of the search being typed, if there is one,
    /// and note what to say about it.
    fn find_typed(&mut self) {
        let Some(back) = self.prompt.as_ref().map(|p| p.back) else {
            return;
        };
        let note = self.find(back);
        if let Some(p) = &mut self.prompt {
            p.note = note;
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
            self.search = p.before;
            if let Some(s) = &mut self.search {
                s.back = p.back;
            }
            self.next_match(false);
            return;
        }
        self.message = p.note;
    }

    /// Put the view and the search back as they were before the prompt.
    fn cancel(&mut self) {
        let Some(p) = self.prompt.take() else {
            return;
        };
        (self.scroll, self.hscroll, self.follow) = p.view;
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
        self.message = self.find(s.back != reverse);
    }

    /// Go to the next match from the current one or the screen, up the
    /// text if `back`, and give what to say about it, as in `message`.
    fn find(&mut self, back: bool) -> Option<(String, bool)> {
        let s = self.search.as_ref()?;
        let rows = self.scroll..self.scroll + self.rows();
        match s.next(&self.text, s.current.as_ref(), back, rows) {
            Some((hit, wrapped)) => {
                self.go(hit);
                wrapped.then(|| (wrapped_message(back), false))
            }
            None => Some((format!("Not found: {}", s.query), true)),
        }
    }

    /// Make `hit` the current match, and bring it into view if it isn't
    /// all on screen, in the middle of it.
    fn go(&mut self, hit: Hit) {
        let Range {
            start: from,
            end: to,
        } = self.text.cols(hit.line, &hit.bytes);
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
        assert_eq!(v.marks(5, 13), [(2..8, true)]);
        assert_eq!(v.marks(45, 18), [(6..12, false)]);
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
        assert!(v.prompt.as_ref().unwrap().missing());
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
    fn a_cancelled_search_forgets_a_match_that_moved() {
        let mut v = viewer("-\n-\n-\nneedle\n-\nneedle\n");
        v.layout(80, 10);
        keys(&mut v, "/needle");
        press(&mut v, KeyCode::Enter);
        let line = |v: &Viewer| v.search.as_ref()?.current.as_ref().map(|h| h.line);
        assert_eq!(line(&v), Some(3));
        keys(&mut v, "/x");
        v.set_text(b"-\nneedle\n-\n-\n-\nneedle\n");
        press(&mut v, KeyCode::Esc);
        assert_eq!(v.search.as_ref().unwrap().query, "needle");
        assert_eq!(line(&v), None);
        // It goes on from the view, not from where the match was.
        keys(&mut v, "n");
        assert_eq!(line(&v), Some(1));
    }

    #[test]
    fn a_search_being_typed_finds_a_match_that_comes_later() {
        let missing = |v: &Viewer| v.prompt.as_ref().unwrap().missing();
        let line = |v: &Viewer| v.search.as_ref()?.current.as_ref().map(|h| h.line);
        for follow in [false, true] {
            let mut v = Viewer::new("standard input".into(), Config::default());
            v.loading = true;
            v.layout(80, 10);
            v.push(numbered(40).as_bytes());
            keys(&mut v, if follow { "G/needle" } else { "/needle" });
            assert!(missing(&v));
            // The match comes in two pieces.
            v.push(b"a nee");
            assert!(missing(&v));
            assert_eq!(v.scroll, if follow { 31 } else { 0 });
            v.push(b"dle\n");
            assert!(!missing(&v));
            assert_eq!(line(&v), Some(40));
            assert_eq!(v.scroll, 31);
            // Later ones don't move the view from the first.
            v.push(format!("{}needle\n", numbered(40)).as_bytes());
            assert_eq!((line(&v), v.scroll), (Some(40), 31));
            press(&mut v, KeyCode::Enter);
            assert_eq!(v.message, None);
        }

        // Esc still goes back to where the view was.
        let mut v = viewer(&numbered(40));
        v.layout(80, 10);
        keys(&mut v, "5g/needle");
        v.set_text(format!("{}needle\n", numbered(40)).as_bytes());
        assert_eq!((line(&v), missing(&v)), (Some(40), false));
        press(&mut v, KeyCode::Esc);
        assert_eq!(v.scroll, 4);

        // A file that's replaced can lose the match, or bring one.
        keys(&mut v, "/needle");
        v.set_text(b"nothing\n");
        assert_eq!((line(&v), missing(&v)), (None, true));
        v.set_text(b"a\nneedle\n");
        assert_eq!((line(&v), missing(&v)), (Some(1), false));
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

    /// The tokens on line `i`.
    fn tokens(v: &Viewer, i: usize) -> LineSpans {
        v.tokens(i, &(0..v.text.line(i).len()))
    }

    #[test]
    fn lexes_small_texts_at_once_and_large_ones_in_the_background() {
        let mut v = viewer("fn main() {}\n// done\n");
        assert!(tokens(&v, 0).is_empty());
        v.lang = Some(Language::Rust);
        assert!(v.lex().is_none());
        assert!(tokens(&v, 0).contains(&(0, 2, Kind::Keyword)));
        assert_eq!(tokens(&v, 1), [(0, 7, Kind::Comment)]);
        assert!(v.lex().is_none(), "nothing more to do");

        let big = "// a comment\n".repeat(DRAW_LEX_BYTES / 13 + 1);
        v.set_text(big.as_bytes());
        assert!(tokens(&v, 0).is_empty());
        let job = v.lex().unwrap();
        assert!(v.lex().is_none(), "one job at a time");
        // A job for a text that was replaced since is dropped.
        v.set_text(format!("/{big}").as_bytes());
        v.set_colors(job.run());
        assert!(tokens(&v, 0).is_empty());
        let job = v.lex().unwrap();
        v.set_colors(job.run());
        assert_eq!(tokens(&v, 0), [(0, 13, Kind::Comment)]);
        assert!(v.lex().is_none());
        // A text that only grew keeps its colors until it's lexed again.
        v.set_text(format!("/{big}// more\n").as_bytes());
        assert_eq!(tokens(&v, 0), [(0, 13, Kind::Comment)]);
        assert!(v.lex().is_some());
    }

    #[test]
    fn lexes_a_pipe_again_only_when_it_has_to() {
        let mut v = Viewer::new("standard input".into(), Config::default());
        v.loading = true;
        v.lang = Some(Language::Rust);
        v.layout(80, 10);
        let lexed = |v: &mut Viewer| {
            assert!(v.lex().is_none());
            v.colors.as_ref().unwrap().len
        };
        let line = b"// a comment\n";
        let lines = |n: usize| line.repeat(n);
        // A little text is lexed each time more comes.
        v.push(&lines(10));
        assert_eq!(lexed(&mut v), 130);
        v.push(line);
        assert_eq!(lexed(&mut v), 143);
        // Once there's enough of it past the screen, the rest waits, until
        // there's twice as much.
        v.push(&lines(9_989));
        assert_eq!(lexed(&mut v), 130_000);
        v.push(&lines(9_999));
        assert_eq!(lexed(&mut v), 130_000);
        v.push(line);
        assert_eq!(lexed(&mut v), 260_000);
        // Going there gives it colors, and so does the end of the pipe.
        v.push(line);
        assert_eq!(lexed(&mut v), 260_000);
        keys(&mut v, "G");
        assert_eq!(lexed(&mut v), 260_013);
        assert_eq!(tokens(&v, 20_000), [(0, 12, Kind::Comment)]);
        keys(&mut v, "g");
        v.push(line);
        assert_eq!(lexed(&mut v), 260_013);
        v.end();
        assert_eq!(lexed(&mut v), 260_026);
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
        assert_eq!(v.selected(0), Some(6..usize::MAX));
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

    #[test]
    fn a_drag_held_at_an_edge_scrolls_by_time() {
        let text: String = (0..30)
            .map(|i| format!("line {i} {}\n", "x".repeat(40)))
            .collect();
        let mut v = viewer(&text);
        v.layout(22, 5);
        let mouse = |v: &mut Viewer, kind, column, row| {
            v.handle(&Event::Mouse(MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            }));
        };
        let (down, drag, up) = (
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Drag(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        );
        v.scroll = 10;
        // Along the top line, which the drag started on.
        mouse(&mut v, down, 1, 0);
        for x in 2..8 {
            mouse(&mut v, drag, x, 0);
        }
        assert_eq!((v.scroll, v.drag_due()), (10, None));
        assert_eq!(v.selected(10), Some(0..7));
        // Once it has left that line, coming back scrolls: a line now, and
        // more by time, but not for each cell the mouse crosses.
        mouse(&mut v, drag, 8, 1);
        for x in 1..5 {
            mouse(&mut v, drag, x, 0);
        }
        let due = v.drag_due().unwrap();
        v.drag_on(due);
        assert_eq!(v.scroll, 8);
        assert_eq!(v.selection.unwrap().head, Place { line: 8, col: 3 });
        // On the bar and past the right edge, it scrolls both ways.
        mouse(&mut v, drag, 5, 2);
        assert_eq!(v.drag_due(), None);
        mouse(&mut v, drag, 21, 5);
        v.drag_on(v.drag_due().unwrap());
        assert_eq!((v.scroll, v.hscroll), (10, 2));
        mouse(&mut v, up, 21, 5);
        assert_eq!(v.drag_due(), None);
        // A key stops it, and so does the window losing the focus.
        for stop in [
            Event::Key(KeyEvent::new(KeyCode::Char('0'), KeyModifiers::NONE)),
            Event::FocusLost,
        ] {
            mouse(&mut v, down, 5, 2);
            mouse(&mut v, drag, 5, 5);
            assert!(v.drag_due().is_some());
            v.handle(&stop);
            assert_eq!(v.drag_due(), None);
        }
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
                        if let Some(due) = v.drag_due() {
                            v.drag_on(due);
                        }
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
                        v.wheel = Wheel::default();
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
