//! terdown: a reader for Markdown documents.
//!
//! It draws a document the way tergi draws commit messages
//! (`ui::markdown::document`), wrapped to the terminal, and scrolls it
//! with less's and vim's keys. It reads the file again when it changes.
//! `design/terdown.md` explains how it works.

pub mod draw;
pub mod link;
pub mod run;
pub mod search;
pub mod select;

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};

use crate::config::Config;
use crate::theme::{TerminalColors, Theme};
use crate::ui::markdown::{self, Rendered};
use crate::ui::text::line_width;
use crate::ui::textarea::{Outcome, TextArea};
use link::Target;
use search::{Place, Search};
use select::Selection;

/// The blank columns on each side of the document.
pub const MARGIN: u16 = 1;

/// How far the sideways keys scroll, as in tergi.
const SIDEWAYS: usize = 8;

/// The document on screen, and where the reader is in it.
pub struct Viewer {
    /// What the document is called in the bar: the path it was opened
    /// with, or "standard input".
    pub name: String,
    /// The file shown, as it was named, without `.` and `..` parts
    /// (`link::normalize`), or `None` for standard input.
    pub path: Option<PathBuf>,
    text: String,
    pub cfg: Config,
    pub theme: Theme,
    terminal_colors: Option<TerminalColors>,
    /// The document as drawn for `wrapped`, the width it was wrapped to.
    doc: Rendered,
    wrapped: Option<usize>,
    /// The widest line of `doc`.
    widest: usize,
    /// The first line on screen, and the columns scrolled off the left.
    pub scroll: usize,
    pub hscroll: usize,
    /// The columns and rows that the document had in the last frame.
    view: (u16, u16),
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
    /// The link that Tab went to, which Enter follows.
    pub link: Option<usize>,
    /// The places that links were followed from, the last one last.
    back: Vec<Visit>,
    /// Where to put the view once the document is laid out.
    pending: Option<Pending>,
    /// A link for the main loop to open, which takes reading a file or
    /// starting a program.
    pub request: Option<Request>,
    /// Where the mouse is, if it's over the terminal.
    mouse: Option<(u16, u16)>,
    /// Where the left button went down, while it's down.
    press: Option<Press>,
    /// The text selected by dragging the mouse.
    pub selection: Option<Selection>,
    /// Text for the main loop to copy to the clipboard.
    pub clipboard: Option<String>,
    /// The way the last wheel step scrolled, sideways or not, and when.
    last_scroll: Option<(bool, Instant)>,
}

/// Where the left mouse button went down.
#[derive(Debug, Clone, Copy)]
struct Press {
    at: Place,
    /// The link it went down on, which a click follows.
    link: Option<usize>,
}

/// What the main loop has to do for the viewer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// Open where a link goes, here or in a new pane.
    Open(Target, How),
}

/// Where to open a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum How {
    /// In place of this document, which going back brings back.
    Here,
    /// In a new pane to the right of this one, or below it, in Rex.
    Right,
    Below,
}

/// A place the reader followed a link from, to go back to.
struct Visit {
    path: Option<PathBuf>,
    name: String,
    text: String,
    place: Spot,
}

/// Where the view is in a document, in a way that keeps across widths.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Spot {
    /// The top line's block and how many lines into it, from `anchor`.
    top: Option<(usize, usize)>,
    hscroll: usize,
    link: Option<usize>,
}

/// Where the view goes once a new document is laid out.
enum Pending {
    /// To the heading with this anchor.
    Anchor(String),
    /// Back to where it was.
    Spot(Spot),
}

/// A search being typed in the bar. The view follows the first match as
/// the query changes, from where it was when the prompt opened.
pub struct Prompt {
    pub field: TextArea,
    /// Whether it searches up the document, after `?`.
    pub back: bool,
    /// Where the view was, and the search before this one, which come
    /// back if the prompt is cancelled.
    scroll: usize,
    hscroll: usize,
    before: Option<Search>,
    /// Whether the first match is only past an end of the document.
    wrapped: bool,
}

impl Viewer {
    pub fn new(name: String, text: String, cfg: Config) -> Viewer {
        let theme = Theme::named(&cfg.theme).unwrap_or_default();
        Viewer {
            name,
            text,
            cfg,
            theme,
            terminal_colors: None,
            doc: Rendered::default(),
            wrapped: None,
            widest: 0,
            scroll: 0,
            hscroll: 0,
            view: (0, 0),
            message: None,
            quit: false,
            suspend: false,
            reload: false,
            search: None,
            prompt: None,
            path: None,
            link: None,
            back: Vec::new(),
            pending: None,
            request: None,
            mouse: None,
            press: None,
            selection: None,
            clipboard: None,
            last_scroll: None,
        }
    }

    /// Start at the heading that `anchor` names, as a link's `#` part
    /// does.
    pub fn start_at(&mut self, anchor: String) {
        self.pending = Some(Pending::Anchor(anchor));
    }

    /// The drawn lines, as `layout` last drew them.
    pub fn lines(&self) -> &[ratatui::text::Line<'static>] {
        &self.doc.lines
    }

    /// The lines that headings start on, and their levels.
    pub fn headings(&self) -> &[(usize, u8)] {
        &self.doc.headings
    }

    /// The links, as `layout` last drew them.
    pub fn links(&self) -> &[markdown::Link] {
        &self.doc.links
    }

    /// Show new text for the document, from the same place on, as near
    /// as the lines allow. The edit is most likely where the reader is.
    pub fn set_text(&mut self, text: String) {
        if text == self.text {
            return;
        }
        self.text = text;
        // The matches and the links move, and the next search goes on
        // from the view.
        for s in self.searches() {
            s.current = None;
        }
        self.link = None;
        if let Some(w) = self.wrapped {
            self.render(w);
            self.clamp();
        }
    }

    pub fn set_config(&mut self, cfg: Config) {
        self.cfg = cfg;
        self.theme =
            Theme::resolve(&self.cfg.theme, self.terminal_colors.as_ref()).unwrap_or_default();
        // The colors and the width may have changed, and `layout` keeps
        // the place.
        self.wrapped = None;
    }

    pub fn set_terminal_colors(&mut self, colors: Option<TerminalColors>) {
        if self.terminal_colors == colors {
            return;
        }
        self.terminal_colors = colors;
        if self.theme.id == Theme::TERMINAL {
            self.theme = Theme::resolve(Theme::TERMINAL, colors.as_ref()).unwrap_or_default();
            self.wrapped = None;
        }
    }

