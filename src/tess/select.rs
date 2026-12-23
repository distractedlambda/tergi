//! Text selected with the mouse.
//!
//! tess takes the mouse, for its wheel, so the terminal can't select
//! text in it. It selects text itself instead, as terdown does, as the
//! mouse drags, and copies it when the button comes up.

use super::text::Text;
use crate::ui::select::Selection;
use crate::ui::text::cells;

/// The text that `selection` covers in `text`. The lines in it are whole,
/// but for the first and the last, and each but the last ends with a
/// newline. A cell that's partly in it, such as a tab's, is in it.
pub fn text(selection: &Selection, text: &Text) -> String {
    let mut out = String::new();
    let lines = selection.lines();
    for line in lines.start..lines.end.min(text.len()) {
        if line > lines.start {
            out.push('\n');
        }
        let Some(cols) = selection.cols(line, 0, usize::MAX) else {
            continue;
        };
        for c in cells(text.line(line), text.tab()).take_while(|c| c.col < cols.end) {
            if c.col + c.width > cols.start {
                out.push_str(c.text);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::select::Place;

    fn select(t: &Text, from: (usize, usize), to: (usize, usize)) -> String {
        let place = |(line, col)| Place { line, col };
        let selection = Selection {
            anchor: place(from),
            head: place(to),
        };
        text(&selection, t)
    }

    #[test]
    fn copies_the_text_between_its_ends() {
        let t = Text::whole(b"fn main() {\n\tlet x = 1;  \n}\n", 4);
        // Both ends are in it, either way it was dragged.
        assert_eq!(select(&t, (0, 3), (0, 6)), "main");
        assert_eq!(select(&t, (0, 6), (0, 3)), "main");
        // Lines between the ends are whole, tabs and blanks too.
        assert_eq!(select(&t, (0, 10), (2, 0)), "{\n\tlet x = 1;  \n}");
        // A tab is in it from any of its columns.
        assert_eq!(select(&t, (1, 2), (1, 6)), "\tlet");
        // Past the end of a line, or of the text, is its end.
        assert_eq!(select(&t, (1, 14), (9, 40)), "  \n}");
        assert_eq!(select(&t, (0, 40), (0, 50)), "");
        assert_eq!(select(&Text::default(), (0, 0), (1, 1)), "");
        // A wide letter is in it from either of its columns.
        assert_eq!(
            select(&Text::whole("日本語".as_bytes(), 4), (0, 3), (0, 3)),
            "本"
        );
    }
}
