//! Drawing terdown: the document, and a bar under it.

use std::ops::Range;

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use super::{MARGIN, Viewer};
use crate::ui::text::{put, put_line, truncate, width};
use crate::util::one_line;

pub fn draw(v: &mut Viewer, f: &mut Frame) {
    let area = f.area();
    let rows = area.height.saturating_sub(1);
    v.layout(area.width, rows);
    let buf = f.buffer_mut();
    let t = &v.theme;
    buf.set_style(area, Style::default().bg(t.bg).fg(t.fg));
    let x = area.x + MARGIN;
    let cols = area.width.saturating_sub(2 * MARGIN);
    for (i, line) in v
        .lines()
        .iter()
        .skip(v.scroll)
        .take(usize::from(rows))
        .enumerate()
    {
        // `i` is below `rows`, so it fits.
        let y = area.y + i as u16;
        put_line(buf, x, y, line, v.hscroll, cols);
    }
    // Mark what the search found, keeping the colors of the text. The
    // match the search is at is drawn in reverse, as less draws them all,
    // which stands out from the others and keeps the text as readable
    // as it was. So is the link that Tab went to.
    let shown = v.scroll..v.scroll + usize::from(rows);
    let view = Rect::new(x, area.y, cols, rows);
    let reversed = Style::default().add_modifier(Modifier::REVERSED);
    for (line, range, current) in v.marks(shown.clone()) {
        let style = if current {
            reversed
        } else {
            Style::default().bg(t.find)
        };
        paint(buf, view, v, line, range, style);
    }
    // The link under the mouse lights up, as tergi lights up what can be
    // clicked.
    if let Some(l) = v.hover().and_then(|i| v.links().get(i)) {
        for (line, range) in &l.spans {
            paint(
                buf,
                view,
                v,
                *line,
                range.clone(),
                Style::default().bg(t.hover),
            );
        }
    }
    if let Some(l) = v.link.and_then(|i| v.links().get(i)) {
        for (line, range) in &l.spans {
            paint(buf, view, v, *line, range.clone(), reversed);
        }
    }
    for (line, range) in v.selected(shown) {
        paint(buf, view, v, line, range, Style::default().bg(t.sel));
    }
    if area.height > 0 {
        bar(v, f, Rect::new(area.x, area.bottom() - 1, area.width, 1));
    }
}

/// Give the columns `range` of document line `line` a style, where
/// they're on screen in `view`, which shows the document from
/// `Viewer::scroll` and `Viewer::hscroll`.
fn paint(buf: &mut Buffer, view: Rect, v: &Viewer, line: usize, range: Range<usize>, style: Style) {
    let Some(y) = line
        .checked_sub(v.scroll)
        .filter(|&y| y < usize::from(view.height))
    else {
        return;
    };
    let from = range.start.max(v.hscroll) - v.hscroll;
    let to = range
        .end
        .min(v.hscroll + usize::from(view.width))
        .saturating_sub(v.hscroll);
    if from < to {
        // These are on screen, so they fit.
        let r = Rect::new(
            view.x + from as u16,
            view.y + y as u16,
            (to - from) as u16,
            1,
        );
        buf.set_style(r, style);
    }
}