    /// The width that lines wrap to in a view `cols` wide: the view less
    /// its margins, but no wider than the text width.
    fn wrap_width(&self, cols: u16) -> usize {
        let room = usize::from(cols.saturating_sub(2 * MARGIN)).max(1);
        match self.cfg.terdown.text_width {
            0 => room,
            w => room.min(w),
        }
    }

    /// Get ready to draw in a view of `cols` by `rows`, drawing the
    /// document again if its width, its colors or the settings changed.
    /// The same text stays at the top, as near as the new lines allow.
    pub fn layout(&mut self, cols: u16, rows: u16) {
        self.view = (cols, rows);
        let w = self.wrap_width(cols);
        if self.wrapped != Some(w) {
            // A search being typed keeps where the view was before it
            // too, to go back to.
            let anchor = self.anchor(self.scroll);
            let before = self.prompt.as_ref().and_then(|p| self.anchor(p.scroll));
            self.render(w);
            if let Some((block, k)) = anchor {
                self.scroll = self.line_in_block(block, k);
            }
            if let Some((block, k)) = before {
                let line = self.line_in_block(block, k);
                if let Some(p) = &mut self.prompt {
                    p.scroll = line;
                }
            }
        }
        self.apply_pending();
        self.clamp();
    }

    /// Put the view where a new document asked for, now that it's laid
    /// out.
    fn apply_pending(&mut self) {
        if self.wrapped.is_none() {
            return;
        }
        match self.pending.take() {
            Some(Pending::Anchor(a)) => match self.heading_line(&a) {
                Some(line) => self.scroll = line,
                None => self.message = Some((format!("There's no heading #{a}"), true)),
            },
            Some(Pending::Spot(spot)) => {
                if let Some((block, k)) = spot.top {
                    self.scroll = self.line_in_block(block, k);
                }
                self.hscroll = spot.hscroll;
                self.link = spot.link.filter(|&i| i < self.doc.links.len());
            }
            None => {}
        }
    }

    fn render(&mut self, width: usize) {
        // What's selected moves.
        self.selection = None;
        self.press = None;
        self.doc = markdown::document(&self.text, width, &self.theme, self.cfg.rainbow_identifiers);
        self.widest = self.doc.lines.iter().map(line_width).max().unwrap_or(0);
        self.wrapped = Some(width);
        let doc = std::mem::take(&mut self.doc);
        for s in self.searches() {
            s.find(&doc);
        }
        self.doc = doc;
    }

    /// The search, and the one that a cancelled prompt brings back.
    fn searches(&mut self) -> impl Iterator<Item = &mut Search> {
        let before = self.prompt.as_mut().and_then(|p| p.before.as_mut());
        self.search.iter_mut().chain(before)
    }

    /// Where a line, such as the top one, is in the text: the start of
    /// its block, and how many lines into it.
    fn anchor(&self, line: usize) -> Option<(usize, usize)> {
        let block = *self.doc.blocks.get(line)?;
        let before = self.doc.blocks[..line]
            .iter()
            .rev()
            .take_while(|&&b| b == block)
            .count();
        Some((block, before))
    }

    /// The line `k` lines into the block that starts at `block`, or the
    /// block's last line if it's shorter now. If no block starts there,
    /// the first after it.
    fn line_in_block(&self, block: usize, k: usize) -> usize {
        let blocks = &self.doc.blocks;
        let first = blocks.partition_point(|&b| b < block);
        let len = blocks[first..].iter().take_while(|&&b| b == block).count();
        first + k.min(len.saturating_sub(1))
    }

    /// How many rows the document has.
    fn rows(&self) -> usize {
        usize::from(self.view.1)
    }

    pub fn max_scroll(&self) -> usize {
        self.doc.lines.len().saturating_sub(self.rows())
    }

    /// The columns that the document has on screen.
    fn room(&self) -> usize {
        usize::from(self.view.0.saturating_sub(2 * MARGIN))
    }

    fn max_hscroll(&self) -> usize {
        self.widest.saturating_sub(self.room())
    }

    fn clamp(&mut self) {
        self.scroll = self.scroll.min(self.max_scroll());
        self.hscroll = self.hscroll.min(self.max_hscroll());
    }

    fn scroll_by(&mut self, delta: isize) {
        self.scroll = self.scroll.saturating_add_signed(delta);
        self.clamp();
    }

    fn hscroll_by(&mut self, delta: isize) {
        self.hscroll = self.hscroll.saturating_add_signed(delta);
        self.clamp();
    }

    /// Put the next heading below the top line at the top, or with
    /// `back`, the one above it.
    fn heading(&mut self, back: bool) {
        let at = self.scroll;
        let found = if back {
            self.doc.headings.iter().rev().find(|h| h.0 < at)
        } else {
            self.doc.headings.iter().find(|h| h.0 > at)
        };
        if let Some(&(line, _)) = found {
            self.scroll = line;
            self.clamp();
        }
    }

