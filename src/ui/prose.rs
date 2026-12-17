//! The text of dialogs, with the names in it marked.
//!
//! Dialogs name the branches, commits, files and other things they act
//! on. Those names are drawn in the color of code in commit messages
//! (`Theme::code`), so they stand out from the words around them. The
//! code that builds a dialog marks each name as it puts it in, so names
//! are never parsed back out of the text. They can have any character
//! in them. Colors are chosen when the text is drawn, so a dialog that
//! is open when the theme changes gets the new ones.

use std::fmt;
use std::ops::Range;

use crate::ui::text::width;

/// Text in which some parts are names. It reads as plain text through
/// `as_str` and `Display`. Build it with `prose!`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Prose {
    text: String,
    /// The byte ranges of the names in `text`, in order. They don't
    /// overlap, and none is empty.
    names: Vec<Range<usize>>,
}

/// A name to put in `Prose`, such as a branch, a commit id or a path.
pub struct Name<T>(pub T);

/// Build `Prose` from parts, in order. A part is anything that turns into
/// `Prose`: a `&str` or a `String` is plain text, `Name(x)` is a name, and
/// `Prose` keeps the names it has.
///
/// ```ignore
/// prose!["This deletes ", Name(branch), " on ", Name(remote), " for everyone."]
/// ```
macro_rules! prose {
    ($($part:expr),+ $(,)?) => {{
        let mut p = $crate::ui::prose::Prose::default();
        $(p.push($part);)+
        p
    }};
}
pub(crate) use prose;

