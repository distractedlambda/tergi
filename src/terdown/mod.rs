//! terdown: a reader for Markdown documents.
//!
//! It draws a document the way tergi draws commit messages
//! (`ui::markdown::document`), wrapped to the terminal, and scrolls it
//! with less's and vim's keys. It reads the file again when it changes.
//! `design/terdown.md` explains how it works.

pub mod draw;
pub mod run;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::config::Config;
use crate::theme::{TerminalColors, Theme};
use crate::ui::markdown::{self, Rendered};
use crate::ui::text::line_width;

/// The blank columns on each side of the document.
pub const MARGIN: u16 = 1;

/// How far the sideways keys scroll, as in tergi.
const SIDEWAYS: usize = 8;

/// The document on screen, and where the reader is in it.
pub struct Viewer {
    /// What the document is called in the bar: the path it was opened
    /// with, or "standard input".
    pub name: String,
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
        }
    }

    /// The drawn lines, as `layout` last drew them.
    pub fn lines(&self) -> &[ratatui::text::Line<'static>] {
        &self.doc.lines
    }

    /// The lines that headings start on, and their levels.
    pub fn headings(&self) -> &[(usize, u8)] {
        &self.doc.headings
    }

    /// Show new text for the document, from the same place on, as near
    /// as the lines allow. The edit is most likely where the reader is.
    pub fn set_text(&mut self, text: String) {
        if text == self.text {
            return;
        }
        self.text = text;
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
            let anchor = self.anchor();
            self.render(w);
            if let Some((block, k)) = anchor {
                self.scroll = self.line_in_block(block, k);
            }
        }
        self.clamp();
    }

    fn render(&mut self, width: usize) {
        self.doc = markdown::document(&self.text, width, &self.theme, self.cfg.rainbow_identifiers);
        self.widest = self.doc.lines.iter().map(line_width).max().unwrap_or(0);
        self.wrapped = Some(width);
    }

    /// Where the top line is in the text: the start of its block, and how
    /// many lines into it.
    fn anchor(&self) -> Option<(usize, usize)> {
        let block = *self.doc.blocks.get(self.scroll)?;
        let before = self.doc.blocks[..self.scroll]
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

    fn max_hscroll(&self) -> usize {
        let room = usize::from(self.view.0.saturating_sub(2 * MARGIN));
        self.widest.saturating_sub(room)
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
        if let Event::Key(k) = e
            && k.kind != KeyEventKind::Release
        {
            self.key(*k);
        }
    }

    fn key(&mut self, k: KeyEvent) {
        self.message = None;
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
                KeyCode::Home => self.scroll = 0,
                KeyCode::End => self.scroll = self.max_scroll(),
                _ => {}
            }
            return;
        }
        match k.code {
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