    /// Where the view is, as vim says it: `All` when the whole document
    /// fits, `Top`, `Bot`, or how far down it is.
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
        let rows = isize::try_from(self.rows()).unwrap_or(isize::MAX).max(1);
        let half = (rows / 2).max(1);
        if k.modifiers.contains(KeyModifiers::CONTROL) {
            match k.code {
                KeyCode::Char('c') => self.quit = true,
                KeyCode::Char('z') => self.suspend = true,
                KeyCode::Char('e' | 'n') => self.scroll_by(1),
                KeyCode::Char('y' | 'p') => self.scroll_by(-1),
                KeyCode::Char('f') => self.scroll_by(rows),
                KeyCode::Char('b') => self.scroll_by(-rows),
                KeyCode::Char('d') => self.scroll_by(half),
                KeyCode::Char('u') => self.scroll_by(-half),
                KeyCode::Char('o') => self.go_back(),
                KeyCode::Home => self.scroll = 0,
                KeyCode::End => self.scroll = self.max_scroll(),
                _ => {}
            }
            return;
        }
        match k.code {
            KeyCode::Char('/') => self.open_prompt(false),
            KeyCode::Char('?') => self.open_prompt(true),
            KeyCode::Char('n') => self.next_match(false),
            KeyCode::Char('N') => self.next_match(true),
            KeyCode::BackTab => self.next_link(true),
            KeyCode::Tab => self.next_link(k.modifiers.contains(KeyModifiers::SHIFT)),
            KeyCode::Enter if self.link_on_screen().is_some() => {
                if let Some(i) = self.link {
                    self.follow(i, How::Here);
                }
            }
            KeyCode::Backspace => self.go_back(),
            // Esc takes away the marks of a search and the link Tab went
            // to before it quits.
            KeyCode::Esc if self.search.is_some() || self.link.is_some() => {
                self.search = None;
                self.link = None;
            }
            KeyCode::Char('q' | 'Q') | KeyCode::Esc => self.quit = true,
            KeyCode::Char('j') | KeyCode::Down | KeyCode::Enter => self.scroll_by(1),
            KeyCode::Char('k') | KeyCode::Up => self.scroll_by(-1),
            KeyCode::Char(' ' | 'f') | KeyCode::PageDown => self.scroll_by(rows),
            KeyCode::Char('b') | KeyCode::PageUp => self.scroll_by(-rows),
            KeyCode::Char('d') => self.scroll_by(half),
            KeyCode::Char('u') => self.scroll_by(-half),
            KeyCode::Char('g' | '<') | KeyCode::Home => self.scroll = 0,
            KeyCode::Char('G' | '>') | KeyCode::End => self.scroll = self.max_scroll(),
            KeyCode::Char('h') | KeyCode::Left => self.hscroll_by(-(SIDEWAYS as isize)),
            KeyCode::Char('l') | KeyCode::Right => self.hscroll_by(SIDEWAYS as isize),
            KeyCode::Char('0') => self.hscroll = 0,
            KeyCode::Char('}' | ']') => self.heading(false),
            KeyCode::Char('{' | '[') => self.heading(true),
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
                let link = self.link_at(x, y);
                // In Rex, Ctrl opens the link in a new pane, to the right
                // or with Shift below.
                if mods.contains(KeyModifiers::CONTROL) {
                    if let Some(i) = link {
                        let below = mods.contains(KeyModifiers::SHIFT);
                        self.follow(i, if below { How::Below } else { How::Right });
                    }
                    return;
                }
                self.press = Some(Press {
                    at: self.place_at(x, y),
                    link,
                });
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let Some(press) = self.press else {
                    return;
                };
                // Dragging onto the top line or the bar scrolls, to select
                // more than a screen.
                let rows = self.rows();
                if y == 0 {
                    self.scroll_by(-1);
                } else if usize::from(y) >= rows {
                    self.scroll_by(1);
                }
                self.selection = Some(Selection {
                    anchor: press.at,
                    head: self.place_at(x, y),
                });
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let Some(press) = self.press.take() else {
                    return;
                };
                match self.selection {
                    Some(s) if !s.is_empty() => {
                        self.clipboard = Some(s.text(&self.doc));
                        self.message = Some(("Copied to the clipboard".into(), false));
                    }
                    // A click on a link follows it.
                    _ => {
                        self.selection = None;
                        if let Some(i) = press.link.filter(|&i| self.link_at(x, y) == Some(i)) {
                            self.follow(i, How::Here);
                        }
                    }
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

    /// The place in the document under a cell of the terminal, as near
    /// as there is one.
    fn place_at(&self, x: u16, y: u16) -> Place {
        let y = usize::from(y).min(self.rows().saturating_sub(1));
        Place {
            line: (self.scroll + y).min(self.doc.lines.len().saturating_sub(1)),
            col: self.hscroll + usize::from(x.saturating_sub(MARGIN)),
        }
    }

    /// The link under a cell of the terminal.
    fn link_at(&self, x: u16, y: u16) -> Option<usize> {
        if usize::from(y) >= self.rows() || x < MARGIN {
            return None;
        }
        let line = self.scroll + usize::from(y);
        let col = self.hscroll + usize::from(x - MARGIN);
        self.doc.links.iter().position(|l| {
            l.spans
                .iter()
                .any(|(at, cols)| *at == line && cols.contains(&col))
        })
    }

    /// The link under the mouse.
    pub fn hover(&self) -> Option<usize> {
        let (x, y) = self.mouse?;
        self.link_at(x, y)
    }

    /// The shape for the mouse pointer: a hand over a link, and a text
    /// cursor over the rest of the document, which can be selected.
    pub fn pointer(&self) -> &'static str {
        match self.mouse {
            _ if self.hover().is_some() => "pointer",
            Some((_, y)) if usize::from(y) < self.rows() => "text",
            _ => "default",
        }
    }

    /// The columns to mark as selected on `lines`.
    pub fn selected(&self, lines: Range<usize>) -> Vec<(usize, Range<usize>)> {
        let Some(s) = self.selection else {
            return Vec::new();
        };
        lines
            .filter_map(|line| {
                let l = self.doc.lines.get(line)?;
                let prefix = self.doc.prefixes.get(line).copied().unwrap_or(0);
                Some((line, s.cols(line, prefix, line_width(l))?))
            })
            .collect()
    }

    /// Start typing a search, which goes up the document if `back`.
    fn open_prompt(&mut self, back: bool) {
        self.prompt = Some(Prompt {
            field: TextArea::new(false),
            back,
            scroll: self.scroll,
            hscroll: self.hscroll,
            before: self.search.take(),
            wrapped: false,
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
        self.search = None;
        let mut wrapped = false;
        if !query.is_empty() {
            let mut s = Search::new(query, back);
            s.find(&self.doc);
            let next = s.next(back, scroll..scroll + self.rows());
            self.search = Some(s);
            if let Some((i, w)) = next {
                wrapped = w;
                self.go(i);
            }
        }
        if let Some(p) = &mut self.prompt {
            p.wrapped = wrapped;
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
            self.search = p.before.map(|s| Search { back: p.back, ..s });
            self.next_match(false);
            return;
        }
        match &self.search {
            Some(s) if s.matches.is_empty() => {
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
        match s.next(back, self.scroll..self.scroll + self.rows()) {
            Some((i, wrapped)) => {
                self.go(i);
                if wrapped {
                    self.message = Some((wrapped_message(back), false));
                }
            }
            None => self.message = Some((format!("Not found: {}", s.query), true)),
        }
    }

    /// Make match `i` the current one, and bring it into view if it isn't
    /// all on screen, in the middle of it.
    fn go(&mut self, i: usize) {
        let Some(s) = &mut self.search else {
            return;
        };
        let Some(&m) = s.matches.get(i) else {
            return;
        };
        s.current = Some(i);
        self.reveal(m.start, m.end);
    }

    /// Bring the text from `start` to `end` into view if it isn't all on
    /// screen, in the middle of it.
    fn reveal(&mut self, start: Place, end: Place) {
        let rows = self.rows();
        if start.line < self.scroll || end.line >= self.scroll + rows {
            let tall = end.line - start.line + 1;
            self.scroll = start.line.saturating_sub(rows.saturating_sub(tall) / 2);
        }
        // Text on more than one line is in a paragraph, which fits the
        // view unless it's very narrow, so its first line is enough.
        let room = self.room();
        let (from, to) = (start.col, end.col.max(start.col));
        if from < self.hscroll || to > self.hscroll + room {
            self.hscroll = if to <= room {
                0
            } else {
                from.saturating_sub(room.saturating_sub(to - from) / 2)
            };
        }
        self.clamp();
    }

    /// The parts of matches on `lines` to mark: each one's line, its
    /// columns, and whether it's the current match.
    pub fn marks(&self, lines: Range<usize>) -> Vec<(usize, Range<usize>, bool)> {
        let mut out = Vec::new();
        let Some(s) = self.search.as_ref().filter(|_| !lines.is_empty()) else {
            return out;
        };
        let first = s.matches.partition_point(|m| m.end.line < lines.start);
        for (i, m) in s.matches.iter().enumerate().skip(first) {
            if m.start.line >= lines.end {
                break;
            }
            for line in m.start.line.max(lines.start)..=m.end.line.min(lines.end - 1) {
                let Some(l) = self.doc.lines.get(line) else {
                    break;
                };
                let prefix = self.doc.prefixes.get(line).copied().unwrap_or(0);
                if let Some(cols) = m.cols(line, prefix, line_width(l)) {
                    out.push((line, cols, s.current == Some(i)));
                }
            }
        }
        out
    }

    /// How many matches the search found, for the bar: which one it's
    /// at, if it's at one.
    pub fn count(&self) -> Option<String> {
        let s = self.search.as_ref()?;
        Some(match (s.current, s.matches.len()) {
            (_, 0) if self.prompt.is_some() => "No matches".into(),
            (_, 0) => return None,
            (Some(i), n) => format!("{}/{n}", i + 1),
            (None, 1) => "1 match".into(),
            (None, n) => format!("{n} matches"),
        })
    }

    /// The links that are drawn somewhere, by number, with the line each
    /// one starts on.
    fn drawn_links(&self) -> Vec<(usize, usize)> {
        self.doc
            .links
            .iter()
            .enumerate()
            .filter_map(|(i, l)| l.spans.first().map(|(line, _)| (i, *line)))
            .collect()
    }

    /// The link that Tab went to, if it starts on screen.
    pub fn link_on_screen(&self) -> Option<&markdown::Link> {
        let l = self.doc.links.get(self.link?)?;
        let (line, _) = l.spans.first()?;
        (self.scroll..self.scroll + self.rows())
            .contains(line)
            .then_some(l)
    }

    /// Go to the next link, or with `back` the one before, from the link
    /// Tab went to if it's on screen, or else from the screen, as `n`
    /// goes through matches.
    fn next_link(&mut self, back: bool) {
        let links = self.drawn_links();
        let current = self
            .link
            .and_then(|i| links.iter().position(|&(j, _)| j == i));
        let rows = self.scroll..self.scroll + self.rows();
        let Some((k, wrapped)) = search::next(links.len(), |k| links[k].1, current, back, rows)
        else {
            self.message = Some(("There are no links here".into(), false));
            return;
        };
        let i = links[k].0;
        self.link = Some(i);
        if wrapped {
            self.message = Some((wrapped_message(back), false));
        }
        let spans = &self.doc.links[i].spans;
        if let (Some((first, from)), Some((last, to))) = (spans.first(), spans.last()) {
            let start = Place {
                line: *first,
                col: from.start,
            };
            let end = Place {
                line: *last,
                col: to.end,
            };
            self.reveal(start, end);
        }
    }

    /// The folder that the document's links start from: the file's, or
    /// for standard input, the current one.
    pub fn dir(&self) -> PathBuf {
        self.path
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .unwrap_or_default()
    }

    /// Follow link `i`. A heading in this document is here, and anything
    /// else is for the main loop to open (`request`).
    pub fn follow(&mut self, i: usize, how: How) {
        let Some(l) = self.doc.links.get(i) else {
            return;
        };
        let here = self.path.clone();
        let target = match link::target(&l.dest, &self.dir()) {
            None => {
                self.message = Some(("The link goes nowhere".into(), true));
                return;
            }
            // Another pane opens this file at the heading.
            Some(Target::Anchor(anchor)) if how != How::Here && here.is_some() => Target::File {
                path: here.unwrap_or_default(),
                rooted: false,
                anchor: Some(anchor),
            },
            Some(Target::Anchor(anchor)) => return self.jump(&anchor),
            Some(Target::File { path, anchor, .. })
                if how == How::Here && here.as_ref() == Some(&path) =>
            {
                return self.jump(&anchor.unwrap_or_default());
            }
            Some(t) => t,
        };
        self.request = Some(Request::Open(target, how));
    }

    /// The line of the heading that `anchor` names, which may be written
    /// in other cases. An empty anchor, or `top` if no heading has it,
    /// is the top of the document.
    fn heading_line(&self, anchor: &str) -> Option<usize> {
        let anchors = &self.doc.anchors;
        let lower = anchor.to_lowercase();
        let i = anchors
            .iter()
            .position(|a| a == anchor)
            .or_else(|| anchors.iter().position(|a| *a == lower));
        match i {
            Some(i) => self.doc.headings.get(i).map(|h| h.0),
            None => (anchor.is_empty() || lower == "top").then_some(0),
        }
    }

    /// Go to the heading that `anchor` names, from where going back
    /// comes back to.
    fn jump(&mut self, anchor: &str) {
        let Some(line) = self.heading_line(anchor) else {
            self.message = Some((format!("There's no heading #{anchor}"), true));
            return;
        };
        let visit = self.visit();
        self.back.push(visit);
        self.scroll = line;
        self.clamp();
    }

    /// Where the view is now, to come back to.
    fn spot(&self) -> Spot {
        Spot {
            top: self.anchor(self.scroll),
            hscroll: self.hscroll,
            link: self.link,
        }
    }

    fn visit(&self) -> Visit {
        Visit {
            path: self.path.clone(),
            name: self.name.clone(),
            text: self.text.clone(),
            place: self.spot(),
        }
    }

    /// Show another document, which a link led to, at the heading that
    /// `anchor` names. Going back comes back here.
    pub fn show(
        &mut self,
        path: Option<PathBuf>,
        name: String,
        text: String,
        anchor: Option<String>,
    ) {
        let visit = self.visit();
        self.back.push(visit);
        self.load(path, name, text, anchor.map(Pending::Anchor));
    }

    fn load(&mut self, path: Option<PathBuf>, name: String, text: String, at: Option<Pending>) {
        self.path = path;
        self.name = name;
        self.text = text;
        self.doc = Rendered::default();
        self.widest = 0;
        self.scroll = 0;
        self.hscroll = 0;
        self.link = None;
        for s in self.searches() {
            s.current = None;
        }
        self.pending = at;
        if let Some(w) = self.wrapped {
            self.render(w);
            self.apply_pending();
            self.clamp();
        }
    }

    /// Go back to where the last link was followed from.
    fn go_back(&mut self) {
        let Some(v) = self.back.pop() else {
            self.message = Some(("Nothing to go back to".into(), false));
            return;
        };
        // The same file may have changed since, and another one is read
        // again in case it did.
        let text = if v.path == self.path {
            std::mem::take(&mut self.text)
        } else {
            self.reload = v.path.is_some();
            v.text
        };
        self.load(v.path, v.name, text, Some(Pending::Spot(v.place)));
    }

    /// The terminal's title: terdown and the file's name.
    pub fn title(&self) -> Option<String> {
        if !self.cfg.terminal_title {
            return None;
        }
        let name = std::path::Path::new(&self.name)
            .file_name()
            .map_or_else(|| self.name.clone(), |n| n.to_string_lossy().into_owned());
        Some(crate::util::one_line(&format!("terdown: {name}"), 200))
    }
}

/// What to say when a search goes on past an end of the document.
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
    use crossterm::event::KeyEvent;

    fn viewer(text: &str) -> Viewer {
        let mut cfg = Config::default();
        cfg.terdown.text_width = 0;
        Viewer::new("doc.md".into(), text.into(), cfg)
    }

    fn press(v: &mut Viewer, code: KeyCode) {
        v.handle(&Event::Key(KeyEvent::from(code)));
    }

    fn paragraphs(n: usize) -> String {
        (0..n)
            .map(|i| format!("Paragraph {i} has some words in it."))
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    #[test]
    fn scrolls_within_the_document() {
        let mut v = viewer(&paragraphs(20));
        v.layout(80, 10);
        // 20 paragraphs and the 19 blank lines between them.
        assert_eq!(v.lines().len(), 39);
        assert_eq!(v.max_scroll(), 29);
        assert_eq!(v.position(), "Top");
        press(&mut v, KeyCode::Char('j'));
        assert_eq!(v.scroll, 1);
        press(&mut v, KeyCode::Char(' '));
        assert_eq!(v.scroll, 11);
        assert_eq!(v.position(), "37%");
        press(&mut v, KeyCode::Char('G'));
        assert_eq!((v.scroll, v.position().as_str()), (29, "Bot"));
        press(&mut v, KeyCode::Char('j'));
        assert_eq!(v.scroll, 29);
        press(&mut v, KeyCode::Char('u'));
        assert_eq!(v.scroll, 24);
        press(&mut v, KeyCode::Char('g'));
        assert_eq!(v.scroll, 0);
        press(&mut v, KeyCode::Char('k'));
        assert_eq!(v.scroll, 0);
        press(&mut v, KeyCode::Char('q'));
        assert!(v.quit);

        let mut v = viewer("Short.");
        v.layout(80, 10);
        assert_eq!(v.position(), "All");
    }

    #[test]
    fn keeps_its_place_when_the_width_changes() {
        let text = format!(
            "{}\n\nThe one to keep at the top.\n\n{}",
            paragraphs(10),
            paragraphs(10)
        );
        let mut v = viewer(&text);
        v.layout(80, 5);
        let keep = v
            .lines()
            .iter()
            .position(|l| l.to_string().contains("keep"))
            .unwrap();
        v.scroll = keep;
        v.layout(14, 5);
        assert!(
            v.lines()[v.scroll].to_string().starts_with("The one"),
            "{:?}",
            v.lines()[v.scroll]
        );
        v.layout(200, 5);
        assert_eq!(v.scroll, keep);
    }

    #[test]
    fn wraps_to_the_text_width() {
        let mut v = viewer(&"word ".repeat(100));
        v.cfg.terdown.text_width = 30;
        v.layout(80, 10);
        assert!(v.lines().iter().all(|l| line_width(l) <= 30));
        assert!(v.lines().iter().any(|l| line_width(l) > 24));
        // A narrower terminal wins, less its margins.
        v.layout(20, 10);
        assert!(v.lines().iter().all(|l| line_width(l) <= 18));
    }

    #[test]
    fn jumps_between_headings() {
        let text = format!(
            "# One\n\n{}\n\n## Two\n\n{}\n\n## Three\n\nEnd.",
            paragraphs(5),
            paragraphs(5)
        );
        let mut v = viewer(&text);
        v.layout(80, 5);
        let lines: Vec<usize> = v.headings().iter().map(|h| h.0).collect();
        assert_eq!(lines.len(), 3);
        press(&mut v, KeyCode::Char('}'));
        assert_eq!(v.scroll, lines[1]);
        press(&mut v, KeyCode::Char('}'));
        // The last heading can't come to the top, since the document ends
        // before the view does.
        assert_eq!(v.scroll, v.max_scroll());
        press(&mut v, KeyCode::Char('{'));
        assert_eq!(v.scroll, lines[1]);
        press(&mut v, KeyCode::Char('{'));
        assert_eq!(v.scroll, 0);
        press(&mut v, KeyCode::Char('{'));
        assert_eq!(v.scroll, 0);
    }

    #[test]
    fn scrolls_sideways_only_as_far_as_the_widest_line() {
        let text = format!("Text.\n\n```\n{}\n```", "x".repeat(100));
        let mut v = viewer(&text);
        v.layout(42, 10);
        press(&mut v, KeyCode::Char('l'));
        assert_eq!(v.hscroll, 8);
        for _ in 0..20 {
            press(&mut v, KeyCode::Right);
        }
        // The code is indented by 4, and the view has 40 columns.
        assert_eq!(v.hscroll, 64);
        press(&mut v, KeyCode::Char('0'));
        assert_eq!(v.hscroll, 0);
    }

    #[test]
    fn new_settings_keep_the_place() {
        let text = format!(
            "{}\n\nThe one to keep.\n\n{}",
            paragraphs(10),
            paragraphs(10)
        );
        let mut v = viewer(&text);
        v.layout(80, 5);
        let keep = |v: &Viewer| {
            v.lines()
                .iter()
                .position(|l| l.to_string().contains("keep"))
                .unwrap()
        };
        v.scroll = keep(&v);
        let mut cfg = v.cfg.clone();
        cfg.terdown.text_width = 20;
        cfg.theme = "dracula".into();
        v.set_config(cfg);
        v.layout(80, 5);
        assert_eq!(v.scroll, keep(&v));
        assert!(v.lines().iter().all(|l| line_width(l) <= 20));
        assert_eq!(v.theme.id, "dracula");
    }

    fn typed(v: &mut Viewer, s: &str) {
        for c in s.chars() {
            press(v, KeyCode::Char(c));
        }
    }

    /// 40 paragraphs, with a needle in the 6th and the 31st.
    fn haystack() -> String {
        (0..40)
            .map(|i| match i {
                5 | 30 => format!("Paragraph {i} has a needle in it."),
                _ => format!("Paragraph {i} has some words in it."),
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    /// The line that the current match starts on.
    fn current_line(v: &Viewer) -> usize {
        let s = v.search.as_ref().unwrap();
        s.matches[s.current.unwrap()].start.line
    }

    #[test]
    fn searches_as_the_query_is_typed() {
        let mut v = viewer(&haystack());
        v.layout(80, 10);
        press(&mut v, KeyCode::Char('/'));
        typed(&mut v, "need");
        // The 6th paragraph is on line 10, which comes to the middle.
        assert_eq!(current_line(&v), 10);
        assert_eq!(v.scroll, 6);
        assert_eq!(v.count().as_deref(), Some("1/2"));
        typed(&mut v, "x");
        assert_eq!(v.scroll, 0, "with no matches, the view goes back");
        assert_eq!(v.count().as_deref(), Some("No matches"));
        press(&mut v, KeyCode::Backspace);
        press(&mut v, KeyCode::Enter);
        assert!(v.prompt.is_none());
        assert_eq!((v.scroll, v.message.as_ref()), (6, None));

        press(&mut v, KeyCode::Char('n'));
        assert_eq!(current_line(&v), 60);
        assert_eq!(v.count().as_deref(), Some("2/2"));
        press(&mut v, KeyCode::Char('n'));
        assert_eq!(current_line(&v), 10);
        assert_eq!(
            v.message.as_ref().map(|m| m.0.as_str()),
            Some("Hit the bottom, went on from the top")
        );
        press(&mut v, KeyCode::Char('N'));
        assert_eq!(current_line(&v), 60);
        assert!(v.message.as_ref().unwrap().0.starts_with("Hit the top"));

        // Scrolled away from the current match, `n` goes on from the
        // top of the screen.
        press(&mut v, KeyCode::Char('g'));
        assert_eq!(v.count().as_deref(), Some("2/2"));
        press(&mut v, KeyCode::Char('n'));
        assert_eq!(current_line(&v), 10);

        // Esc takes the marks away first, and then quits.
        press(&mut v, KeyCode::Esc);
        assert!(v.search.is_none() && !v.quit);
        assert_eq!(v.count(), None);
        press(&mut v, KeyCode::Esc);
        assert!(v.quit);
    }

    #[test]
    fn cancelling_brings_back_the_view_and_the_search() {
        let mut v = viewer(&haystack());
        v.layout(80, 10);
        press(&mut v, KeyCode::Char('/'));
        typed(&mut v, "needle");
        press(&mut v, KeyCode::Enter);
        press(&mut v, KeyCode::Char('G'));
        let bottom = v.scroll;
        press(&mut v, KeyCode::Char('/'));
        typed(&mut v, "paragraph 1 ");
        assert_eq!(v.scroll, 0);
        press(&mut v, KeyCode::Esc);
        assert_eq!(v.scroll, bottom);
        assert_eq!(v.search.as_ref().unwrap().query, "needle");
        assert!(!v.quit);
        // So does deleting past the start, and Ctrl+C.
        press(&mut v, KeyCode::Char('/'));
        typed(&mut v, "w");
        press(&mut v, KeyCode::Backspace);
        assert!(v.prompt.is_some());
        press(&mut v, KeyCode::Backspace);
        assert!(v.prompt.is_none());
        assert_eq!(v.search.as_ref().unwrap().query, "needle");
        // A new width while typing keeps the place to go back to.
        press(&mut v, KeyCode::Char('/'));
        typed(&mut v, "needle");
        v.layout(20, 10);
        press(&mut v, KeyCode::Esc);
        assert_eq!(v.lines()[v.scroll - 1].to_string(), "Paragraph 34 has");
        v.layout(80, 10);
        assert_eq!(v.scroll, bottom);
        press(&mut v, KeyCode::Char('/'));
        v.handle(&Event::Paste("some\nwords".into()));
        assert_eq!(v.search.as_ref().unwrap().query, "some words");
        v.handle(&Event::Key(KeyEvent::new(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
        )));
        assert!(v.prompt.is_none() && !v.quit);
        assert_eq!(v.search.as_ref().unwrap().query, "needle");
    }

    #[test]
    fn searches_up_and_again() {
        let mut v = viewer(&haystack());
        v.layout(80, 10);
        press(&mut v, KeyCode::Char('G'));
        press(&mut v, KeyCode::Char('?'));
        typed(&mut v, "needle");
        press(&mut v, KeyCode::Enter);
        assert_eq!(current_line(&v), 60);
        // `n` goes on up, and `N` down.
        press(&mut v, KeyCode::Char('n'));
        assert_eq!(current_line(&v), 10);
        assert_eq!(v.message, None);
        press(&mut v, KeyCode::Char('N'));
        assert_eq!(current_line(&v), 60);
        // `/` and Enter search down for the same thing.
        press(&mut v, KeyCode::Char('/'));
        press(&mut v, KeyCode::Enter);
        assert!(!v.search.as_ref().unwrap().back);
        assert_eq!(current_line(&v), 10);
        assert!(v.message.is_some(), "it went on from the top");
    }

    #[test]
    fn says_when_nothing_is_found() {
        let mut v = viewer(&haystack());
        v.layout(80, 10);
        press(&mut v, KeyCode::Char('n'));
        assert_eq!(
            v.message,
            Some(("Nothing to search for yet: type / first".into(), false))
        );
        press(&mut v, KeyCode::Char('/'));
        typed(&mut v, "Needle");
        press(&mut v, KeyCode::Enter);
        assert_eq!(v.message, Some(("Not found: Needle".into(), true)));
        assert_eq!(v.count(), None);
        press(&mut v, KeyCode::Char('n'));
        assert_eq!(v.message, Some(("Not found: Needle".into(), true)));
        // The file may come to have it.
        v.set_text(haystack().replace("a needle", "a Needle"));
        assert_eq!(v.count().as_deref(), Some("2 matches"));
        press(&mut v, KeyCode::Char('n'));
        assert_eq!(current_line(&v), 10);
    }

    #[test]
    fn the_current_match_stays_at_any_width() {
        let mut v = viewer(&haystack());
        v.layout(80, 10);
        press(&mut v, KeyCode::Char('/'));
        typed(&mut v, "a needle");
        press(&mut v, KeyCode::Enter);
        press(&mut v, KeyCode::Char('n'));
        v.layout(20, 10);
        let s = v.search.as_ref().unwrap();
        assert_eq!(s.current, Some(1));
        // The paragraph wraps between "a" and "needle".
        let m = s.matches[1];
        assert_eq!(v.lines()[m.start.line].to_string(), "Paragraph 30 has a");
        assert_eq!(m.end.line, m.start.line + 1);
        assert_eq!(
            v.marks(m.start.line..m.start.line + 2),
            [(m.start.line, 17..18, true), (m.end.line, 0..6, true)]
        );
        assert_eq!(v.marks(m.end.line..m.end.line + 1).len(), 1);
        assert!(v.marks(0..0).is_empty());
    }

    #[test]
    fn brings_matches_in_wide_code_into_view() {
        let code = format!("{}needle{}", "x".repeat(150), "x".repeat(150));
        let text = format!("Text.\n\n```\n{code}\n```\n\nA needle at the end.");
        let mut v = viewer(&text);
        v.layout(42, 10);
        press(&mut v, KeyCode::Char('/'));
        typed(&mut v, "needle");
        // The code is indented by 4, and the view has 40 columns, so the
        // match comes to their middle.
        assert_eq!(current_line(&v), 2);
        assert_eq!(v.hscroll, 4 + 150 - 17);
        press(&mut v, KeyCode::Enter);
        press(&mut v, KeyCode::Char('n'));
        assert_eq!(v.hscroll, 0);
    }

    /// A document in `docs/doc.md` with links at its top and bottom, and
    /// a heading near the end.
    fn linked() -> Viewer {
        let text = format!(
            "[One](one.md) and [two](#Part-Two).\n\n{}\n\n## Part two\n\n[Three](https://x.org)",
            paragraphs(20)
        );
        let mut v = viewer(&text);
        v.path = Some("docs/doc.md".into());
        v.layout(80, 10);
        v
    }

    fn file(path: &str, anchor: Option<&str>) -> Target {
        Target::File {
            path: path.into(),
            rooted: false,
            anchor: anchor.map(Into::into),
        }
    }

    #[test]
    fn tab_goes_through_the_links_and_enter_follows_them() {
        let mut v = linked();
        assert_eq!(v.links().len(), 3);
        press(&mut v, KeyCode::Tab);
        assert_eq!(v.link, Some(0));
        assert_eq!(v.link_on_screen().map(|l| l.dest.as_str()), Some("one.md"));
        press(&mut v, KeyCode::Tab);
        press(&mut v, KeyCode::BackTab);
        assert_eq!(v.link, Some(0));
        press(&mut v, KeyCode::Enter);
        assert_eq!(
            v.request.take(),
            Some(Request::Open(file("docs/one.md", None), How::Here))
        );
        assert_eq!(v.scroll, 0, "Enter followed the link instead of scrolling");

        // A heading in the document is right here, and going back comes
        // back to where the link was.
        press(&mut v, KeyCode::Tab);
        press(&mut v, KeyCode::Enter);
        assert_eq!(v.request, None);
        assert_eq!(v.scroll, v.max_scroll(), "the heading is too near the end");
        assert!(v.link_on_screen().is_none());
        // Enter scrolls again once the link is off screen.
        press(&mut v, KeyCode::Char('k'));
        press(&mut v, KeyCode::Enter);
        assert_eq!(v.scroll, v.max_scroll());
        press(&mut v, KeyCode::Backspace);
        assert_eq!((v.scroll, v.link), (0, Some(1)));
        press(&mut v, KeyCode::Backspace);
        assert_eq!(v.message, Some(("Nothing to go back to".into(), false)));

        // Past the last link, Tab goes on from the first, and says so.
        press(&mut v, KeyCode::Tab);
        assert_eq!(v.link, Some(2));
        assert_eq!(v.scroll, v.max_scroll(), "the link came into view");
        press(&mut v, KeyCode::Tab);
        assert_eq!((v.link, v.scroll), (Some(0), 0));
        assert!(v.message.as_ref().unwrap().0.starts_with("Hit the bottom"));
        // Off screen, the link doesn't count, and Tab starts from the top
        // of the screen, past the second link.
        press(&mut v, KeyCode::Char('d'));
        press(&mut v, KeyCode::Tab);
        assert_eq!(v.link, Some(2));
        // Esc lets go of it before it quits.
        press(&mut v, KeyCode::Esc);
        assert_eq!((v.link, v.quit), (None, false));
        press(&mut v, KeyCode::Esc);
        assert!(v.quit);

        let mut v = viewer("No links.");
        v.layout(80, 10);
        press(&mut v, KeyCode::Tab);
        assert_eq!(v.message, Some(("There are no links here".into(), false)));
    }

    #[test]
    fn links_to_headings_open_in_other_panes_too() {
        let mut v = linked();
        v.follow(1, How::Below);
        assert_eq!(
            v.request.take(),
            Some(Request::Open(
                file("docs/doc.md", Some("Part-Two")),
                How::Below
            ))
        );
        v.follow(2, How::Right);
        assert_eq!(
            v.request.take(),
            Some(Request::Open(
                Target::Url("https://x.org".into()),
                How::Right
            ))
        );
        // A link to this file is a link to its heading.
        let mut v = viewer("[a](./doc.md#nowhere) [b](../docs/doc.md)");
        v.path = Some("docs/doc.md".into());
        v.layout(80, 10);
        v.follow(0, How::Here);
        assert_eq!(
            v.message,
            Some(("There's no heading #nowhere".into(), true))
        );
        v.follow(1, How::Here);
        assert_eq!(v.request, None);
        assert_eq!(v.back.len(), 1);
    }

    #[test]
    fn shows_other_documents_and_comes_back() {
        let mut v = linked();
        v.scroll = 12;
        let other = format!(
            "# Other\n\n{}\n\n## Usage\n\n{}",
            paragraphs(5),
            paragraphs(10)
        );
        v.show(
            Some("docs/one.md".into()),
            "docs/one.md".into(),
            other.clone(),
            Some("usage".into()),
        );
        assert_eq!(v.name, "docs/one.md");
        assert_eq!(v.lines()[v.scroll].to_string(), "## Usage");
        // A new width while away keeps the place to come back to.
        v.layout(30, 10);
        press(&mut v, KeyCode::Char('/'));
        typed(&mut v, "words");
        press(&mut v, KeyCode::Enter);
        press(&mut v, KeyCode::Backspace);
        assert_eq!(v.path.as_deref(), Some(Path::new("docs/doc.md")));
        assert!(v.reload, "the file is read again, in case it changed");
        v.layout(80, 10);
        assert_eq!(v.scroll, 12);
        // The search goes on in the next document.
        assert!(!v.search.as_ref().unwrap().matches.is_empty());

        // A document can start at a heading.
        let mut v = viewer(&other);
        v.start_at("Usage".into());
        v.layout(80, 10);
        assert_eq!(v.lines()[v.scroll].to_string(), "## Usage");
    }

    fn mouse(v: &mut Viewer, kind: MouseEventKind, x: u16, y: u16, modifiers: KeyModifiers) {
        v.handle(&Event::Mouse(MouseEvent {
            kind,
            column: x,
            row: y,
            modifiers,
        }));
    }

    fn click(v: &mut Viewer, x: u16, y: u16, modifiers: KeyModifiers) {
        mouse(v, MouseEventKind::Down(MouseButton::Left), x, y, modifiers);
        mouse(v, MouseEventKind::Up(MouseButton::Left), x, y, modifiers);
    }

    #[test]
    fn clicks_follow_links() {
        let none = KeyModifiers::NONE;
        let mut v = linked();
        // The first line is "One (one.md) and two (#Part-Two).", after a
        // margin of a column.
        mouse(&mut v, MouseEventKind::Moved, 5, 0, none);
        assert_eq!((v.hover(), v.pointer()), (Some(0), "pointer"));
        mouse(&mut v, MouseEventKind::Moved, 15, 0, none);
        assert_eq!((v.hover(), v.pointer()), (None, "text"));
        mouse(&mut v, MouseEventKind::Moved, 5, 10, none);
        assert_eq!((v.hover(), v.pointer()), (None, "default"));
        click(&mut v, 5, 0, none);
        assert_eq!(
            v.request.take(),
            Some(Request::Open(file("docs/one.md", None), How::Here))
        );
        // In Rex, Ctrl opens a pane to the right, and with Shift below.
        click(&mut v, 1, 0, KeyModifiers::CONTROL);
        assert_eq!(
            v.request.take(),
            Some(Request::Open(file("docs/one.md", None), How::Right))
        );
        click(&mut v, 20, 0, KeyModifiers::CONTROL | KeyModifiers::SHIFT);
        assert_eq!(
            v.request.take(),
            Some(Request::Open(
                file("docs/doc.md", Some("Part-Two")),
                How::Below
            ))
        );
        // Letting go somewhere else, or clicking off a link, follows
        // nothing.
        mouse(&mut v, MouseEventKind::Down(MouseButton::Left), 5, 0, none);
        mouse(&mut v, MouseEventKind::Up(MouseButton::Left), 15, 0, none);
        click(&mut v, 15, 0, KeyModifiers::CONTROL);
        click(&mut v, 5, 3, none);
        assert_eq!(v.request, None);
        assert!(v.clipboard.is_none());
        // Neither does a click while a search is typed.
        press(&mut v, KeyCode::Char('/'));
        click(&mut v, 5, 0, none);
        assert_eq!(v.request, None);
        press(&mut v, KeyCode::Esc);

        // A click on a heading's link goes there, and the wheel scrolls.
        click(&mut v, 20, 0, none);
        assert_eq!(v.scroll, v.max_scroll());
        mouse(&mut v, MouseEventKind::ScrollUp, 5, 5, none);
        assert_eq!(v.scroll, v.max_scroll() - 1);
        mouse(&mut v, MouseEventKind::ScrollDown, 5, 5, none);
        assert_eq!(v.scroll, v.max_scroll());
    }

    #[test]
    fn dragging_selects_text_to_copy() {
        let none = KeyModifiers::NONE;
        let left = MouseButton::Left;
        let mut v = linked();
        // Lines 2 and 4 are paragraphs, with a blank line between them.
        mouse(&mut v, MouseEventKind::Down(left), 1, 2, none);
        mouse(&mut v, MouseEventKind::Drag(left), 15, 2, none);
        assert_eq!(v.selected(0..10), [(2, 0..15)]);
        mouse(&mut v, MouseEventKind::Drag(left), 5, 4, none);
        mouse(&mut v, MouseEventKind::Up(left), 5, 4, none);
        assert_eq!(
            v.clipboard.take().as_deref(),
            Some("Paragraph 0 has some words in it.\n\nParag")
        );
        assert_eq!(v.message, Some(("Copied to the clipboard".into(), false)));
        assert_eq!(v.selected(0..10), [(2, 0..33), (4, 0..5)]);
        // The selection stays until a key or the next click.
        press(&mut v, KeyCode::Char('j'));
        assert!(v.selection.is_none());

        // Dragging onto the bar scrolls down, and onto the top line up.
        press(&mut v, KeyCode::Char('g'));
        mouse(&mut v, MouseEventKind::Down(left), 1, 4, none);
        for _ in 0..3 {
            mouse(&mut v, MouseEventKind::Drag(left), 1, 10, none);
        }
        assert_eq!(v.scroll, 3);
        mouse(&mut v, MouseEventKind::Up(left), 1, 10, none);
        let copied = v.clipboard.take().unwrap();
        assert!(copied.starts_with("Paragraph 1 has"), "{copied:?}");
        assert!(
            copied.ends_with("Paragraph 4 has some words in it.\n\nP"),
            "{copied:?}"
        );
        mouse(&mut v, MouseEventKind::Down(left), 1, 4, none);
        mouse(&mut v, MouseEventKind::Drag(left), 1, 0, none);
        assert_eq!(v.scroll, 2);
        mouse(&mut v, MouseEventKind::Up(left), 1, 0, none);
        assert!(v.clipboard.take().is_some());
        // A drag that comes back to where it started copies nothing.
        mouse(&mut v, MouseEventKind::Down(left), 1, 4, none);
        mouse(&mut v, MouseEventKind::Drag(left), 5, 4, none);
        mouse(&mut v, MouseEventKind::Drag(left), 1, 4, none);
        mouse(&mut v, MouseEventKind::Up(left), 1, 4, none);
        assert!(v.clipboard.is_none() && v.selection.is_none());
    }

    #[test]
    fn new_text_keeps_the_scroll() {
        let mut v = viewer(&paragraphs(20));
        v.layout(80, 10);
        v.scroll = 12;
        v.set_text(paragraphs(21));
        assert_eq!(v.scroll, 12);
        v.set_text(paragraphs(2));
        assert_eq!(v.scroll, 0);
        assert_eq!(v.lines().len(), 3);
    }
}
