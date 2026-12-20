//! Drawing termark: the document, and a bar under it.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;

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
    if area.height > 0 {
        bar(v, f, Rect::new(area.x, area.bottom() - 1, area.width, 1));
    }
}

/// The bar: the document's name, or a message, and where the view is.
fn bar(v: &Viewer, f: &mut Frame, a: Rect) {
    let t = &v.theme;
    let buf = f.buffer_mut();
    buf.set_style(a, Style::default().bg(t.bar).fg(t.dim));
    let position = v.position();
    let right = width(&position, 1) as u16 + MARGIN;
    let at = a.right().saturating_sub(right);
    put(buf, at, a.y, &position, right, Style::default());
    let max = at.saturating_sub(a.x + 2 * MARGIN);
    let x = a.x + MARGIN;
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
        assert_eq!(v.title().as_deref(), Some("termark: a.md"));
    }
}
