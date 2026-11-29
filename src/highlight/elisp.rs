//! A lexer for Emacs Lisp.
//!
//! It follows `read0` in Emacs's `src/lread.c`, which is the reader that
//! `load` and `read` use. The manual leaves out details that matter here,
//! such as which characters end a symbol and which atoms are numbers.
//!
//! Symbols are identifiers, even ones like `defun`, because they're data
//! until something evaluates them. The exceptions are `nil` and `t`,
//! which are constants, and keywords such as `:type`.

use std::borrow::Cow;

use logos::{Lexer, Logos};

use super::{Kind, Tokens};

#[derive(Logos, Debug, Clone, Copy, PartialEq, Eq)]
// The reader skips every control character as whitespace, and the
// no-break space too.
#[logos(skip r"[\x00-\x20\u{A0}]+")]
enum Token {
    #[regex(r";[^\n]*", allow_greedy = true)]
    // The reader skips the rest of the line after `#!` wherever it is,
    // not only at the top of a script.
    #[regex(r"#![^\n]*", allow_greedy = true)]
    #[token("#@", lazy)]
    Comment,

    #[token("\"", string)]
    Str,

    #[token("?", character)]
    Char,

    // Integers in another radix, such as `#x1F` and `#24r1k`.
    #[regex(r"#[xXoObB]", integer)]
    #[regex(r"#[0-9]+[rR]", integer)]
    Radix,

    // `#1=` labels the datum after it, and `#1#` refers back to it.
    #[regex(r"#[0-9]+[=#]")]
    Label,

    // Lists and vectors, and records, char-tables, byte-code and strings
    // with properties.
    #[regex(r"[(\[]|#s\(|#\^\^?\[|#\(|#\[")]
    Open,

    #[regex(r"[)\]]")]
    Close,

    // A bool vector, such as `#&5"\37"`, is its length and a string.
    #[regex(r"#&[0-9]*")]
    BoolVector,

    #[regex(r"['`]|,@?|#'")]
    Prefix,

    // The name of the file being loaded.
    #[token("#$")]
    FileName,

    // The empty symbol.
    #[token("##")]
    Symbol,

    // An uninterned symbol, such as `#:x`.
    #[token("#:", hashed_symbol)]
    Uninterned,

    // A symbol that read-symbol-shorthands doesn't rename, such as `#_x`.
    #[token("#_", hashed_symbol)]
    NoShorthand,

    // Anything else is a symbol or a number, or the `.` in a dotted
    // list.
    #[regex(r#"[^\x00-\x20\u{A0}"';#()\[\]`,?]"#, atom)]
    Atom,
}

/// Whether `c` ends a symbol or a number.
fn ends_symbol(c: char) -> bool {
    c <= ' ' || c == '\u{A0}' || "\"';#()[]`,".contains(c)
}

/// Whether a `.` followed by `c` is the dot of a dotted list rather than
/// the start of a symbol or a number. This isn't quite `ends_symbol`: a
/// `?` after it starts a character, and `.)` is a symbol.
fn ends_dot(c: char) -> bool {
    c <= ' ' || c == '\u{A0}' || "\"';([#?`,".contains(c)
}

/// The length of the symbol at the start of `text`. A backslash quotes
/// the character after it, and the first character always belongs to the
/// symbol.
fn symbol_len(text: &str) -> usize {
    let mut chars = text.char_indices();
    let mut first = true;
    while let Some((i, c)) = chars.next() {
        if !first && ends_symbol(c) {
            return i;
        }
        first = false;
        if c == '\\' {
            chars.next();
        }
    }
    text.len()
}

/// Skip the rest of a symbol or number. A `.` that the next character
/// makes a dot stays on its own.
fn atom(lex: &mut Lexer<Token>) {
    let rest = lex.remainder();
    if lex.slice() == "." && rest.chars().next().is_none_or(ends_dot) {
        return;
    }
    let start = lex.span().start;
    let len = symbol_len(&lex.source()[start..]);
    lex.bump(len - lex.slice().len());
}