impl Prose {
    /// The text, without the marks.
    pub fn as_str(&self) -> &str {
        &self.text
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Add plain text, a name or more prose at the end.
    pub fn push(&mut self, part: impl Into<Prose>) {
        let part = part.into();
        let at = self.text.len();
        self.text.push_str(&part.text);
        self.names
            .extend(part.names.into_iter().map(|r| r.start + at..r.end + at));
    }

    /// The parts with `sep` between them.
    pub fn join<P: Into<Prose>>(parts: impl IntoIterator<Item = P>, sep: &str) -> Prose {
        let mut p = Prose::default();
        for (i, part) in parts.into_iter().enumerate() {
            if i > 0 {
                p.push(sep);
            }
            p.push(part);
        }
        p
    }

    /// Whether the byte at `i` is in a name.
    pub fn is_name(&self, i: usize) -> bool {
        let k = self.names.partition_point(|r| r.end <= i);
        self.names.get(k).is_some_and(|r| r.start <= i)
    }

    /// The pieces of the text in order, each with whether it is a name.
    pub fn parts(&self) -> impl Iterator<Item = (&str, bool)> {
        let mut at = 0;
        let mut names = self.names.iter().peekable();
        std::iter::from_fn(move || {
            if at == self.text.len() {
                return None;
            }
            let (end, name) = match names.peek() {
                Some(r) if r.start == at => (r.end, true),
                Some(r) => (r.start, false),
                None => (self.text.len(), false),
            };
            if name {
                names.next();
            }
            let piece = &self.text[at..end];
            at = end;
            Some((piece, name))
        })
    }

    /// The text of an error and its causes, as `{:#}` writes it. The
    /// errors in it that are `Prose` keep their names.
    pub fn from_error(err: &anyhow::Error) -> Prose {
        // Context isn't in the chain as itself, but `downcast_ref` on the
        // error finds it. It also finds an error under other context, so
        // the text has to match too.
        let outer = err.downcast_ref::<Prose>();
        let mut p = Prose::default();
        for (i, cause) in err.chain().enumerate() {
            if i > 0 {
                p.push(": ");
            }
            let text = cause.to_string();
            let named = cause
                .downcast_ref::<Prose>()
                .or(outer.filter(|o| i == 0 && o.text == text));
            match named {
                Some(n) => p.push(n.clone()),
                None => p.push(text),
            }
        }
        p
    }

    /// The text from byte `r.start` to `r.end`, with the names in it.
    fn slice(&self, r: Range<usize>) -> Prose {
        let names = self
            .names
            .iter()
            .filter_map(|n| {
                let (start, end) = (n.start.max(r.start), n.end.min(r.end));
                (start < end).then(|| start - r.start..end - r.start)
            })
            .collect();
        Prose {
            text: self.text[r].to_string(),
            names,
        }
    }

    /// Break the text into lines of at most `w` columns, measured as
    /// `text::put` draws them. A newline always breaks the line. Otherwise
    /// lines break at spaces only, and the space a line breaks at is left
    /// out. A word wider than `w` gets a line of its own, which is cut off
    /// when it is drawn.
    pub fn wrap(&self, w: usize) -> Vec<Prose> {
        let mut out = Vec::new();
        let mut para = 0;
        for p in self.text.split('\n') {
            // Each line is a stretch of the text, so that its names can
            // be sliced out with it.
            let mut line = para..para;
            let mut start = para;
            for word in p.split(' ') {
                let next = start..start + word.len();
                if !line.is_empty() && width(&self.text[line.clone()], 4) + 1 + width(word, 4) > w {
                    out.push(self.slice(line.clone()));
                    line = next.start..next.start;
                }
                if line.is_empty() {
                    line = next.clone();
                } else {
                    line.end = next.end;
                }
                start = next.end + 1;
            }
            out.push(self.slice(line));
            para += p.len() + 1;
        }
        out
    }
}

impl fmt::Display for Prose {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

/// Errors that tergi writes itself can be `Prose`, so that the dialog
/// that shows them can draw the names in them (`App::show_error`).
impl std::error::Error for Prose {}

impl From<&str> for Prose {
    fn from(s: &str) -> Prose {
        Prose::from(s.to_string())
    }
}

impl From<String> for Prose {
    fn from(text: String) -> Prose {
        Prose {
            text,
            names: Vec::new(),
        }
    }
}

impl<T: fmt::Display> From<Name<T>> for Prose {
    fn from(Name(name): Name<T>) -> Prose {
        let text = name.to_string();
        let mut names = Vec::new();
        if !text.is_empty() {
            names.push(0..text.len());
        }
        Prose { text, names }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn pieces(lines: &[Prose]) -> Vec<Vec<(&str, bool)>> {
        lines.iter().map(|l| l.parts().collect()).collect()
    }

    #[test]
    fn building() {
        let p = prose!["Delete ", Name("main"), Name("!"), " now"];
        assert_eq!(p.as_str(), "Delete main! now");
        assert_eq!(p.to_string(), "Delete main! now");
        assert_eq!(
            p.parts().collect::<Vec<_>>(),
            [
                ("Delete ", false),
                ("main", true),
                ("!", true),
                (" now", false)
            ]
        );
        assert!(!p.is_name(6));
        assert!(p.is_name(7) && p.is_name(11));
        assert!(!p.is_name(12));
        // An empty name marks nothing.
        assert_eq!(prose!["a", Name(""), "b"].parts().count(), 1);
        let list = Prose::join(["a", "b", "c"].map(Name), ", ");
        assert_eq!(list.as_str(), "a, b, c");
        assert_eq!(
            prose!["Commits ", list, "."]
                .parts()
                .filter(|p| p.1)
                .count(),
            3
        );
    }

    #[test]
    fn wrapping_keeps_the_names() {
        let p = prose![
            "This deletes ",
            Name("feature/very long"),
            " on ",
            Name("origin"),
            " for everyone."
        ];
        assert_eq!(
            pieces(&p.wrap(16)),
            [
                vec![("This deletes", false)],
                vec![("feature/very", true)],
                vec![("long", true), (" on ", false), ("origin", true)],
                vec![("for everyone.", false)],
            ]
        );
        // A name with punctuation after it is one word.
        let p = prose!["Delete the branch ", Name("main"), "?"];
        assert_eq!(
            pieces(&p.wrap(16)),
            [
                vec![("Delete the", false)],
                vec![("branch ", false), ("main", true), ("?", false)]
            ]
        );
        // Newlines always break, and blank lines stay.
        let p = prose![Name("a\nb"), "\n\nc"];
        assert_eq!(
            pieces(&p.wrap(80)),
            [
                vec![("a", true)],
                vec![("b", true)],
                vec![],
                vec![("c", false)]
            ]
        );
    }

    fn names(p: &Prose) -> Vec<&str> {
        p.parts().filter(|p| p.1).map(|p| p.0).collect()
    }

    #[test]
    fn errors_keep_their_names() {
        let e = anyhow::Error::from(prose![Name("main"), " isn't checked out"]).context("outer");
        let p = Prose::from_error(&e);
        assert_eq!(p.as_str(), format!("{e:#}"));
        assert_eq!(names(&p), ["main"]);
        // Prose as the context of another error.
        let e = anyhow::anyhow!("git failed").context(prose![Name("main"), " was pushed"]);
        let p = Prose::from_error(&e);
        assert_eq!(p.as_str(), "main was pushed: git failed");
        assert_eq!(names(&p), ["main"]);
        let e = anyhow::anyhow!("plain {}", "text").context("more");
        assert_eq!(Prose::from_error(&e), Prose::from("more: plain text"));
    }

    /// How text was wrapped before names were marked, which `wrap` has to
    /// keep doing.
    fn plain_wrap(text: &str, w: usize) -> Vec<String> {
        let mut out = Vec::new();
        for para in text.split('\n') {
            let mut line = String::new();
            for word in para.split(' ') {
                if !line.is_empty() && width(&line, 4) + 1 + width(word, 4) > w {
                    out.push(std::mem::take(&mut line));
                }
                if !line.is_empty() {
                    line.push(' ');
                }
                line.push_str(word);
            }
            out.push(line);
        }
        out
    }

    proptest! {
        #[test]
        fn wraps_like_plain_text(
            parts in prop::collection::vec(("[ab \n\t日]{0,6}", any::<bool>()), 0..8),
            w in 0usize..12,
        ) {
            let mut p = Prose::default();
            for (text, name) in &parts {
                if *name {
                    p.push(Name(text));
                } else {
                    p.push(text.as_str());
                }
            }
            let lines = p.wrap(w);
            let texts: Vec<&str> = lines.iter().map(Prose::as_str).collect();
            prop_assert_eq!(&texts, &plain_wrap(p.as_str(), w));
            // Each line's names are where they were in the whole text.
            let mut from = 0;
            for l in &lines {
                let at = from + p.as_str()[from..].find(l.as_str()).unwrap_or(0);
                for (i, _) in l.as_str().char_indices() {
                    prop_assert_eq!(l.is_name(i), p.is_name(at + i), "{:?} in {:?}", l, p);
                }
                from = at + l.as_str().len();
            }
        }
    }
}
