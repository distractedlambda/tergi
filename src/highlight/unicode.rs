//! Which characters are letters, digits, symbols and so on, for the
//! lexers of languages that allow more than ASCII in names.
//!
//! Logos has these classes too, as in `\p{XID_Start}`, but it turns each
//! use of one into hundreds of functions, tens of kilobytes of code for
//! every lexer. So the lexers' patterns only match ASCII, and callbacks go
//! on from there with the table here, which all of them share. `build.rs`
//! makes the table from the same data that Logos uses.

use std::ops::BitOr;

use logos::{Lexer, Logos};

/// Classes of characters. A character is in `A | B` when it's in either.
#[derive(Clone, Copy)]
pub struct Class(u32);

impl BitOr for Class {
    type Output = Class;

    fn bitor(self, other: Class) -> Class {
        Class(self.0 | other.0)
    }
}

include!(concat!(env!("OUT_DIR"), "/unicode.rs"));

impl Class {
    /// Whether `c` is in one of the classes. Nearly every character that
    /// lexers ask about is ASCII, so that part is always inlined.
    #[inline(always)]
    pub fn has(self, c: char) -> bool {
        match ASCII.get(c as usize) {
            Some(set) => set & self.0 != 0,
            None => self.has_other(c),
        }
    }

    fn has_other(self, c: char) -> bool {
        let c = c as usize;
        let branch = usize::from(TOP[c / (LEAF * BRANCH)]);
        let leaf = usize::from(BRANCHES[branch * BRANCH + c / LEAF % BRANCH]);
        let set = usize::from(LEAVES[leaf * LEAF + c % LEAF]);
        SETS[set] & self.0 != 0
    }
}

/// The length of the characters at the start of `s` that `part` takes.
pub fn run_len(s: &str, part: impl Fn(char) -> bool) -> usize {
    let mut len = 0;
    loop {
        // Nearly every character is ASCII, and that needs no decoding.
        while let Some(b) = s.as_bytes().get(len)
            && b.is_ascii()
            && part(char::from(*b))
        {
            len += 1;
        }
        match s[len..].chars().next() {
            Some(c) if !c.is_ascii() && part(c) => len += c.len_utf8(),
            _ => return len,
        }
    }
}

/// The length of the name at the start of `s`, whose first character
/// `start` takes, and the others `part`. It's 0 if there's no name.
pub fn name_len(s: &str, start: impl Fn(char) -> bool, part: impl Fn(char) -> bool) -> usize {
    match s.chars().next() {
        Some(c) if start(c) => c.len_utf8() + run_len(&s[c.len_utf8()..], part),
        _ => 0,
    }
}

/// Whether `s` starts with a character that isn't ASCII.
pub fn non_ascii(s: &str) -> bool {
    s.as_bytes().first().is_some_and(|b| !b.is_ascii())
}

/// A callback for the ASCII characters that a name starts with. It goes
/// on with the rest of the name, whose characters `part` takes.
pub fn rest_of_name<'a, T>(lex: &mut Lexer<'a, T>, part: impl Fn(char) -> bool)
where
    T: Logos<'a, Source = str>,
{
    // Logos already matched all the ASCII characters there are here.
    if non_ascii(lex.remainder()) {
        lex.bump(run_len(lex.remainder(), part));
    }
}

/// A callback for a character that isn't ASCII. It goes on with the rest
/// of the name that starts there, or returns false if none does.
pub fn whole_name<'a, T>(
    lex: &mut Lexer<'a, T>,
    start: impl Fn(char) -> bool,
    part: impl Fn(char) -> bool,
) -> bool
where
    T: Logos<'a, Source = str>,
{
    let starts = lex.slice().chars().next_back().is_some_and(start);
    if starts {
        lex.bump(run_len(lex.remainder(), part));
    }
    starts
}

#[cfg(test)]
mod tests {
    use regex_syntax::hir::{self, HirKind};

    use super::*;

    #[test]
    fn classes_match_their_patterns() {
        let classes = [
            (LETTER, r"\p{L}"),
            (MODIFIER_LETTER, r"\p{Lm}"),
            (LETTER_NUMBER, r"\p{Nl}"),
            (DIGIT, r"\p{Nd}"),
            (COMBINING_MARK, r"[\p{Mn}\p{Mc}]"),
            (ENCLOSING_MARK, r"\p{Me}"),
            (SYMBOL, r"\p{S}"),
            (CURRENCY, r"\p{Sc}"),
            (MODIFIER_SYMBOL, r"\p{Sk}"),
            (PUNCTUATION, r"\p{P}"),
            (CONNECTOR, r"\p{Pc}"),
            (FORMAT, r"\p{Cf}"),
            (ID_START, r"\p{ID_Start}"),
            (ID_CONTINUE, r"\p{ID_Continue}"),
            (XID_START, r"\p{XID_Start}"),
            (XID_CONTINUE, r"\p{XID_Continue}"),
            (EMOJI, r"\p{Emoji}"),
            (EMOJI_PRESENTATION, r"\p{Emoji_Presentation}"),
            (LETTER | DIGIT, r"[\p{L}\p{Nd}]"),
        ];
        for (class, pattern) in classes {
            let hir = regex_syntax::parse(pattern).unwrap();
            let HirKind::Class(hir::Class::Unicode(want)) = hir.kind() else {
                panic!("{pattern} isn't a class");
            };
            let mut ranges = want.ranges().iter().peekable();
            for c in '\0'..=char::MAX {
                ranges.next_if(|r| r.end() < c);
                let want = ranges.peek().is_some_and(|r| r.start() <= c);
                assert_eq!(class.has(c), want, "{pattern} and {c:?}");
            }
        }
    }

    #[test]
    fn finds_names() {
        let len = |s| name_len(s, |c| XID_START.has(c), |c| XID_CONTINUE.has(c));
        assert_eq!(len(""), 0);
        assert_eq!(len("1a"), 0);
        assert_eq!(len("→a"), 0);
        assert_eq!(len("ab1 c"), 3);
        assert_eq!(len("aé1b名c"), "aé1b名c".len());
        assert_eq!(len("é→"), 2);
        assert_eq!(len("名"), 3);
    }
}