/// Skip the name after `#:` or `#_`. When a character that ends symbols
/// comes right after it, the name is empty.
fn hashed_symbol(lex: &mut Lexer<Token>) {
    let rest = lex.remainder();
    if rest.chars().next().is_some_and(|c| !ends_symbol(c)) {
        lex.bump(symbol_len(rest));
    }
}

/// Skip the digits of an integer after its radix. The reader takes any
/// letters and digits, and complains about the ones too big for the
/// radix.
fn integer(lex: &mut Lexer<Token>) {
    let rest = lex.remainder().as_bytes();
    let sign = usize::from(matches!(rest.first(), Some(b'+' | b'-')));
    let digits = rest[sign..]
        .iter()
        .take_while(|c| c.is_ascii_alphanumeric())
        .count();
    lex.bump(sign + digits);
}

/// Skip what `#@NUMBER` skips. Compiled files use it to leave doc strings
/// out until they're needed. The number counts bytes after itself,
/// starting with the one after its last digit, and `#@00` skips to the
/// end of the file.
fn lazy(lex: &mut Lexer<Token>) {
    let rest = lex.remainder();
    if rest.starts_with("00") {
        lex.bump(rest.len());
        return;
    }
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let skip: usize = rest[..digits].parse().unwrap_or(0);
    let mut end = digits.saturating_add(skip).min(rest.len());
    while !rest.is_char_boundary(end) {
        end += 1;
    }
    lex.bump(end);
}

/// Skip a character, such as `?a`, `?\n` or `?\C-x`.
fn character(lex: &mut Lexer<Token>) {
    let rest = lex.remainder();
    let len = match rest.chars().next() {
        None => 0,
        Some('\\') => 1 + escape_len(&rest[1..]),
        Some(c) => c.len_utf8(),
    };
    lex.bump(len);
}

/// Skip to the closing quote. A string without one runs to the end.
fn string(lex: &mut Lexer<Token>) {
    let rest = lex.remainder();
    let b = rest.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'"' => {
                lex.bump(i + 1);
                return;
            }
            b'\\' => i += 1 + string_escape_len(&rest[i + 1..]),
            _ => i += 1,
        }
    }
    lex.bump(b.len());
}

/// The length of an escape in a string, after its backslash. Strings
/// read `\s` as a space even before a `-`, and a backslash before a space
/// or a linefeed stands for nothing.
fn string_escape_len(rest: &str) -> usize {
    match rest.as_bytes().first() {
        Some(b's' | b' ' | b'\n') => 1,
        _ => escape_len(rest),
    }
}

/// The length of an escape after its backslash, as `read_char_escape`
/// reads it. Modifiers such as `C-`, `^` and `M-` come first, each
/// followed by a character or another escape, as in `\C-\M-x`.
fn escape_len(rest: &str) -> usize {
    let b = rest.as_bytes();
    let mut i = 0;
    loop {
        let modifier = match b.get(i) {
            None => return i,
            Some(b'C' | b'M' | b'S' | b'H' | b'A' | b's') if b.get(i + 1) == Some(&b'-') => 2,
            Some(b'^') => 1,
            _ => return i + plain_escape_len(&rest[i..]),
        };
        i += modifier;
        match rest[i..].chars().next() {
            None => return i,
            Some('\\') => i += 1,
            Some(c) => return i + c.len_utf8(),
        }
    }
}

/// The length of an escape without modifiers, after its backslash. A
/// backslash before any other character stands for that character.
fn plain_escape_len(rest: &str) -> usize {
    let b = rest.as_bytes();
    let count = |from: usize, max: usize, ok: fn(&u8) -> bool| {
        b[from..].iter().take(max).take_while(|c| ok(c)).count()
    };
    let is_octal = |c: &u8| (b'0'..=b'7').contains(c);
    match rest.chars().next() {
        None => 0,
        Some('0'..='7') => 1 + count(1, 2, is_octal),
        Some('x') => 1 + count(1, usize::MAX, u8::is_ascii_hexdigit),
        Some('u') => 1 + count(1, 4, u8::is_ascii_hexdigit),
        Some('U') => 1 + count(1, 8, u8::is_ascii_hexdigit),
        // A character's name, such as `\N{LATIN SMALL LETTER A}` or
        // `\N{U+E9}`.
        Some('N') if b.get(1) == Some(&b'{') => rest[2..].find('}').map_or(rest.len(), |i| i + 3),
        Some(c) => c.len_utf8(),
    }
}

