//! Drawing tess: the lines on screen, and a bar under them.

use std::ops::Range;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};

use super::{MARGIN, Viewer};
use crate::ui::text::{self, put, truncate, width};
use crate::util::one_line;

pub fn draw(v: &mut Viewer, f: &mut Frame) {
    let area = f.area();
    let rows = area.height.saturating_sub(1);
    v.layout(area.width, rows);
    let buf = f.buffer_mut();
    let t = &v.theme;
    buf.set_style(area, Style::default().bg(t.bg).fg(t.fg));
    let gutter = v.gutter();
    let x = area.x + v.text_x();
    let room = v.room();
    let syntax = t.syntax_colors(v.cfg.rainbow_identifiers);
    let tab = v.text().tab();
    for (y, i) in (area.y..).zip(v.shown()) {
        if gutter > 0 {
            let digits = usize::from(gutter - 1);
            let number = format!("{:>digits$}", i + 1);
            put(
                buf,
                area.x + MARGIN,
                y,
                &number,
                gutter,
                Style::default().fg(t.dim),
            );
        }
        let line = v.text().line(i);
        let colors: Vec<(Range<usize>, Option<Color>)> = v
            .tokens(i)
            .into_iter()
            .map(|(r, kind)| {
                let color = syntax.color(kind, &line[r.clone()]);
                (r, color)
            })
            .collect();
        // What the search found keeps the colors of the text. The match
        // the search is at is drawn in reverse, as less draws them all,
        // which stands out from the others and keeps the text as
        // readable as it was.
        let marks = v.marks(i);
        let selected = v.selected(i);
        let (mut c, mut m) = (0, 0);
        text::draw(buf, x, y, line, v.hscroll, room, tab, |cell| {
            let mut style = Style::default();
            while colors.get(c).is_some_and(|(r, _)| r.end <= cell.byte) {
                c += 1;
            }
            if let Some((r, Some(color))) = colors.get(c)
                && r.start <= cell.byte
            {
                style = style.fg(*color);
            }
            while marks.get(m).is_some_and(|(r, _)| r.end <= cell.byte) {
                m += 1;
            }
            if let Some((r, current)) = marks.get(m)
                && r.start <= cell.byte
            {
                style = if *current {
                    style.add_modifier(Modifier::REVERSED)
                } else {
                    style.bg(t.find)
                };
            }
            if selected
                .as_ref()
                .is_some_and(|s| cell.col < s.end && cell.col + cell.width > s.start)
            {
                style = style.bg(t.sel);
            }
            style
        });
    }
    if area.height > 0 {
        bar(v, f, Rect::new(area.x, area.bottom() - 1, area.width, 1));
    }
}

/// The bar: the text's name, a message or the search being typed, and on
/// the right a count being typed, the language and where the view is.
fn bar(v: &mut Viewer, f: &mut Frame, a: Rect) {
    let buf = f.buffer_mut();
    let t = &v.theme;
    buf.set_style(a, Style::default().bg(t.bar).fg(t.dim));
    let mut at = a.right().saturating_sub(MARGIN);
    let mut right = |text: &str, style: Style| {
        let w = width(text, 1) as u16;
        at = at.saturating_sub(w);
        put(buf, at, a.y, text, w, style);
        at = at.saturating_sub(2);
    };
    right(&v.position(), Style::default());
    if let Some(lang) = v.lang {
        right(lang.name(), Style::default());
    }
    if v.prompt.as_ref().is_some_and(|p| p.missing) {
        right("No matches", Style::default().fg(t.error));
    }
    if let Some(n) = v.count {
        right(&n.to_string(), Style::default().fg(t.fg));
    }
    let max = at.saturating_sub(a.x + MARGIN);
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
    let (text, fg) = match &v.message {
        Some((text, true)) => (text, t.error),
        Some((text, false)) => (text, t.fg),
        None => (&v.name, t.fg),
    };
    let text = truncate(&one_line(text, 1000), usize::from(max));
    put(buf, x, a.y, &text, max, Style::default().fg(fg));
}

#[cfg(test)]
mod tests {
    use crossterm::event::{Event, KeyCode, KeyEvent};
    use ratatui::Terminal;
    use ratatui::backend::{Backend as _, TestBackend};
    use ratatui::buffer::Buffer;

