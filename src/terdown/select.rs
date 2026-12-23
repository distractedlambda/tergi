//! Text selected with the mouse.
//!
//! terdown takes the mouse, to follow the links that are clicked, so the
//! terminal can't select text in it. It selects text itself instead, as
//! the mouse drags, and copies it when the button comes up. Like search,
//! it goes by the drawn lines: quote bars, list markers, heading marks
//! and the indent of code are left out, and lines that wrapped are
//! joined again.

use crate::ui::markdown::{Rendered, Wrapped};
use crate::ui::select::Selection;
use crate::ui::text::cells;

/// The tab width to measure drawn lines with, as in `search`.
const TAB: usize = 4;

/// The text that `selection` covers in `doc`, the document as drawn.
/// Lines that wrapped are joined again, with a space where the wrap took
/// the place of one, and others end with a newline, after which blanks at
/// their ends are dropped.
pub fn text(selection: &Selection, doc: &Rendered) -> String {
    let mut out = String::new();
    let mut line_text = String::new();
    let lines = selection.lines();
    for line in lines.clone() {
        let Some(drawn) = doc.lines.get(line) else {
            break;
        };
        if line > lines.start {
            match doc.wrapped.get(line).copied().unwrap_or_default() {
                Wrapped::No => {
                    out.truncate(out.trim_end_matches(' ').len());
                    out.push('\n');
                }
                Wrapped::AtSpace => out.push(' '),
                Wrapped::InWord => {}
            }
        }
        line_text.clear();
        line_text.extend(drawn.spans.iter().map(|s| s.content.as_ref()));
        let prefix = doc.prefixes.get(line).copied().unwrap_or(0);
        let Some(cols) = selection.cols(line, prefix, usize::MAX) else {
            continue;
        };
        for c in cells(&line_text, TAB) {
            if c.col + c.width > cols.start && c.col < cols.end {
                out.push_str(c.text);
            }
        }
    }
    out.truncate(out.trim_end().len());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Theme;
    use crate::ui::markdown::document;
    use crate::ui::select::Place;

    fn select(doc: &Rendered, from: (usize, usize), to: (usize, usize)) -> String {
        let place = |(line, col)| Place { line, col };
        let selection = Selection {
            anchor: place(from),
            head: place(to),
        };
        text(&selection, doc)
    }

    #[test]
    fn copies_text_as_it_reads() {
        let md = "Some words that wrap here.\n\n- An item\n- Next\n\n```\nlet x = 1;  \n```";
        let d = document(md, 16, &Theme::default(), false);
        let lines: Vec<String> = d.lines.iter().map(ToString::to_string).collect();
        assert_eq!(
            lines,
            [
                "Some words that",
                "wrap here.",
                "",
                "• An item",
                "• Next",
                "",
                "    let x = 1;  ",
            ]
        );
        // Both ends are in it, either way it was dragged, and a wrap is
        // a space again.
        assert_eq!(select(&d, (0, 5), (1, 3)), "words that wrap");
        assert_eq!(select(&d, (1, 3), (0, 5)), "words that wrap");
        // Markers and the indent of code are left out, even when the
        // drag starts on them, and so are blanks at the ends of lines.
        assert_eq!(
            select(&d, (1, 0), (6, 40)),
            "wrap here.\n\nAn item\nNext\n\nlet x = 1;"
        );
        assert_eq!(select(&d, (3, 0), (3, 2)), "A");
        assert_eq!(select(&d, (3, 0), (3, 0)), "");
        // Past the end of the document is its end.
        assert_eq!(select(&d, (6, 4), (60, 0)), "let x = 1;");
    }

    #[test]
    fn a_wide_letter_is_in_it_from_either_of_its_columns() {
        let d = document("日本語", 0, &Theme::default(), false);
        assert_eq!(select(&d, (0, 3), (0, 3)), "本");
    }
}