/// Color a string from `start`, with its escapes.
fn lex_string(s: &str, start: usize, out: &mut Tokens) {
    let b = s.as_bytes();
    let mut plain = 0;
    let mut i = 1;
    while i < b.len() {
        if b[i] == b'\\' {
            out.push(start + plain..start + i, Kind::String);
            let end = i + 1 + string_escape_len(&s[i + 1..]);
            out.push(start + i..start + end, Kind::Escape);
            i = end;
            plain = end;
        } else {
            i += 1;
        }
    }
    out.push(start + plain..start + b.len(), Kind::String);
}

/// Whether the reader reads `s` as a number. This follows
/// `string_to_number`, which takes an optional sign, digits, a `.`, more
/// digits and an exponent. It needs digits before or after the `.`. An
/// exponent can be `e+INF` or `e+NaN`.
fn is_number(s: &str) -> bool {
    let b = s.as_bytes();
    let digits = |i: &mut usize| {
        let n = b[*i..].iter().take_while(|c| c.is_ascii_digit()).count();
        *i += n;
        n > 0
    };
    let mut i = usize::from(matches!(b.first(), Some(b'+' | b'-')));
    let lead = digits(&mut i);
    if b.get(i) == Some(&b'.') {
        i += 1;
    }
    let trail = digits(&mut i);
    if matches!(b.get(i), Some(b'e' | b'E')) {
        let mut j = i + 1;
        let sign = b.get(j).copied();
        if matches!(sign, Some(b'+' | b'-')) {
            j += 1;
        }
        if digits(&mut j) {
            i = j;
        } else if sign == Some(b'+') && (b[j..].starts_with(b"INF") || b[j..].starts_with(b"NaN")) {
            i = j + 3;
        }
    }
    i == b.len() && (lead || trail)
}

/// The kind of a symbol named `name`.
fn symbol_kind(name: &str) -> Kind {
    if name == "nil" || name == "t" {
        Kind::Constant
    } else if name.starts_with(':') {
        // Symbols that start with `:` are keywords, which evaluate to
        // themselves.
        Kind::Keyword
    } else {
        Kind::Identifier
    }
}

/// The name of a symbol, without the backslashes that quote its
/// characters.
fn unquote(s: &str) -> Cow<'_, str> {
    if !s.contains('\\') {
        return Cow::Borrowed(s);
    }
    let mut name = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => name.extend(chars.next()),
            c => name.push(c),
        }
    }
    Cow::Owned(name)
}