    use super::*;
    use crate::config::Config;
    use crate::highlight::{Kind, Language};

    fn viewer(text: &str) -> Viewer {
        let mut v = Viewer::new("src/a.rs".into(), Config::default());
        v.push(text.as_bytes());
        v.end();
        v
    }

    fn frame(v: &mut Viewer, w: u16, h: u16) -> Buffer {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| draw(v, f)).unwrap();
        term.backend().buffer().clone()
    }

    fn rows(buf: &Buffer) -> Vec<String> {
        let a = buf.area;
        (0..a.height)
            .map(|y| (0..a.width).map(|x| buf[(x, y)].symbol()).collect())
            .collect()
    }

    fn keys(v: &mut Viewer, keys: &str) {
        for c in keys.chars() {
            v.handle(&Event::Key(KeyEvent::from(KeyCode::Char(c))));
        }
    }

    #[test]
    fn draws_the_lines_and_the_bar() {
        let text = "fn main() {\n\tprintln!(\"a long line that goes on\");\n}\n";
        let mut v = viewer(text);
        v.lang = Some(Language::Rust);
        assert!(v.lex().is_none());
        let buf = frame(&mut v, 24, 4);
        insta::assert_debug_snapshot!(rows(&buf), @r#"
        [
            " fn main() {            ",
            "     println!(\"a long l ",
            " }                      ",
            " src/a.rs     Rust  All ",
        ]
        "#);
        // The keyword and the string get their colors.
        let syntax = v.theme.syntax_colors(false);
        assert_eq!(Some(buf[(1, 0)].fg), syntax.color(Kind::Keyword, "fn"));
        assert_eq!(Some(buf[(15, 1)].fg), syntax.color(Kind::String, "\""));
        // Sideways, with line numbers, and a count being typed.
        keys(&mut v, "l#2");
        insta::assert_debug_snapshot!(rows(&frame(&mut v, 24, 4)), @r#"
        [
            " 1 ) {                  ",
            " 2 tln!(\"a long line th ",
            " 3                      ",
            " src/a.rs  2  Rust  All ",
        ]
        "#);
        assert_eq!(v.title().as_deref(), Some("tess: a.rs"));
    }

    #[test]
    fn draws_the_search_and_the_selection() {
        let mut v = viewer("Find the word, and the word again.\nWord.\n");
        let mut term = Terminal::new(TestBackend::new(24, 4)).unwrap();
        term.draw(|f| draw(&mut v, f)).unwrap();
        keys(&mut v, "/word");
        term.draw(|f| draw(&mut v, f)).unwrap();
        let buf = term.backend().buffer().clone();
        assert_eq!(
            rows(&buf),
            [
                " Find the word, and the ",
                " Word.                  ",
                "                        ",
                " /word              All ",
            ]
        );
        let cursor = term.backend_mut().get_cursor_position().unwrap();
        assert_eq!((cursor.x, cursor.y), (6, 3));
        let theme = &v.theme;
        let reversed = |x: u16, y: u16| buf[(x, y)].modifier.contains(Modifier::REVERSED);
        let found = |x: u16, y: u16| buf[(x, y)].bg == theme.find;
        // The first match is the current one.
        assert!((10..14).all(|x| reversed(x, 0)));
        assert!(!reversed(9, 0) && !reversed(14, 0));
        assert!((1..5).all(|x| found(x, 1) && !reversed(x, 1)));
        assert!(!found(5, 1) && !found(0, 1));

        keys(&mut v, "x");
        let s = rows(&frame(&mut v, 30, 4));
        assert_eq!(s[3], " /wordx       No matches  All ");

        v.handle(&Event::Key(KeyEvent::from(KeyCode::Esc)));
        v.selection = Some(crate::tess::select::Selection {
            anchor: crate::tess::select::Place { line: 0, col: 2 },
            head: crate::tess::select::Place { line: 1, col: 1 },
        });
        let buf = frame(&mut v, 24, 4);
        let theme = &v.theme;
        assert!((3..23).all(|x| buf[(x, 0)].bg == theme.sel));
        assert!((1..3).all(|x| buf[(x, 1)].bg == theme.sel));
        assert!(buf[(2, 0)].bg != theme.sel && buf[(3, 1)].bg != theme.sel);
    }
}