/// The bar: the document's name, a message or the search being typed,
/// how many matches the search found, and where the view is.
fn bar(v: &mut Viewer, f: &mut Frame, a: Rect) {
    let buf = f.buffer_mut();
    let t = &v.theme;
    buf.set_style(a, Style::default().bg(t.bar).fg(t.dim));
    let position = v.position();
    let right = width(&position, 1) as u16 + MARGIN;
    let mut at = a.right().saturating_sub(right);
    put(buf, at, a.y, &position, right, Style::default());
    if let Some(count) = v.count() {
        let found = v.search.as_ref().is_some_and(|s| !s.matches.is_empty());
        let w = width(&count, 1) as u16 + 2;
        at = at.saturating_sub(w);
        let fg = if found { t.fg } else { t.error };
        put(buf, at, a.y, &count, w, Style::default().fg(fg));
    }
    let max = at.saturating_sub(a.x + 2 * MARGIN);
    let x = a.x + MARGIN;
    if let Some(p) = &mut v.prompt {
        let style = Style::default().bg(t.bar).fg(t.fg);
        put(buf, x, a.y, if p.back { "?" } else { "/" }, max, style);
        let field = Rect::new(x + 1, a.y, max.saturating_sub(1), 1);
        let dim = style.fg(t.dim);
        let cursor = p.field.render(buf, field, style, dim, None, dim);
        f.set_cursor_position(cursor);
        return;
    }
    // The address of the link under the mouse, or else the one that Tab
    // went to, as a browser shows it.
    let link = v
        .hover()
        .and_then(|i| v.links().get(i))
        .or_else(|| v.link_on_screen());
    let (text, fg) = match (&v.message, link) {
        (Some((text, true)), _) => (text, t.error),
        (Some((text, false)), _) => (text, t.fg),
        (None, Some(l)) => (&l.dest, t.fg),
        (None, None) => (&v.name, t.fg),
    };
    let text = truncate(&one_line(text, 1000), usize::from(max));
    put(buf, x, a.y, &text, max, Style::default().fg(fg));
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;
    use crate::config::Config;

    fn screen(v: &mut Viewer, w: u16, h: u16) -> Vec<String> {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| draw(v, f)).unwrap();
        let buf = term.backend().buffer();
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect()
    }

    #[test]
    fn draws_the_search() {
        use crossterm::event::{Event, KeyCode, KeyEvent};
        use ratatui::backend::Backend as _;

        let text = "Find the word, and the word again.\n\nWord.";
        let mut v = Viewer::new("a.md".into(), text.into(), Config::default());
        let mut term = Terminal::new(TestBackend::new(24, 5)).unwrap();
        term.draw(|f| draw(&mut v, f)).unwrap();
        for c in "/word".chars() {
            v.handle(&Event::Key(KeyEvent::from(KeyCode::Char(c))));
        }
        term.draw(|f| draw(&mut v, f)).unwrap();
        let buf = term.backend().buffer().clone();
        let rows: Vec<String> = (0..5)
            .map(|y| (0..24).map(|x| buf[(x, y)].symbol()).collect())
            .collect();
        assert_eq!(
            rows,
            [
                " Find the word, and the ",
                " word again.            ",
                "                        ",
                " Word.                  ",
                " /word         1/3  All ",
            ]
        );
        let cursor = term.backend_mut().get_cursor_position().unwrap();
        assert_eq!((cursor.x, cursor.y), (6, 4));
        let theme = &v.theme;
        let reversed = |x: u16, y: u16| buf[(x, y)].modifier.contains(Modifier::REVERSED);
        let found = |x: u16, y: u16| buf[(x, y)].bg == theme.find;
        // The first match is the current one.
        assert!((10..14).all(|x| reversed(x, 0)));
        assert!(!reversed(9, 0) && !reversed(14, 0));
        assert!((1..5).all(|x| found(x, 1) && !reversed(x, 1)));
        assert!((1..5).all(|x| found(x, 3)));
        assert!(!found(5, 1) && !found(0, 3));
        // The text keeps its colors.
        assert_eq!(buf[(10, 0)].fg, buf[(9, 0)].fg);

        v.handle(&Event::Key(KeyEvent::from(KeyCode::Enter)));
        let s = screen(&mut v, 24, 5);
        assert_eq!(s[4], " a.md          1/3  All ");
    }

    #[test]
    fn draws_the_link_tab_went_to() {
        use crossterm::event::{Event, KeyCode, KeyEvent};

        let text = "Read [the guide](docs/guide.md) first.";
        let mut v = Viewer::new("a.md".into(), text.into(), Config::default());
        screen(&mut v, 30, 3);
        v.handle(&Event::Key(KeyEvent::from(KeyCode::Tab)));
        let mut term = Terminal::new(TestBackend::new(30, 3)).unwrap();
        term.draw(|f| draw(&mut v, f)).unwrap();
        let buf = term.backend().buffer();
        let rows: Vec<String> = (0..3)
            .map(|y| (0..30).map(|x| buf[(x, y)].symbol()).collect())
            .collect();
        // The bar shows where it goes.
        assert_eq!(
            rows,
            [
                " Read the guide               ",
                " (docs/guide.md) first.       ",
                " docs/guide.md            All ",
            ]
        );
        let reversed = |x: u16, y: u16| buf[(x, y)].modifier.contains(Modifier::REVERSED);
        assert!((6..15).all(|x| reversed(x, 0)));
        assert!((1..16).all(|x| reversed(x, 1)));
        assert!(!reversed(5, 0) && !reversed(15, 0) && !reversed(16, 1));
    }

    #[test]
    fn draws_the_selection_and_the_link_under_the_mouse() {
        use crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

        let mouse = |v: &mut Viewer, kind, column, row| {
            v.handle(&Event::Mouse(MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            }));
        };
        let text = "Some text, and [a link](b.md).";
        let mut v = Viewer::new("a.md".into(), text.into(), Config::default());
        screen(&mut v, 40, 2);
        let left = MouseButton::Left;
        mouse(&mut v, MouseEventKind::Down(left), 1, 0);
        mouse(&mut v, MouseEventKind::Drag(left), 4, 0);
        mouse(&mut v, MouseEventKind::Moved, 17, 0);
        let mut term = Terminal::new(TestBackend::new(40, 2)).unwrap();
        term.draw(|f| draw(&mut v, f)).unwrap();
        let buf = term.backend().buffer();
        let theme = &v.theme;
        assert!((1..5).all(|x| buf[(x, 0)].bg == theme.sel));
        assert_ne!(buf[(5, 0)].bg, theme.sel);
        // The link and its address light up, and the bar shows where it
        // goes.
        assert!((16..29).all(|x| buf[(x, 0)].bg == theme.hover));
        assert_ne!(buf[(29, 0)].bg, theme.hover);
        let bar: String = (0..40).map(|x| buf[(x, 1)].symbol()).collect();
        assert_eq!(bar, " b.md                               All ");
    }

    #[test]
    fn draws_the_document_and_the_bar() {
        let text = "# Title\n\nA paragraph that wraps.\n\n```\nwide code line\n```\n";
        let mut v = Viewer::new("docs/a.md".into(), text.into(), Config::default());
        insta::assert_debug_snapshot!(screen(&mut v, 20, 6), @r#"
        [
            " # Title            ",
            "                    ",
            " A paragraph that   ",
            " wraps.             ",
            "                    ",
            " docs/a.md      Top ",
        ]
        "#);
        // The view can't scroll past the end, or sideways when every
        // line fits.
        v.scroll = 3;
        v.hscroll = 2;
        v.message = Some(("Something went wrong".into(), true));
        insta::assert_debug_snapshot!(screen(&mut v, 20, 6), @r#"
        [
            "                    ",
            " A paragraph that   ",
            " wraps.             ",
            "                    ",
            "     wide code line ",
            " Something wen… Bot ",
        ]
        "#);
        assert_eq!((v.scroll, v.hscroll), (1, 0));
        // Narrower, the code scrolls sideways.
        v.hscroll = 2;
        let s = screen(&mut v, 16, 6);
        assert_eq!(s[4], "   wide code li ");
        assert_eq!(v.hscroll, 2);
        assert_eq!(v.title().as_deref(), Some("terdown: a.md"));
    }
}