pub fn lex(text: &str, out: &mut Tokens) {
    // Emacs drops a byte order mark when it decodes a file.
    let base = if text.starts_with('\u{FEFF}') { 3 } else { 0 };
    let mut lex = Token::lexer(&text[base..]);
    while let Some(token) = lex.next() {
        let span = base + lex.span().start..base + lex.span().end;
        let slice = lex.slice();
        let kind = match token {
            Ok(Token::Comment) => Kind::Comment,
            Ok(Token::Str) => {
                lex_string(slice, span.start, out);
                continue;
            }
            Ok(Token::Char | Token::FileName) => Kind::Constant,
            Ok(Token::Radix) => Kind::Number,
            Ok(Token::Label | Token::Prefix) => Kind::Operator,
            Ok(Token::Open | Token::Close | Token::BoolVector) => Kind::Punctuation,
            // An uninterned symbol is never `nil`, `t` or a keyword, even
            // with one of their names.
            Ok(Token::Symbol | Token::Uninterned) => Kind::Identifier,
            Ok(Token::NoShorthand) => symbol_kind(&unquote(&slice[2..])),
            Ok(Token::Atom) => {
                if slice == "." && lex.remainder().chars().next().is_none_or(ends_dot) {
                    Kind::Punctuation
                } else if !slice.contains('\\') && is_number(slice) {
                    Kind::Number
                } else {
                    symbol_kind(&unquote(slice))
                }
            }
            Err(()) => continue,
        };
        out.push(span, kind);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each token but the identifiers, as its text and kind. Tokens of
    /// the same kind with nothing between them come out as one.
    fn tokens(text: &str) -> Vec<(&str, Kind)> {
        let mut out = Tokens::default();
        lex(text, &mut out);
        out.colored(text)
    }

    fn identifiers(text: &str) -> Vec<&str> {
        let mut out = Tokens::default();
        lex(text, &mut out);
        out.identifiers(text)
    }

    fn kinds_of(text: &str, kind: Kind) -> Vec<&str> {
        tokens(text)
            .into_iter()
            .filter(|&(_, k)| k == kind)
            .map(|(t, _)| t)
            .collect()
    }

    #[test]
    fn lexes_a_definition() {
        use Kind::*;
        let text = "(defun f (x &optional y) ; add\n  \"Add.\"\n  (+ x (or y 1.5) ?a))";
        assert_eq!(
            tokens(text),
            [
                ("(", Punctuation),
                ("(", Punctuation),
                (")", Punctuation),
                ("; add", Comment),
                ("\"Add.\"", String),
                ("(", Punctuation),
                ("(", Punctuation),
                ("1.5", Number),
                (")", Punctuation),
                ("?a", Constant),
                ("))", Punctuation),
            ]
        );
        assert_eq!(
            identifiers(text),
            ["defun", "f", "x", "&optional", "y", "+", "x", "or", "y"]
        );
    }

    #[test]
    fn comments() {
        // Only a linefeed ends a comment.
        assert_eq!(tokens("; a\rb\nc"), [("; a\rb", Kind::Comment)]);
        assert_eq!(
            tokens("#!/usr/bin/env -S emacs --script\n(a #! b\n)"),
            [
                ("#!/usr/bin/env -S emacs --script", Kind::Comment),
                ("(", Kind::Punctuation),
                ("#! b", Kind::Comment),
                (")", Kind::Punctuation),
            ]
        );
        // `#@` skips as many bytes as it says, counting from the one
        // after its digits, and `#@00` skips everything.
        assert_eq!(
            tokens("#@4 abc 1"),
            [("#@4 abc", Kind::Comment), ("1", Kind::Number)]
        );
        assert_eq!(
            tokens("#@2 é 1"),
            [("#@2 é", Kind::Comment), ("1", Kind::Number)]
        );
        assert_eq!(tokens("#@00 1\n2"), [("#@00 1\n2", Kind::Comment)]);
        assert_eq!(tokens("#@0x"), [("#@0", Kind::Comment)]);
        assert_eq!(tokens("#@"), [("#@", Kind::Comment)]);
        assert_eq!(tokens("#@9 a"), [("#@9 a", Kind::Comment)]);
    }

    #[test]
    fn strings_and_escapes() {
        use Kind::*;
        assert_eq!(
            tokens(concat!(
                r#""a\n\"b" "#,
                "\"\\x41\\101\\u00e9\\U0001F600\\N{U+41}\\N{LATIN SMALL LETTER A}\" ",
                r#""\q""#
            )),
            [
                ("\"a", String),
                ("\\n\\\"", Escape),
                ("b\"", String),
                ("\"", String),
                (
                    "\\x41\\101\\u00e9\\U0001F600\\N{U+41}\\N{LATIN SMALL LETTER A}",
                    Escape
                ),
                ("\"", String),
                // Any other character after a backslash stands for itself,
                // as in `\(` in doc strings.
                ("\"", String),
                ("\\q", Escape),
                ("\"", String),
            ]
        );
        // `\x` takes any number of hex digits, so `\ ` ends one early.
        // A backslash before a space or a linefeed stands for nothing.
        assert_eq!(
            tokens("\"\\x41\\ b\\\nc\""),
            [
                ("\"", String),
                ("\\x41\\ ", Escape),
                ("b", String),
                ("\\\n", Escape),
                ("c\"", String),
            ]
        );
        // Octal escapes take up to three digits, and Unicode escapes take
        // up to their number of hex digits.
        assert_eq!(
            tokens("\"\\1234\\u12345\""),
            [
                ("\"", String),
                (r"\123", Escape),
                ("4", String),
                ("\\u1234", Escape),
                ("5\"", String),
            ]
        );
        // Modifiers take the character after them, which can be another
        // escape. In a string, `\s` is a space even before a `-`.
        assert_eq!(
            tokens(r#""\C-a\^?\M-\C-x\s-a""#),
            [
                ("\"", String),
                (r"\C-a\^?\M-\C-x\s", Escape),
                ("-a\"", String),
            ]
        );
        assert_eq!(tokens("\"a\nb\" 1"), [("\"a\nb\"", String), ("1", Number)]);
        assert_eq!(tokens("\"open\\"), [("\"open", String), ("\\", Escape)]);
        assert_eq!(tokens("\"\\N{x"), [("\"", String), ("\\N{x", Escape)]);
    }

    #[test]
    fn characters() {
        assert_eq!(
            kinds_of(
                r"?a ?é ?\n ?\( ?\C-x ?\^? ?\M-\C-a ?\s-a ?\s ?\d ?\101 ?\x41 ?\N{U+41} ?( ?? ?\\",
                Kind::Constant
            ),
            [
                "?a",
                "?é",
                r"?\n",
                r"?\(",
                r"?\C-x",
                r"?\^?",
                r"?\M-\C-a",
                r"?\s-a",
                r"?\s",
                r"?\d",
                r"?\101",
                r"?\x41",
                r"?\N{U+41}",
                "?(",
                "??",
                r"?\\",
            ]
        );
        // A space or tab after `?` is that character.
        assert_eq!(
            tokens("(list ? ?\t)"),
            [
                ("(", Kind::Punctuation),
                ("? ?\t", Kind::Constant),
                (")", Kind::Punctuation),
            ]
        );
        // The reader rejects `?ab`, but the character is still only `?a`.
        assert_eq!(tokens("?ab"), [("?a", Kind::Constant)]);
        assert_eq!(identifiers("?ab"), ["b"]);
        // `?` only starts a character at the start of a datum.
        assert_eq!(identifiers("a?b a?"), ["a?b", "a?"]);
    }

    #[test]
    fn numbers() {
        assert_eq!(
            kinds_of(
                "1 -2 +3 1. .5 -.5e3 1.e5 1e5 1E5 1.0e+INF -0.0e+NaN 0.e+NaN \
                 #x1F #X-1f #o17 #b101 #24r1k #xg",
                Kind::Number
            ),
            [
                "1",
                "-2",
                "+3",
                "1.",
                ".5",
                "-.5e3",
                "1.e5",
                "1e5",
                "1E5",
                "1.0e+INF",
                "-0.0e+NaN",
                "0.e+NaN",
                "#x1F",
                "#X-1f",
                "#o17",
                "#b101",
                "#24r1k",
                "#xg",
            ]
        );
        // None of these are numbers.
        for s in [
            "1+", "1-", "-", "+", ".e5", "+.e5", "1e", "1e+", "1.5.", "1..", "1e+INFx", "1eINF",
            "1e-INF", "1e+inf", "e5", "1/2", "0x10", "1_000", "١",
        ] {
            assert!(!is_number(s), "{s}");
            assert_eq!(identifiers(s), [s], "{s}");
        }
        // A backslash makes it a symbol.
        assert_eq!(identifiers(r"\1 1\0"), [r"\1", r"1\0"]);
        // A radix integer ends at the first character that isn't a letter
        // or a digit.
        assert_eq!(tokens("#x1.a"), [("#x1", Kind::Number)]);
        assert_eq!(identifiers("#x1.a"), [".a"]);
    }

    #[test]
    fn symbols() {
        use Kind::*;
        assert_eq!(
            identifiers(r"foo-bar 1+ a?b a.b a\ b \( a\;b λ a@b \"),
            [
                r"foo-bar", "1+", "a?b", "a.b", r"a\ b", r"\(", r"a\;b", "λ", "a@b", r"\"
            ]
        );
        // `#` ends a symbol, and so do quotes and brackets.
        assert_eq!(
            identifiers("a#'b c'd e,f g`h i(j k\"l\""),
            ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k"]
        );
        assert_eq!(
            kinds_of("nil t ni\\l \\t nil2 tt", Constant),
            ["nil", "t", "ni\\l", "\\t"]
        );
        assert_eq!(
            kinds_of(r":type : \:a #_:b ::", Keyword),
            [":type", ":", r"\:a", "#_:b", "::"]
        );
        // Uninterned symbols are neither constants nor keywords, and
        // never numbers.
        assert_eq!(
            identifiers("#:nil #::a #:1 #: #_ #_1 ## #:a\\ b"),
            ["#:nil", "#::a", "#:1", "#:", "#_", "#_1", "##", "#:a\\ b"]
        );
        assert_eq!(tokens("#_nil"), [("#_nil", Constant)]);
    }

    #[test]
    fn dots() {
        use Kind::*;
        assert_eq!(
            tokens("(a . b) (a .(b)) (c .?x)"),
            [
                ("(", Punctuation),
                (".", Punctuation),
                (")", Punctuation),
                ("(", Punctuation),
                (".(", Punctuation),
                ("))", Punctuation),
                ("(", Punctuation),
                (".", Punctuation),
                ("?x", Constant),
                (")", Punctuation),
            ]
        );
        // Before a closing bracket, `.` is a symbol.
        assert_eq!(identifiers("(a .)"), ["a", "."]);
        assert_eq!(identifiers(".a .. ..."), [".a", "..", "..."]);
    }

    #[test]
    fn compound_data() {
        use Kind::*;
        assert_eq!(
            tokens(
                r#"'(a) `(,b ,@c) #'f [1] #s(r 2) #^[nil] #^^[3] #[0 "" 1] #("a" 0 1 (face b))"#
            ),
            [
                ("'", Operator),
                ("(", Punctuation),
                (")", Punctuation),
                ("`", Operator),
                ("(", Punctuation),
                (",", Operator),
                (",@", Operator),
                (")", Punctuation),
                ("#'", Operator),
                ("[", Punctuation),
                ("1", Number),
                ("]", Punctuation),
                ("#s(", Punctuation),
                ("2", Number),
                (")", Punctuation),
                ("#^[", Punctuation),
                ("nil", Constant),
                ("]", Punctuation),
                ("#^^[", Punctuation),
                ("3", Number),
                ("]", Punctuation),
                ("#[", Punctuation),
                ("0", Number),
                ("\"\"", String),
                ("1", Number),
                ("]", Punctuation),
                ("#(", Punctuation),
                ("\"a\"", String),
                ("0", Number),
                ("1", Number),
                ("(", Punctuation),
                ("))", Punctuation),
            ]
        );
        assert_eq!(
            tokens(r#"#&5"\37" #1=(a . #1#) #$"#),
            [
                ("#&5", Punctuation),
                ("\"", String),
                (r"\37", Escape),
                ("\"", String),
                ("#1=", Operator),
                ("(", Punctuation),
                (".", Punctuation),
                ("#1#", Operator),
                (")", Punctuation),
                ("#$", Constant),
            ]
        );
    }

    #[test]
    fn whitespace() {
        // Control characters and the no-break space separate tokens, and
        // a byte order mark at the start is dropped.
        assert_eq!(
            identifiers("\u{FEFF}a\u{A0}b\x01c\x7fd"),
            ["a", "b", "c\x7fd"]
        );
        assert_eq!(identifiers("a\u{FEFF}"), ["a\u{FEFF}"]);
    }

    #[test]
    fn errors_stay_local() {
        use Kind::*;
        // The reader gives up at each of these, so the lexer just goes on
        // after it.
        assert_eq!(
            tokens("#y 1 #s 2 #5 3 #^x 4"),
            [("1", Number), ("2", Number), ("3", Number), ("4", Number)]
        );
    }
}
