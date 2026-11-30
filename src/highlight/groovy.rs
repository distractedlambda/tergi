//! A lexer for Groovy.
//!
//! It follows the lexer of Parrot, the parser of Groovy 6.0, which is
//! written with ANTLR in `GroovyLexer.g4`. That lexer has modes for the
//! strings that can hold interpolations and keeps a stack of them, so a
//! GString such as `"a ${f("b")} c"` nests. Whether a `/` divides or
//! starts a slashy string depends on the token before it, as it does
//! there.
//!
//! Most of Groovy's keywords are reserved words to the lexer, but the
//! parser takes some of them as names, such as `in`, `as`, `var`,
//! `record` and `yield`, and takes any of them as the name of a member
//! after a `.` or as the key of a map. So after lexing, `Words` looks at
//! the tokens around each word to guess what the parser makes of it.
//! `dev/reference/groovy` checks both against Groovy's own parser.

use std::ops::Range;

use logos::Logos;

use super::{Kind, Tokens};

/// What a token is, before we decide which words are keywords.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum T {
    /// A name or a keyword.
    Word,
    /// The `in` of `!in`, or the `instanceof` of `!instanceof`, which are
    /// always keywords.
    Fixed,
    /// A name after the `$` of a GString, or after a `.` in its path, as
    /// in `"$a.b"`. These are never keywords.
    Name,
    /// A whole string literal, without interpolations.
    Str,
    /// A GString up to and with the `$` of its first interpolation.
    StrBegin,
    /// The text of a GString between interpolations, with the `$` of the
    /// next one.
    StrPart,
    /// The rest of a GString after its last interpolation.
    StrEnd,
    Number,
    Op,
    /// `...`.
    Punct,
    Dot,
    /// `?.`, `*.`, `??.` and `.&`, which select a member as `.` does.
    Selector,
    /// `::`, which selects a method.
    ColonColon,
    Colon,
    Comma,
    Semi,
    Arrow,
    /// `(`, `[` or `{`, with its byte.
    Open(u8),
    /// `)`, `]` or `}`, with its byte.
    Close(u8),
    At,
    /// A line break that the parser sees. Inside `(` and `[`, it skips
    /// them.
    Nl,
}

#[derive(Debug, Clone)]
struct Tok {
    r: Range<usize>,
    t: T,
}

/// The modes of the lexer, as in `GroovyLexer.g4`: code, and the strings
/// that hold interpolations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Code,
    /// Between `"`s.
    Dq,
    /// Between `"""`s.
    Tdq,
    /// Between `/`s.
    Slashy,
    /// Between `$/` and `/$`.
    DollarSlashy,
}

/// What the last token that the parser sees means for a `/` after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Last {
    /// A value, such as a name, a literal or a `)`, after which a `/`
    /// divides.
    Operand,
    /// Anything else, after which a `/` starts a slashy string.
    Other,
}

/// A bracket we're inside of, for the line breaks in it.
struct Paren {
    open: u8,
    /// Whether it follows `try`, as the resources of a `try` do. Line
    /// breaks there separate the resources.
    after_try: bool,
}

/// Where scanning the text of a string stopped.
#[derive(Debug, Clone, Copy)]
enum Stop {
    /// At the end of the string, which is the offset after its closing
    /// delimiter.
    End(usize),
    /// At the `$` that starts an interpolation.
    Dollar(usize),
    /// At the end of the text, or at a character that the string can't
    /// hold. `alt` is where the first token of the string can end instead,
    /// and whether it ends at the `$` of an interpolation there, because
    /// ANTLR picks the longest of all the ways that the token can match:
    /// after the `/` of the last `\/` in a slashy string, as in `/a\/`,
    /// and in a dollar-slashy string, after the `/$` of the last `$/$`, or
    /// at the second `$` of the last `$$` before a name.
    Unclosed {
        end: usize,
        alt: Option<(usize, bool)>,
    },
}

/// Java identifiers, without the characters that they ignore. Groovy's
/// `JavaLetter` and `JavaLetterOrDigit` leave those out.
#[derive(Logos)]
enum Ident {
    #[regex(r"[\p{L}\p{Nl}\p{Sc}\p{Pc}][\p{L}\p{Nl}\p{Sc}\p{Pc}\p{Nd}\p{Mn}\p{Mc}]*")]
    Ident,
}

/// The length of the identifier at the start of `s`, or 0.
fn ident_len(s: &str) -> usize {
    let mut lex = Ident::lexer(s);
    match lex.next() {
        Some(Ok(Ident::Ident)) if lex.span().start == 0 => lex.span().end,
        _ => 0,
    }
}

/// The length of the name after a `$` in a GString, which can't have a
/// `$` in it.
fn gstring_ident_len(s: &str) -> usize {
    let n = ident_len(s);
    s[..n].find('$').unwrap_or(n)
}

/// The operators that need no special handling, longest first, so that
/// the first one that matches is the longest, as ANTLR picks it.
const OPERATORS: &[(&str, T)] = &[
    ("<..<", T::Op),
    (">>>=", T::Op),
    ("...", T::Punct),
    ("..<", T::Op),
    ("<..", T::Op),
    ("??.", T::Selector),
    ("==~", T::Op),
    ("**=", T::Op),
    ("<=>", T::Op),
    ("===", T::Op),
    ("==>", T::Op),
    ("!==", T::Op),
    ("<<=", T::Op),
    (">>=", T::Op),
    ("..", T::Op),
    ("*.", T::Selector),
    ("?.", T::Selector),
    ("?:", T::Op),
    (".&", T::Selector),
    ("::", T::ColonColon),
    ("=~", T::Op),
    ("**", T::Op),
    ("->", T::Arrow),
    ("==", T::Op),
    ("<=", T::Op),
    (">=", T::Op),
    ("!=", T::Op),
    ("&&", T::Op),
    ("||", T::Op),
    ("++", T::Op),
    ("--", T::Op),
    ("+=", T::Op),
    ("-=", T::Op),
    ("*=", T::Op),
    ("/=", T::Op),
    ("&=", T::Op),
    ("|=", T::Op),
    ("^=", T::Op),
    ("%=", T::Op),
    ("?=", T::Op),
    (";", T::Semi),
    (",", T::Comma),
    (".", T::Dot),
    (":", T::Colon),
    ("@", T::At),
    ("=", T::Op),
    (">", T::Op),
    ("<", T::Op),
    ("!", T::Op),
    ("~", T::Op),
    ("?", T::Op),
    ("+", T::Op),
    ("-", T::Op),
    ("*", T::Op),
    ("/", T::Op),
    ("&", T::Op),
    ("|", T::Op),
    ("^", T::Op),
    ("%", T::Op),
];

/// The words that the lexer reads as keywords, apart from `non-sealed`.
const KEYWORDS: &[&str] = &[
    "abstract",
    "as",
    "assert",
    "async",
    "await",
    "boolean",
    "break",
    "byte",
    "case",
    "catch",
    "char",
    "class",
    "const",
    "continue",
    "def",
    "default",
    "defer",
    "do",
    "double",
    "else",
    "enum",
    "extends",
    "final",
    "finally",
    "float",
    "for",
    "goto",
    "if",
    "implements",
    "import",
    "in",
    "instanceof",
    "int",
    "interface",
    "long",
    "module",
    "native",
    "new",
    "package",
    "permits",
    "private",
    "protected",
    "public",
    "record",
    "return",
    "sealed",
    "short",
    "static",
    "strictfp",
    "super",
    "switch",
    "synchronized",
    "this",
    "threadsafe",
    "throw",
    "throws",
    "trait",
    "transient",
    "try",
    "val",
    "var",
    "void",
    "volatile",
    "while",
    "yield",
];

const LITERALS: &[&str] = &["true", "false", "null"];

/// The keywords that the parser takes as names too, in its `identifier`
/// rule.
const CONTEXTUAL: &[&str] = &[
    "as", "async", "await", "defer", "in", "module", "permits", "record", "sealed", "trait", "val",
    "var", "yield",
];

const PRIMITIVES: &[&str] = &[
    "boolean", "byte", "char", "short", "int", "long", "float", "double",
];

/// The words that can follow `sealed` among the modifiers of a class.
const MODIFIERS: &[&str] = &[
    "public",
    "protected",
    "private",
    "static",
    "abstract",
    "final",
    "strictfp",
    "default",
    "native",
    "synchronized",
    "transient",
    "volatile",
    "def",
    "var",
    "val",
    "sealed",
    "non-sealed",
];

fn is_keyword(w: &str) -> bool {
    w == "non-sealed" || KEYWORDS.contains(&w)
}

/// Finds the tokens the way Groovy's lexer does, and colors comments and
/// strings as it goes.
struct Scanner<'a> {
    text: &'a str,
    b: &'a [u8],
    pos: usize,
    mode: Mode,
    /// The modes to go back to, as in ANTLR's mode stack.
    modes: Vec<Mode>,
    parens: Vec<Paren>,
    last: Last,
    /// Whether the last token that the parser sees is `try`.
    after_try: bool,
    /// Whether a slashy string ran to the end of the text without ending.
    /// None can end after it either, so we needn't look again.
    unclosed_slashy: bool,
    toks: Vec<Tok>,
    colored: Vec<(Range<usize>, Kind)>,
}

impl<'a> Scanner<'a> {
    fn at(&self, i: usize) -> Option<u8> {
        self.b.get(i).copied()
    }

    fn char_len(&self, i: usize) -> usize {
        self.text[i..].chars().next().map_or(1, char::len_utf8)
    }

    /// Record a token that the parser sees.
    fn emit(&mut self, start: usize, end: usize, t: T, last: Last) {
        self.after_try = t == T::Word && &self.text[start..end] == "try";
        self.last = last;
        self.toks.push(Tok { r: start..end, t });
    }

    /// Whether line breaks and comments are hidden from the parser here,
    /// as they are in `(` and `[`, but not in `{` or in the resources of
    /// a `try`.
    fn in_parens(&self) -> bool {
        self.parens
            .last()
            .is_some_and(|p| p.open == b'[' || p.open == b'(' && !p.after_try)
    }

    fn open(&mut self, start: usize, end: usize, b: u8) {
        self.parens.push(Paren {
            open: b,
            after_try: self.after_try,
        });
        self.emit(start, end, T::Open(b), Last::Other);
        self.modes.push(self.mode);
        self.mode = Mode::Code;
        self.pos = end;
    }

    /// A closing bracket leaves the mode that the last opening bracket
    /// entered, whichever it was. One that matches none changes nothing.
    fn close(&mut self, start: usize, b: u8) {
        self.parens.pop();
        if let Some(mode) = self.modes.pop() {
            self.mode = mode;
        }
        self.emit(start, start + 1, T::Close(b), Last::Operand);
        self.pos = start + 1;
    }

    fn run(&mut self) {
        while self.pos < self.b.len() {
            if self.mode == Mode::Code {
                self.code();
            } else {
                self.string_body();
            }
        }
    }

    /// Lex one token in code, or skip white space or a comment.
    fn code(&mut self) {
        let start = self.pos;
        let c = self.b[start];
        let next = self.at(start + 1);
        match c {
            b' ' | b'\t' => self.pos += 1,
            // A backslash at the end of a line joins the lines.
            b'\\' if matches!(next, Some(b'\n' | b'\r')) => {
                self.pos = line_break_end(self.b, start + 1);
            }
            b'\n' | b'\r' => {
                let end = line_break_end(self.b, start);
                if !self.in_parens() {
                    self.emit(start, end, T::Nl, Last::Other);
                }
                self.pos = end;
            }
            b'/' if next == Some(b'/') => self.comment(start, line_end(self.b, start)),
            b'/' if next == Some(b'*') => {
                let end = self.text[start + 2..]
                    .find("*/")
                    .map_or(self.b.len(), |i| start + i + 4);
                self.comment(start, end);
            }
            // A `#!` line, which is only allowed at the top of a script.
            b'#' if next == Some(b'!') => self.comment(start, line_end(self.b, start)),
            b'"' | b'\'' => self.quote(start, c),
            b'/' => self.slash(start),
            b'$' if next == Some(b'/') && self.dollar_slashy(start) => {}
            b'0'..=b'9' => self.number(start),
            b'.' if next.is_some_and(|d| d.is_ascii_digit()) => self.number(start),
            _ => match ident_len(&self.text[start..]) {
                0 => self.operator(start),
                n => self.word(start, n),
            },
        }
    }

    /// A comment is a line break to the parser, or hidden, and either way
    /// changes nothing that we track. Every comment that the parser sees
    /// comes right before a line break.
    fn comment(&mut self, start: usize, end: usize) {
        self.colored.push((start..end, Kind::Comment));
        self.pos = end;
    }

    fn word(&mut self, start: usize, n: usize) {
        let mut end = start + n;
        let w = &self.text[start..end];
        // The lexer reads `non-sealed` as one token, which is longer than
        // the name `non`.
        if w == "non" && self.b[end..].starts_with(b"-sealed") {
            end = start + 10;
        }
        let w = &self.text[start..end];
        let operand = !is_keyword(w) || w == "this";
        let last = if operand { Last::Operand } else { Last::Other };
        self.emit(start, end, T::Word, last);
        self.pos = end;
    }

    fn number(&mut self, start: usize) {
        let end = number_end(self.b, start);
        self.emit(start, end, T::Number, Last::Operand);
        self.pos = end;
    }

    fn operator(&mut self, start: usize) {
        let rest = &self.b[start..];
        let one = start + 1;
        match rest[0] {
            b'(' | b'[' | b'{' => return self.open(start, one, rest[0]),
            b')' => return self.close(start, b')'),
            b']' => return self.close(start, b']'),
            b'}' => return self.close(start, b'}'),
            b'?' if rest.get(1) == Some(&b'[') => {
                self.toks.push(Tok {
                    r: start..one,
                    t: T::Op,
                });
                self.open(one, start + 2, b'[');
                return;
            }
            b'!' => {
                // `!in` and `!instanceof` are operators only before white
                // space, and `!in` also before an opening bracket.
                let after = |n: usize, brackets: bool| match rest.get(n) {
                    Some(b' ' | b'\t' | b'\r' | b'\n') => true,
                    Some(b'[' | b'(' | b'{') => brackets,
                    _ => false,
                };
                let n = if rest.starts_with(b"!instanceof") && after(11, false) {
                    11
                } else if rest.starts_with(b"!in") && after(3, true) {
                    3
                } else {
                    0
                };
                if n > 0 {
                    self.toks.push(Tok {
                        r: start..one,
                        t: T::Op,
                    });
                    self.emit(one, start + n, T::Fixed, Last::Other);
                    self.pos = start + n;
                    return;
                }
            }
            _ => {}
        }
        for &(op, t) in OPERATORS {
            if rest.starts_with(op.as_bytes()) {
                let end = start + op.len();
                let last = if matches!(op, "++" | "--") {
                    Last::Operand
                } else {
                    Last::Other
                };
                self.emit(start, end, t, last);
                self.pos = end;
                return;
            }
        }
        // Anything else is an error, which we skip.
        self.pos += self.char_len(start);
    }

    /// A `/` after an operand divides. Anywhere else, it starts a slashy
    /// string, if one can end, so `x = a\n/ 2` has one when a `/` comes
    /// later. Without the end of one, it divides after all.
    fn slash(&mut self, start: usize) {
        if self.last != Last::Operand && !self.unclosed_slashy {
            match self.first_stop(start + 1, Mode::Slashy) {
                Stop::End(end) => return self.literal(start, end, Mode::Slashy),
                stop @ Stop::Dollar(_) => {
                    return self.piece(start, start + 1, Mode::Slashy, true, stop);
                }
                Stop::Unclosed { end, alt: _ } => {
                    self.unclosed_slashy = end == self.b.len();
                }
            }
        }
        let end = if self.at(start + 1) == Some(b'=') {
            start + 2
        } else {
            start + 1
        };
        self.emit(start, end, T::Op, Last::Other);
        self.pos = end;
    }

    /// A dollar-slashy string, if one starts at `start` and ends. If not,
    /// the `$` is a name.
    fn dollar_slashy(&mut self, start: usize) -> bool {
        match self.first_stop(start + 2, Mode::DollarSlashy) {
            // It needs a character between its delimiters.
            Stop::End(end) if end > start + 4 => self.literal(start, end, Mode::DollarSlashy),
            stop @ Stop::Dollar(_) => self.piece(start, start + 2, Mode::DollarSlashy, true, stop),
            _ => return false,
        }
        true
    }

    /// Where the first token of a string ends, with its text at `from`.
    fn first_stop(&self, from: usize, mode: Mode) -> Stop {
        match self.scan(from, mode) {
            Stop::Unclosed {
                alt: Some((at, dollar)),
                end: _,
            } if dollar => Stop::Dollar(at),
            Stop::Unclosed {
                alt: Some((end, _)),
                end: _,
            } => Stop::End(end),
            stop => stop,
        }
    }

    /// A string between `"`s or `'`s, or three of either.
    fn quote(&mut self, start: usize, q: u8) {
        let triple = self.b[start + 1..].starts_with(&[q, q]);
        let from = start + if triple { 3 } else { 1 };
        // Three quotes without an end are an empty string and a quote,
        // unless an interpolation follows them.
        if q == b'"' {
            let mode = if triple { Mode::Tdq } else { Mode::Dq };
            return match self.first_stop(from, mode) {
                Stop::Unclosed { .. } if triple => self.literal(start, start + 2, Mode::Dq),
                stop => self.piece(start, from, mode, true, stop),
            };
        }
        let (to, end) = if triple {
            self.tsq_end(from)
        } else {
            self.sq_end(from)
        };
        let (from, to, end) = if triple && to == end {
            (start + 1, start + 1, start + 2)
        } else {
            (from, to, end)
        };
        self.colored.push((start..from, Kind::String));
        self.quoted(from..to);
        self.colored.push((to..end, Kind::String));
        self.emit(start, end, T::Str, Last::Operand);
        self.pos = end;
    }

    /// A string without interpolations, from `start` to `end`.
    fn literal(&mut self, start: usize, end: usize, mode: Mode) {
        let from = start + if mode == Mode::DollarSlashy { 2 } else { 1 };
        self.colored.push((start..from, Kind::String));
        let to = end - closer_len(self.b, end, mode);
        self.content(from..to, mode);
        self.colored.push((to..end, Kind::String));
        self.emit(start, end, T::Str, Last::Operand);
        self.pos = end;
    }

    /// The text of a string that can hold interpolations, from `from`,
    /// after `start`. `first` says whether it starts at `start`, rather
    /// than going on after an interpolation.
    fn gstring(&mut self, start: usize, from: usize, mode: Mode, first: bool) {
        let stop = self.scan(from, mode);
        self.piece(start, from, mode, first, stop);
    }

    /// The piece of a string from `start` to `stop`.
    fn piece(&mut self, start: usize, from: usize, mode: Mode, first: bool, stop: Stop) {
        self.colored.push((start..from, Kind::String));
        match stop {
            Stop::End(end) => {
                let to = end - closer_len(self.b, end, mode);
                self.content(from..to, mode);
                self.colored.push((to..end, Kind::String));
                self.finish(start, end, first);
            }
            Stop::Unclosed { end, alt: _ } => {
                self.content(from..end, mode);
                self.finish(start, end, first);
            }
            Stop::Dollar(d) => {
                self.content(from..d, mode);
                self.colored.push((d..d + 1, Kind::Punctuation));
                let t = if first { T::StrBegin } else { T::StrPart };
                self.emit(start, d + 1, t, Last::Other);
                if first {
                    self.modes.push(self.mode);
                    self.mode = mode;
                }
                self.pos = d + 1;
                self.interpolation();
            }
        }
    }

    fn finish(&mut self, start: usize, end: usize, first: bool) {
        let t = if first { T::Str } else { T::StrEnd };
        self.emit(start, end, t, Last::Operand);
        self.pos = end;
        if !first {
            self.mode = self.modes.pop().unwrap_or(Mode::Code);
        }
    }

    /// Go on with the string we're in, after an interpolation.
    fn string_body(&mut self) {
        let start = self.pos;
        self.gstring(start, start, self.mode, false);
    }

    /// What follows the `$` of an interpolation: code between braces, or
    /// a name and a path of names after `.`s, as in `$a.b.c`.
    fn interpolation(&mut self) {
        let start = self.pos;
        if self.at(start) == Some(b'{') {
            // The braces go back to the string's mode when they close.
            self.parens.push(Paren {
                open: b'{',
                after_try: false,
            });
            self.emit(start, start + 1, T::Open(b'{'), Last::Other);
            self.modes.push(self.mode);
            self.mode = Mode::Code;
            self.pos = start + 1;
            return;
        }
        let n = gstring_ident_len(&self.text[start..]);
        if n == 0 {
            // An error, unless the string is slashy, where a `$` before
            // anything else is text.
            return;
        }
        self.emit(start, start + n, T::Name, Last::Operand);
        self.pos = start + n;
        while self.at(self.pos) == Some(b'.') {
            let n = gstring_ident_len(&self.text[self.pos + 1..]);
            if n == 0 {
                break;
            }
            let dot = self.pos;
            self.emit(dot, dot + 1, T::Dot, Last::Other);
            self.emit(dot + 1, dot + 1 + n, T::Name, Last::Other);
            self.pos = dot + 1 + n;
        }
    }

    /// Whether a `$` before `i` starts an interpolation in a slashy or a
    /// dollar-slashy string: before a `{` or a letter.
    fn interpolates(&self, i: usize) -> bool {
        match self.at(i) {
            Some(b'{') => true,
            Some(b'$') | None => false,
            Some(_) => gstring_ident_len(&self.text[i..]) > 0,
        }
    }

    /// Whether the `q` at `i` starts the closing quotes of a string
    /// between three of them. In a run of up to five quotes, the last
    /// three close it, and in a longer run, the first three.
    fn closes_triple(&self, i: usize, q: u8) -> bool {
        let la = |n: usize| self.at(i + n) == Some(q);
        !(!la(1) || !la(2) || la(3) && (!la(4) || !la(5)))
    }

    /// Skip a backslash and what it escapes, or the character after it,
    /// which is an error.
    fn escape_end(&self, i: usize) -> usize {
        match self.at(i + 1) {
            None => i + 1,
            Some(b'\r') if self.at(i + 2) == Some(b'\n') => i + 3,
            Some(_) => i + 1 + self.char_len(i + 1),
        }
    }

    /// Where the text of a string between `'`s ends, after its opening
    /// quote, and where its closing quote ends. One without its closing
    /// quote ends with its line.
    fn sq_end(&self, mut i: usize) -> (usize, usize) {
        while i < self.b.len() {
            match self.b[i] {
                b'\'' => return (i, i + 1),
                b'\n' | b'\r' => return (i, i),
                b'\\' => i = self.escape_end(i),
                _ => i += 1,
            }
        }
        (self.b.len(), self.b.len())
    }

    fn tsq_end(&self, mut i: usize) -> (usize, usize) {
        while i < self.b.len() {
            match self.b[i] {
                b'\'' if self.closes_triple(i, b'\'') => return (i, i + 3),
                b'\\' => i = self.escape_end(i),
                _ => i += 1,
            }
        }
        (self.b.len(), self.b.len())
    }

    /// Scan the text of a string in `mode` from `i`.
    fn scan(&self, mut i: usize, mode: Mode) -> Stop {
        let b = self.b;
        let mut alt = None;
        while i < b.len() {
            let c = b[i];
            match mode {
                Mode::Dq => match c {
                    b'"' => return Stop::End(i + 1),
                    b'\n' | b'\r' => return Stop::Unclosed { end: i, alt },
                    b'$' => return Stop::Dollar(i),
                    b'\\' => {
                        i = self.escape_end(i);
                        continue;
                    }
                    _ => {}
                },
                Mode::Tdq => match c {
                    b'"' if self.closes_triple(i, b'"') => return Stop::End(i + 3),
                    b'$' => return Stop::Dollar(i),
                    b'\\' => {
                        i = self.escape_end(i);
                        continue;
                    }
                    _ => {}
                },
                Mode::Slashy => match c {
                    b'/' => return Stop::End(i + 1),
                    b'$' if self.at(i + 1) == Some(b'/') => return Stop::End(i + 2),
                    b'$' if self.interpolates(i + 1) => return Stop::Dollar(i),
                    b'\\' if self.at(i + 1) == Some(b'/') => {
                        alt = Some((i + 2, false));
                        i += 2;
                        continue;
                    }
                    0 => return Stop::Unclosed { end: i, alt },
                    _ => {}
                },
                Mode::DollarSlashy => match c {
                    b'/' if self.at(i + 1) == Some(b'$') => return Stop::End(i + 2),
                    b'$' => match self.at(i + 1) {
                        Some(b'$') => {
                            if self.interpolates(i + 2) {
                                alt = Some((i + 1, true));
                            }
                            i += 2;
                            continue;
                        }
                        // `$/$` is an escape, unless a `$` comes before
                        // it. Then `$/` can't be one either, since a `$`
                        // follows it, and `/$` ends the string.
                        Some(b'/') if self.at(i + 2) == Some(b'$') => {
                            if b[i - 1] == b'$' {
                                i += 1;
                            } else {
                                alt = Some((i + 3, false));
                                i += 3;
                            }
                            continue;
                        }
                        Some(b'/') => {
                            i += 2;
                            continue;
                        }
                        _ if self.interpolates(i + 1) => return Stop::Dollar(i),
                        _ => {}
                    },
                    0 => return Stop::Unclosed { end: i, alt },
                    _ => {}
                },
                Mode::Code => return Stop::End(i),
            }
            i += 1;
        }
        Stop::Unclosed { end: b.len(), alt }
    }

    /// Color the text of a string in `mode`, with its escapes.
    fn content(&mut self, r: Range<usize>, mode: Mode) {
        match mode {
            Mode::Dq | Mode::Tdq => self.quoted(r),
            Mode::Slashy | Mode::DollarSlashy | Mode::Code => {
                let b = self.b;
                let mut plain = r.start;
                let mut i = r.start;
                while i < r.end {
                    let n = match (mode, b[i], b.get(i + 1), b.get(i + 2)) {
                        (Mode::Slashy, b'\\', Some(b'/'), _) => 2,
                        (Mode::DollarSlashy, b'$', Some(b'$'), _) => 2,
                        (Mode::DollarSlashy, b'$', Some(b'/'), Some(b'$')) => 3,
                        (Mode::DollarSlashy, b'$', Some(b'/'), _) => 2,
                        _ => 0,
                    };
                    // The `/` of a `\/` can end a slashy string.
                    if n == 0 || i + n > r.end {
                        i += 1;
                        continue;
                    }
                    self.colored.push((plain..i, Kind::String));
                    self.colored.push((i..i + n, Kind::Escape));
                    i += n;
                    plain = i;
                }
                self.colored.push((plain..r.end, Kind::String));
            }
        }
    }

    /// Color the text of a quoted string, with its escapes.
    fn quoted(&mut self, r: Range<usize>) {
        for (part, p) in Part::lexer(&self.text[r.clone()]).spanned() {
            let kind = match part {
                Ok(Part::Escape) => Kind::Escape,
                _ => Kind::String,
            };
            self.colored
                .push((r.start + p.start..r.start + p.end, kind));
        }
    }
}

/// The pieces of a quoted string. A backslash before anything else is an
/// error, which we leave plain.
#[derive(Logos, Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    #[regex(r#"\\([btnfrs"'\\$]|[0-3][0-7]?[0-7]?|[4-7][0-7]?|\r\n|\r|\n|u[0-9a-fA-F]{4})"#)]
    Escape,
    #[regex(r"[^\\]+", allow_greedy = true)]
    Text,
}

/// The length of the closing delimiter of a string in `mode` that ends at
/// `end`.
fn closer_len(b: &[u8], end: usize, mode: Mode) -> usize {
    match mode {
        Mode::Dq => 1,
        Mode::Tdq => 3,
        Mode::Slashy if end >= 2 && b[end - 2] == b'$' => 2,
        Mode::Slashy => 1,
        Mode::DollarSlashy => 2,
        Mode::Code => 0,
    }
}

fn line_break_end(b: &[u8], i: usize) -> usize {
    if b[i] == b'\r' && b.get(i + 1) == Some(&b'\n') {
        i + 2
    } else {
        i + 1
    }
}

fn line_end(b: &[u8], i: usize) -> usize {
    b[i..]
        .iter()
        .position(|&c| c == b'\n' || c == b'\r')
        .map_or(b.len(), |n| i + n)
}

/// The end of the digits at `i` that `ok` takes, with underscores
/// between them but not after them, or `None` if there are none.
fn digits(b: &[u8], i: usize, ok: fn(u8) -> bool) -> Option<usize> {
    if !b.get(i).is_some_and(|&c| ok(c)) {
        return None;
    }
    let mut end = i + 1;
    let mut j = i + 1;
    while let Some(&c) = b.get(j) {
        if ok(c) {
            end = j + 1;
        } else if c != b'_' {
            break;
        }
        j += 1;
    }
    Some(end)
}

fn decimal(c: u8) -> bool {
    c.is_ascii_digit()
}

fn hex(c: u8) -> bool {
    c.is_ascii_hexdigit()
}

fn octal(c: u8) -> bool {
    (b'0'..=b'7').contains(&c)
}

fn binary(c: u8) -> bool {
    c == b'0' || c == b'1'
}

/// An exponent such as `e+10` at `i`, or `p-3` for hexadecimal numbers.
fn exponent(b: &[u8], i: usize, letters: &[u8]) -> Option<usize> {
    if !b.get(i).is_some_and(|c| letters.contains(c)) {
        return None;
    }
    let sign = usize::from(matches!(b.get(i + 1), Some(b'+' | b'-')));
    digits(b, i + 1 + sign, decimal)
}

/// The end of the number at `start`, which is a digit, or a `.` and a
/// digit. ANTLR takes the longest of the ways that `IntegerLiteral` and
/// `FloatingPointLiteral` can match, so this does too.
fn number_end(b: &[u8], start: usize) -> usize {
    let suffix = |end: usize, letters: &[u8]| {
        if b.get(end).is_some_and(|c| letters.contains(c)) {
            end + 1
        } else {
            end
        }
    };
    let int = b"lLiIgG";
    let float = b"fFdDgG";
    let mut ends = Vec::new();
    let lead = digits(b, start, decimal);
    if b[start] == b'0' {
        ends.push(suffix(start + 1, int));
        if matches!(b.get(start + 1), Some(b'x' | b'X')) {
            let hex_digits = digits(b, start + 2, hex);
            if let Some(e) = hex_digits {
                ends.push(suffix(e, int));
            }
            // Hexadecimal floating point numbers need an exponent.
            let point = match hex_digits {
                Some(e) if b.get(e) == Some(&b'.') => digits(b, e + 1, hex).or(Some(e + 1)),
                Some(e) => Some(e),
                None if b.get(start + 2) == Some(&b'.') => digits(b, start + 3, hex),
                None => None,
            };
            if let Some(e) = point.and_then(|e| exponent(b, e, b"pP")) {
                ends.push(suffix(e, float));
            }
        }
        if matches!(b.get(start + 1), Some(b'b' | b'B'))
            && let Some(e) = digits(b, start + 2, binary)
        {
            ends.push(suffix(e, int));
        }
        let mut i = start + 1;
        while b.get(i) == Some(&b'_') {
            i += 1;
        }
        if let Some(e) = digits(b, i, octal) {
            ends.push(suffix(e, int));
        }
        // Other digits after a `0` make an invalid octal number.
        let n = b[start + 1..]
            .iter()
            .take_while(|c| c.is_ascii_digit())
            .count();
        if n > 0 {
            ends.push(suffix(start + 1 + n, int));
        }
    } else if let Some(e) = lead {
        ends.push(suffix(e, int));
    }
    // Floating point numbers.
    let fraction = match lead {
        Some(e) if b.get(e) == Some(&b'.') => digits(b, e + 1, decimal),
        None => digits(b, start + 1, decimal),
        Some(_) => None,
    };
    if let Some(e) = fraction {
        let e = exponent(b, e, b"eE").unwrap_or(e);
        ends.push(suffix(e, float));
    }
    if let Some(e) = lead {
        if let Some(x) = exponent(b, e, b"eE") {
            ends.push(suffix(x, float));
        }
        if b.get(e).is_some_and(|c| float.contains(c)) {
            ends.push(e + 1);
        }
    }
    let end = ends.into_iter().max().unwrap_or(start + 1);
    // A number that ends with an underscore is an error, but the
    // underscore is still part of it.
    if b.get(end) == Some(&b'_') {
        end + 1
    } else {
        end
    }
}

/// What comes next in the name of an annotation, as in `@a.b.C`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Annotation {
    Name,
    Dot,
}

/// A bracket we're inside of, in `Words`.
struct Frame {
    open: u8,
    /// The parentheses after `if`, `while` or `for`, which a statement
    /// follows.
    cond: bool,
    /// The body of a switch expression, where `yield` is a keyword.
    switch: bool,
    /// The body of an async closure, where `defer` is a keyword.
    is_async: bool,
    /// The arguments of an annotation, where a keyword before `=` names
    /// an element.
    annotation: bool,
}

/// Decides what each word is, from the tokens around it.
struct Words<'a> {
    text: &'a str,
    toks: &'a [Tok],
    kinds: Vec<Option<Kind>>,
    stack: Vec<Frame>,
    /// Whether the token we're at starts a statement.
    statement: bool,
    /// Whether the word before a `:` started a statement, so that the
    /// `:` ends a label.
    label: bool,
    /// The depth of the brackets that a `case` label is at, until its
    /// `:` or `->`.
    case: Option<usize>,
    /// Whether the next `(` holds the condition of `if`, `while` or
    /// `for`.
    cond: bool,
    /// The `{` that opens the body of a switch expression.
    switch_brace: Option<usize>,
    /// The `{` that opens the body of an async closure.
    async_brace: Option<usize>,
    /// Whether the next name is a member's, after a `.` or the like.
    member: bool,
    /// How deep we are in the type arguments after a `.`, as in
    /// `a.<T>b()`.
    type_args: usize,
    annotation: Option<Annotation>,
}

impl<'a> Words<'a> {
    fn t(&self, i: Option<usize>) -> Option<T> {
        self.toks.get(i?).map(|t| t.t)
    }

    fn slice(&self, i: Option<usize>) -> &'a str {
        let text: &'a str = self.text;
        i.and_then(|i| self.toks.get(i))
            .map_or("", |t| &text[t.r.clone()])
    }

    fn is_word(&self, i: Option<usize>, w: &str) -> bool {
        self.t(i) == Some(T::Word) && self.slice(i) == w
    }

    fn is_op(&self, i: Option<usize>, op: &str) -> bool {
        self.t(i) == Some(T::Op) && self.slice(i) == op
    }

    fn next(&self, i: usize) -> Option<usize> {
        (i + 1 < self.toks.len()).then_some(i + 1)
    }

    fn prev(&self, i: usize) -> Option<usize> {
        i.checked_sub(1)
    }

    /// The next token that isn't a line break.
    fn next_nl(&self, i: usize) -> Option<usize> {
        (i + 1..self.toks.len()).find(|&j| self.toks[j].t != T::Nl)
    }

    /// The token before that isn't a line break.
    fn prev_nl(&self, i: usize) -> Option<usize> {
        (0..i).rev().find(|&j| self.toks[j].t != T::Nl)
    }

    /// Whether the token at `i` is a word that can be a name: one that
    /// isn't a keyword, or that the parser takes as a name too.
    fn name_like(&self, i: Option<usize>) -> bool {
        let w = self.slice(i);
        self.t(i) == Some(T::Word)
            && (CONTEXTUAL.contains(&w) || !is_keyword(w) && !LITERALS.contains(&w))
    }

    /// Whether the token at `i` ends a value, such as a name, a literal
    /// or a `)`.
    fn value_end(&self, i: Option<usize>) -> bool {
        match self.t(i) {
            Some(T::Word) => {
                i.is_some_and(|i| self.kinds[i] == Some(Kind::Identifier))
                    || matches!(self.slice(i), "this" | "super" | "true" | "false" | "null")
            }
            Some(T::Name | T::Number | T::Str | T::StrEnd | T::Close(_)) => true,
            _ => false,
        }
    }

    /// Whether an expression can start with the token at `i`.
    fn expression_start(&self, i: Option<usize>) -> bool {
        match self.t(i) {
            Some(T::Word) => {
                let w = self.slice(i);
                self.name_like(i)
                    || LITERALS.contains(&w)
                    || PRIMITIVES.contains(&w)
                    || matches!(w, "this" | "super" | "new" | "switch" | "void")
            }
            Some(T::Number | T::Str | T::StrBegin | T::Open(_)) => true,
            Some(T::Op) => matches!(self.slice(i), "!" | "~" | "+" | "-" | "++" | "--"),
            _ => false,
        }
    }

    /// The bracket that closes the one at `i`.
    fn matching(&self, i: usize) -> Option<usize> {
        let mut depth = 0usize;
        for (j, tok) in self.toks.iter().enumerate().skip(i) {
            match tok.t {
                T::Open(_) => depth += 1,
                T::Close(_) => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return Some(j);
                    }
                }
                _ => {}
            }
        }
        None
    }

    fn run(&mut self) {
        for i in 0..self.toks.len() {
            let t = self.toks[i].t;
            let statement = std::mem::replace(&mut self.statement, false);
            let label = std::mem::replace(&mut self.label, false);
            let cond = std::mem::replace(&mut self.cond, false);
            let annotation = self.annotation.take();
            let member = self.member && self.type_args == 0;
            if !matches!(t, T::Nl | T::Word | T::At) && member {
                self.member = false;
            }
            let kind = match t {
                T::Word => {
                    let kind = self.word(i, statement, annotation, member);
                    if member {
                        self.member = false;
                    }
                    Some(kind)
                }
                T::Fixed => Some(Kind::Keyword),
                T::Name => Some(Kind::Identifier),
                T::Str | T::StrBegin | T::StrPart | T::StrEnd => None,
                T::Number => Some(Kind::Number),
                T::Nl => {
                    self.statement = true;
                    None
                }
                T::Op => {
                    let op = self.slice(Some(i));
                    if self.type_args > 0 {
                        match op {
                            "<" => self.type_args += 1,
                            ">" => self.type_args -= 1,
                            _ => {}
                        }
                    } else if member && op == "<" {
                        self.member = true;
                        self.type_args = 1;
                    }
                    Some(Kind::Operator)
                }
                T::Arrow => {
                    if self.case == Some(self.stack.len()) {
                        self.case = None;
                    }
                    self.statement = true;
                    Some(Kind::Operator)
                }
                T::Selector => {
                    self.member = true;
                    Some(Kind::Operator)
                }
                T::ColonColon => {
                    self.member = true;
                    Some(Kind::Punctuation)
                }
                T::Dot => {
                    if annotation == Some(Annotation::Dot) && self.annotation_part(self.next(i)) {
                        self.annotation = Some(Annotation::Name);
                        Some(Kind::Attribute)
                    } else {
                        self.member = true;
                        Some(Kind::Punctuation)
                    }
                }
                T::Colon => {
                    if self.case == Some(self.stack.len()) {
                        self.case = None;
                        self.statement = true;
                    } else if label || self.is_word(self.prev(i), "default") {
                        self.statement = true;
                    }
                    Some(Kind::Punctuation)
                }
                T::Semi => {
                    self.statement = true;
                    self.case = None;
                    Some(Kind::Punctuation)
                }
                T::Comma | T::Punct => Some(Kind::Punctuation),
                T::Open(b) => {
                    if b == b'{' {
                        self.statement = true;
                    }
                    self.stack.push(Frame {
                        open: b,
                        cond: cond && b == b'(',
                        switch: self.switch_brace == Some(i),
                        is_async: self.async_brace == Some(i),
                        annotation: annotation == Some(Annotation::Dot) && b == b'(',
                    });
                    Some(Kind::Punctuation)
                }
                T::Close(b) => {
                    let open = match b {
                        b')' => b'(',
                        b']' => b'[',
                        _ => b'{',
                    };
                    // A bracket that matches none we're in changes
                    // nothing. Only code with errors has one.
                    if let Some(at) = self.stack.iter().rposition(|f| f.open == open) {
                        self.statement = b == b'}' || self.stack[at].cond;
                        self.stack.truncate(at);
                        if self.case.is_some_and(|d| d > at) {
                            self.case = None;
                        }
                    }
                    Some(Kind::Punctuation)
                }
                T::At => Some(self.at(i)),
            };
            self.kinds[i] = kind;
        }
    }

    /// The color of an `@`.
    fn at(&mut self, i: usize) -> Kind {
        // `a.@b` reads the field `b` rather than the property.
        if matches!(self.t(self.prev_nl(i)), Some(T::Dot | T::Selector)) {
            self.member = true;
            return Kind::Operator;
        }
        if self.is_word(self.next(i), "interface") {
            return Kind::Keyword;
        }
        self.annotation = Some(Annotation::Name);
        Kind::Attribute
    }

    /// Whether the token at `i` can be part of the name of an annotation.
    /// Package names can have `def`, `in`, `as` and `trait` in them.
    fn annotation_part(&self, i: Option<usize>) -> bool {
        self.name_like(i) || matches!(self.slice(i), "def") && self.t(i) == Some(T::Word)
    }

    /// The color of the word at `i`.
    fn word(
        &mut self,
        i: usize,
        statement: bool,
        annotation: Option<Annotation>,
        member: bool,
    ) -> Kind {
        let w = self.slice(Some(i));
        if member {
            // `outer.new Inner()` makes an inner class of `outer`. Any
            // other word after a `.` is the name of a member.
            let creates = matches!(self.t(self.next_nl(i)), Some(T::Word | T::At))
                || self.is_op(self.next_nl(i), "<");
            if w == "new" && self.t(self.prev_nl(i)) == Some(T::Dot) && creates {
                return Kind::Keyword;
            }
            return Kind::Identifier;
        }
        if annotation == Some(Annotation::Name) && self.annotation_part(Some(i)) {
            self.annotation = Some(Annotation::Dot);
            return Kind::Attribute;
        }
        let keyword = is_keyword(w);
        let literal = LITERALS.contains(&w);
        if !keyword && !literal {
            self.label = statement;
            return Kind::Identifier;
        }
        if self.key(i) || self.qualified_name(i, w) {
            return Kind::Identifier;
        }
        if literal {
            return Kind::Constant;
        }
        if CONTEXTUAL.contains(&w) {
            self.label = statement;
            return if self.contextual(i, w, statement) {
                Kind::Keyword
            } else {
                Kind::Identifier
            };
        }
        match w {
            "if" | "while" | "for" | "synchronized" => self.cond = true,
            "else" | "do" | "try" | "finally" => self.statement = true,
            "case" => self.case = Some(self.stack.len()),
            "switch" => self.switch(i, statement),
            _ => {}
        }
        Kind::Keyword
    }

    /// Whether the keyword at `i` is the key of a map entry, as in
    /// `[class: 1]`, of a named argument, as in `f(in: 1)` and `f in: 1`,
    /// or the name of an element of an annotation, as in `@A(if = 1)`.
    fn key(&self, i: usize) -> bool {
        let next = self.next(i);
        let prev = self.prev_nl(i);
        if self.case == Some(self.stack.len()) {
            return false;
        }
        let after = matches!(self.t(prev), Some(T::Open(b'[' | b'(') | T::Comma));
        if self.t(next) == Some(T::Colon) {
            // The first named argument of a command, as in `f in: 1`,
            // follows the name of the method on the same line.
            return after || self.value_end(self.prev(i));
        }
        self.is_op(next, "=") && after && self.stack.last().is_some_and(|f| f.annotation)
    }

    /// Whether the keyword at `i` is the first name in a `package` or an
    /// `import`, which can be `def`, `in`, `as` or `trait`.
    fn qualified_name(&self, i: usize, w: &str) -> bool {
        let keyword = |i: Option<usize>, w: &str| {
            self.is_word(i, w) && i.is_some_and(|i| self.kinds[i] == Some(Kind::Keyword))
        };
        let prev = self.prev(i);
        let import = keyword(prev, "import");
        let after_static =
            keyword(prev, "static") && keyword(prev.and_then(|p| self.prev(p)), "import");
        if import && (w == "static" || w == "module" && self.name_like(self.next(i))) {
            return false;
        }
        import || after_static || keyword(prev, "package")
    }

    /// Whether the contextual keyword `w` at `i` is a keyword.
    fn contextual(&mut self, i: usize, w: &str, statement: bool) -> bool {
        let next = self.next(i);
        match w {
            "as" => {
                self.value_end(self.prev_nl(i))
                    && matches!(self.t(next), Some(T::Word | T::Open(b'(') | T::At))
            }
            "in" => self.value_end(self.prev_nl(i)) && self.expression_start(self.next_nl(i)),
            "trait" | "record" => !self.value_end(self.prev(i)) && self.name_like(next),
            "permits" => {
                (self.value_end(self.prev(i)) || self.is_op(self.prev(i), ">"))
                    && self.name_like(next)
            }
            "sealed" => {
                self.t(next) == Some(T::At)
                    || self.t(next) == Some(T::Word)
                        && (MODIFIERS.contains(&self.slice(next))
                            || matches!(
                                self.slice(next),
                                "class" | "interface" | "enum" | "trait" | "record"
                            ))
            }
            "module" => self.is_word(self.prev(i), "import") && self.name_like(next),
            "var" | "val" => self.declaration(i),
            "yield" => {
                self.is_word(self.next_nl(i), "return")
                    || statement
                        && self.stack.iter().any(|f| f.switch)
                        && self.expression_start(next)
            }
            // The operand of a cast, as in `(T) await x`, can't be an
            // async closure or an `await`.
            "async" | "await" if !statement && self.t(self.prev(i)) == Some(T::Close(b')')) => {
                false
            }
            "async" => self.async_closure(i),
            "await" => {
                let n = self.next_nl(i);
                self.expression_start(n)
                    && !(self.t(n) == Some(T::Open(b'('))
                        && self.t(n.and_then(|n| self.next(n))) == Some(T::Close(b')')))
            }
            "defer" => {
                statement
                    && self.stack.iter().any(|f| f.is_async)
                    && self.expression_start(self.next_nl(i))
            }
            _ => false,
        }
    }

    /// Whether the `var` or `val` at `i` declares a variable, as a
    /// modifier before its name, its type or another modifier, or before
    /// the names in parentheses of a multiple assignment.
    fn declaration(&self, i: usize) -> bool {
        let next = self.next(i);
        match self.t(next) {
            Some(T::Word) => {
                let w = self.slice(next);
                // In `val in xs` and `val as T`, `val` is the name.
                let operator = match w {
                    "in" => self.expression_start(next.and_then(|n| self.next_nl(n))),
                    "as" => matches!(
                        self.t(next.and_then(|n| self.next(n))),
                        Some(T::Word | T::Open(b'(') | T::At)
                    ),
                    _ => false,
                };
                !operator
                    && (self.name_like(next)
                        || MODIFIERS.contains(&w)
                        || PRIMITIVES.contains(&w)
                        || w == "final")
            }
            Some(T::Open(b'(')) => {
                let close = next.and_then(|n| self.matching(n));
                self.is_op(close.and_then(|c| self.next(c)), "=")
            }
            Some(T::At) => true,
            _ => false,
        }
    }

    /// Whether the `async` at `i` starts an async closure or lambda, and
    /// if so, which `{` opens its body.
    fn async_closure(&mut self, i: usize) -> bool {
        let n = self.next_nl(i);
        match self.t(n) {
            Some(T::Open(b'{')) => {
                self.async_brace = n;
                true
            }
            Some(T::Open(b'(')) => {
                let close = n.and_then(|n| self.matching(n));
                let arrow = close.and_then(|c| self.next_nl(c));
                if self.t(arrow) != Some(T::Arrow) {
                    return false;
                }
                let body = arrow.and_then(|a| self.next_nl(a));
                if self.t(body) == Some(T::Open(b'{')) {
                    self.async_brace = body;
                }
                true
            }
            _ => false,
        }
    }

    /// Find the body of the `switch` at `i`, if it's a switch expression.
    /// A `switch` that doesn't start a statement is one. So is one whose
    /// labels end with `->` or list values after commas, which a switch
    /// statement can't have.
    fn switch(&mut self, i: usize, statement: bool) {
        self.cond = true;
        let paren = self.next_nl(i);
        if self.t(paren) != Some(T::Open(b'(')) {
            return;
        }
        let brace = paren
            .and_then(|p| self.matching(p))
            .and_then(|c| self.next_nl(c));
        let Some(brace) = brace.filter(|&b| self.toks[b].t == T::Open(b'{')) else {
            return;
        };
        if !statement || self.expression_labels(brace) {
            self.switch_brace = Some(brace);
        }
    }

    fn expression_labels(&self, brace: usize) -> bool {
        let mut depth = 0;
        let mut label = false;
        for j in brace + 1..self.toks.len() {
            let t = self.toks[j].t;
            match t {
                T::Open(_) => depth += 1,
                T::Close(_) if depth == 0 => return false,
                T::Close(_) => depth -= 1,
                _ if depth > 0 => {}
                T::Word if matches!(self.slice(Some(j)), "case" | "default") => label = true,
                T::Arrow if label => return true,
                T::Comma if label => return true,
                T::Colon | T::Semi | T::Nl => label = false,
                _ => {}
            }
        }
        false
    }
}

pub fn lex(text: &str, out: &mut Tokens) {
    let b = text.as_bytes();
    let mut colored = Vec::new();
    // A script can start with `#!` lines, which the lexer skips.
    let mut start = 0;
    if b.starts_with(b"#!") {
        start = line_end(b, 0);
        colored.push((0..start, Kind::Comment));
        while start < b.len() && b[line_break_end(b, start)..].starts_with(b"#!") {
            let line = line_break_end(b, start);
            start = line_end(b, line);
            colored.push((line..start, Kind::Comment));
        }
    }
    let mut scanner = Scanner {
        text,
        b,
        pos: start,
        mode: Mode::Code,
        modes: Vec::new(),
        parens: Vec::new(),
        last: Last::Other,
        after_try: false,
        unclosed_slashy: false,
        toks: Vec::new(),
        colored,
    };
    scanner.run();
    let toks = scanner.toks;
    let mut words = Words {
        text,
        toks: &toks,
        kinds: vec![None; toks.len()],
        stack: Vec::new(),
        statement: true,
        label: false,
        case: None,
        cond: false,
        switch_brace: None,
        async_brace: None,
        member: false,
        type_args: 0,
        annotation: None,
    };
    words.run();
    let mut colored = scanner.colored;
    for (tok, kind) in toks.iter().zip(words.kinds) {
        if let Some(kind) = kind {
            colored.push((tok.r.clone(), kind));
        }
    }
    colored.sort_by_key(|(r, _)| r.start);
    for (r, kind) in colored {
        out.push(r, kind);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(text: &str) -> Vec<(&str, Kind)> {
        let mut out = Tokens::default();
        lex(text, &mut out);
        out.colored(text)
    }

    fn kinds_of(text: &str, kind: Kind) -> Vec<&str> {
        tokens(text)
            .into_iter()
            .filter(|&(_, k)| k == kind)
            .map(|(t, _)| t)
            .collect()
    }

    fn identifiers(text: &str) -> Vec<&str> {
        let mut out = Tokens::default();
        lex(text, &mut out);
        out.identifiers(text)
    }

    /// The keywords in `text`, as one string.
    fn keywords(text: &str) -> String {
        kinds_of(text, Kind::Keyword).join(" ")
    }

    #[test]
    fn lexes_a_class() {
        use Kind::*;
        assert_eq!(
            tokens("class A<T> extends B { def x = 0x1F; String s() { return null } }"),
            [
                ("class", Keyword),
                ("<", Operator),
                (">", Operator),
                ("extends", Keyword),
                ("{", Punctuation),
                ("def", Keyword),
                ("=", Operator),
                ("0x1F", Number),
                (";", Punctuation),
                ("()", Punctuation),
                ("{", Punctuation),
                ("return", Keyword),
                ("null", Constant),
                ("}", Punctuation),
                ("}", Punctuation),
            ]
        );
        assert_eq!(
            identifiers("class A<T> extends B { def x; String s() {} }"),
            ["A", "T", "B", "x", "String", "s"]
        );
    }

    #[test]
    fn keywords_and_literals() {
        assert_eq!(
            keywords("goto const threadsafe this super instanceof strictfp String $x _y"),
            "goto const threadsafe this super instanceof strictfp"
        );
        assert_eq!(
            kinds_of("true false null", Kind::Constant),
            ["true", "false", "null"]
        );
        assert_eq!(
            identifiers("$x _y café x$1 $"),
            ["$x", "_y", "café", "x$1", "$"]
        );
        // `non-sealed` is one token, even before a name.
        assert_eq!(
            tokens("non-sealed class"),
            [("non-sealed", Kind::Keyword), ("class", Kind::Keyword)]
        );
    }

    #[test]
    fn comments() {
        use Kind::*;
        assert_eq!(
            tokens("/* a /* b */ c // d\r\n/** e */ x /*"),
            [
                ("/* a /* b */", Comment),
                ("// d", Comment),
                ("/** e */", Comment),
                ("/*", Comment),
            ]
        );
        assert_eq!(
            tokens("#!/usr/bin/env groovy\n#!more\nclass"),
            [
                ("#!/usr/bin/env groovy", Comment),
                ("#!more", Comment),
                ("class", Keyword)
            ]
        );
    }

    #[test]
    fn strings_and_escapes() {
        use Kind::*;
        assert_eq!(
            tokens(r#"'a\n\t\'\\\0\12\377\400\s\u00e9\$\q' """#),
            [
                ("'a", String),
                // `\400` is `\40` and `0`.
                (r"\n\t\'\\\0\12\377\40", Escape),
                ("0", String),
                ("\\s\\u00e9\\$", Escape),
                ("\\q'", String),
                ("\"\"", String),
            ]
        );
        // A backslash at the end of a line joins the lines.
        assert_eq!(
            tokens("'a\\\nb' 'open\nint"),
            [
                ("'a", String),
                ("\\\n", Escape),
                ("b'", String),
                ("'open", String),
                ("int", Keyword),
            ]
        );
        assert_eq!(
            tokens("'''a ' '' \\''' b''' int"),
            [
                ("'''a ' '' ", String),
                ("\\'", Escape),
                ("'' b'''", String),
                ("int", Keyword),
            ]
        );
        // Without their end, three quotes are an empty string and a quote.
        assert_eq!(
            tokens("'''a' + \"\"\"b\" + 1"),
            [
                ("'''a'", String),
                ("+", Operator),
                ("\"\"\"b\"", String),
                ("+", Operator),
                ("1", Number),
            ]
        );
        // The last three quotes of a run of up to five end the string.
        assert_eq!(tokens("'''a''''' x"), [("'''a'''''", String)]);
        assert_eq!(
            tokens("\"\"\"a\"\"\"\"\" x"),
            [("\"\"\"a\"\"\"\"\"", String)]
        );
    }

    #[test]
    fn gstrings() {
        use Kind::*;
        assert_eq!(
            tokens(r#""a $b.c.d() e ${f("g${h}")} \$i""#),
            [
                ("\"a ", String),
                ("$", Punctuation),
                (".", Punctuation),
                (".", Punctuation),
                ("() e ", String),
                ("${", Punctuation),
                ("(", Punctuation),
                ("\"g", String),
                ("${", Punctuation),
                ("}", Punctuation),
                ("\"", String),
                (")}", Punctuation),
                (" ", String),
                ("\\$", Escape),
                ("i\"", String),
            ]
        );
        assert_eq!(
            identifiers(r#""$b.c.d $class ${x}""#),
            ["b", "c", "d", "class", "x"]
        );
        // A name after `$` can't have a `$` in it, and the path stops
        // before a `.` that a name doesn't follow.
        assert_eq!(identifiers(r#""$a$b $c.1""#), ["a", "b", "c"]);
        assert_eq!(
            tokens("\"\"\"a\n$b \"\" \"\"\"; int"),
            [
                ("\"\"\"a\n", String),
                ("$", Punctuation),
                (" \"\" \"\"\"", String),
                (";", Punctuation),
                ("int", Keyword),
            ]
        );
        // A string between single quotes ends with its line, along with
        // the interpolations in it.
        assert_eq!(
            tokens("\"a $b\nint"),
            [("\"a ", String), ("$", Punctuation), ("int", Keyword)]
        );
    }

    #[test]
    fn slashy_strings() {
        use Kind::*;
        assert_eq!(
            tokens(r"x = /a\/b\d+$/"),
            [
                ("=", Operator),
                ("/a", String),
                (r"\/", Escape),
                (r"b\d+$/", String),
            ]
        );
        assert_eq!(
            tokens("/a $b c/ + 1"),
            [
                ("/a ", String),
                ("$", Punctuation),
                (" c/", String),
                ("+", Operator),
                ("1", Number),
            ]
        );
        // A `$` before anything but a name or `{` is text, and `$/` ends
        // a slashy GString too.
        assert_eq!(identifiers("/$1 $x $/"), ["x"]);
        assert_eq!(kinds_of("/$1 $x $/", String), ["/$1 ", " $/"]);
        // A slashy string can go on for lines.
        assert_eq!(tokens("/a\nb/"), [("/a\nb/", String)]);
    }

    #[test]
    fn division_or_slashy_string() {
        use Kind::*;
        let strings = |text| kinds_of(text, String);
        // After an operand, a `/` divides.
        for text in [
            "a / b / c",
            "f() / 2 / 3",
            "a[0] / 2 / 3",
            "1 / 2 / 3",
            "x++ / 2 / 3",
            "this / 2 / 3",
            "a /= 2 / 3",
        ] {
            assert_eq!(strings(text), [""; 0], "{text}");
        }
        assert_eq!(strings("'a' / 2 / 3"), ["'a'"]);
        assert_eq!(strings("\"$a\" / 2 / 3"), ["\"", "\""]);
        // Elsewhere, it starts a slashy string if one can end.
        assert_eq!(strings("x = /a/"), ["/a/"]);
        assert_eq!(strings("f(/a/, /b/)"), ["/a/", "/b/"]);
        assert_eq!(strings("return /a/"), ["/a/"]);
        assert_eq!(strings("def x = 1\n/ 2 /"), ["/ 2 /"]);
        // Without an end, it divides after all.
        assert_eq!(
            tokens("x = / 2"),
            [("=", Operator), ("/", Operator), ("2", Number)]
        );
        // The `/` of the last `\/` can end it instead.
        assert_eq!(tokens(r"x = /a\/b"), [("=", Operator), (r"/a\/", String)]);
        // `/*` starts a comment, wherever it is.
        assert_eq!(
            tokens("x = /* a */"),
            [("=", Operator), ("/* a */", Comment)]
        );
    }

    #[test]
    fn dollar_slashy_strings() {
        use Kind::*;
        assert_eq!(
            tokens("$/a $$ $/ $/$ / \\d $b ${c}/$ + 1"),
            [
                ("$/a ", String),
                ("$$", Escape),
                (" ", String),
                ("$/", Escape),
                (" ", String),
                ("$/$", Escape),
                (" / \\d ", String),
                ("$", Punctuation),
                (" ", String),
                ("${", Punctuation),
                ("}", Punctuation),
                ("/$", String),
                ("+", Operator),
                ("1", Number),
            ]
        );
        // Without its end, or without anything in it, `$` is a name.
        assert_eq!(identifiers("$/2"), ["$"]);
        assert_eq!(identifiers("$//$ x"), ["$"]);
        // Without its end, a `$$` before a name can be a `$` and an
        // interpolation instead.
        assert_eq!(tokens("$/$$a"), [("$/$", String), ("$", Punctuation)]);
        assert_eq!(identifiers("$/$$a"), ["a"]);
        // After `$$`, neither `$/$` nor `$/` is an escape.
        assert_eq!(
            tokens("$/a$$$/$x"),
            [("$/a", String), ("$$", Escape), ("$/$", String)]
        );
    }

    #[test]
    fn numbers() {
        assert_eq!(
            kinds_of(
                "0 0L 0x1F 0XffL 0b1010 017 0_7 09 1_000_000 1.5e+10f .5 1e5 1f 2d 3G 4.5g 5i \
                 0x1.8p-3 0x.8p1 0x1p3f 1_",
                Kind::Number
            ),
            [
                "0",
                "0L",
                "0x1F",
                "0XffL",
                "0b1010",
                "017",
                "0_7",
                "09",
                "1_000_000",
                "1.5e+10f",
                ".5",
                "1e5",
                "1f",
                "2d",
                "3G",
                "4.5g",
                "5i",
                "0x1.8p-3",
                "0x.8p1",
                "0x1p3f",
                "1_",
            ]
        );
        // A `.` needs digits after it, so these are ranges and members.
        assert_eq!(
            kinds_of("1..2 1.e5 1.foo 1e", Kind::Number),
            ["1", "2", "1", "1", "1"]
        );
        assert_eq!(identifiers("1.e5 1.foo 1e 0x"), ["e5", "foo", "e", "x"]);
    }

    #[test]
    fn operators_and_punctuation() {
        use Kind::*;
        assert_eq!(
            kinds_of(
                "a ?. b *. c ??. d .& e ?: f <=> g =~ h ==~ i ** j **= k ..< l <..< m <.. n \
                 === o !== p ==> q ?= r >>>= s -> t",
                Operator
            ),
            [
                "?.", "*.", "??.", ".&", "?:", "<=>", "=~", "==~", "**", "**=", "..<", "<..<",
                "<..", "===", "!==", "==>", "?=", ">>>=", "->"
            ]
        );
        assert_eq!(
            kinds_of("a :: b ( c ... ) [ d ] { e ; f , g . h : i }", Punctuation),
            [
                "::", "(", "...", ")", "[", "]", "{", ";", ",", ".", ":", "}"
            ]
        );
        assert_eq!(
            tokens("a?[0] !in b !instanceof C a !inx"),
            [
                ("?", Operator),
                ("[", Punctuation),
                ("0", Number),
                ("]", Punctuation),
                ("!", Operator),
                ("in", Keyword),
                ("!", Operator),
                ("instanceof", Keyword),
                ("!", Operator),
            ]
        );
    }

    #[test]
    fn annotations() {
        use Kind::*;
        assert_eq!(
            tokens("@Override @a.b.C(x = 1) @interface E {} x.@f"),
            [
                ("@Override", Attribute),
                ("@a.b.C", Attribute),
                ("(", Punctuation),
                ("=", Operator),
                ("1", Number),
                (")", Punctuation),
                ("@interface", Keyword),
                ("{}", Punctuation),
                (".", Punctuation),
                ("@", Operator),
            ]
        );
        assert_eq!(identifiers("x.@f"), ["x", "f"]);
        // A keyword before `=` in an annotation's arguments names an
        // element.
        assert_eq!(keywords("@A(if = 1, x = new B())"), "new");
    }

    #[test]
    fn members_and_keys() {
        // Any word after a `.` or the like names a member.
        assert_eq!(
            identifiers("a.class b?.in c*.def d.&if e::new f\n  .this g.<T>for"),
            [
                "a", "class", "b", "in", "c", "def", "d", "if", "e", "new", "f", "this", "g", "T",
                "for"
            ]
        );
        // But `outer.new Inner()` makes an inner class.
        assert_eq!(keywords("a.new B() a.new(1)"), "new");
        // Keywords are names as the keys of maps and named arguments.
        assert_eq!(
            identifiers("[class: 1, in: 2] f(def: 3) g if: 4, else: 5"),
            ["class", "in", "f", "def", "g", "if", "else"]
        );
        // But not in labels and conditions.
        assert_eq!(
            keywords("switch (x) { case null: default: }\nx ? this : null"),
            "switch case default this"
        );
        assert_eq!(keywords("switch (x) { case 1, null -> 2 }"), "switch case");
    }

    #[test]
    fn package_and_import() {
        assert_eq!(
            keywords(
                "package in.def\nimport static as.b.C.*\nimport trait.D as E\nimport module a.b"
            ),
            "package import static import as import module"
        );
        assert_eq!(
            identifiers("package in.def\nimport static as.b"),
            ["in", "def", "as", "b"]
        );
        assert_eq!(keywords("a.package instanceof B"), "instanceof");
    }

    #[test]
    fn in_and_as() {
        assert_eq!(
            keywords("for (x in xs) {}\nif (a in [1]) {}\nx as String"),
            "for in if in as"
        );
        assert_eq!(
            identifiers("def in = 1\nf(in)\n{ in -> in.read() }\nin.close()"),
            ["in", "f", "in", "in", "in", "read", "in", "close"]
        );
        assert_eq!(keywords("import a.B as C\nas = 1"), "import as");
    }

    #[test]
    fn var_and_val() {
        assert_eq!(
            keywords("var x = 1\nval y = 2\nfinal var z\nvar (a, b) = c\nfor (var e : es) {}"),
            "var val final var var for var"
        );
        assert_eq!(
            keywords(
                "def val = 1\n{ k, val -> val }\nval.x()\nf(var)\nfor (val in vals) {}\n\
                 val as String\nvar(a, b)"
            ),
            "def for in as"
        );
    }

    #[test]
    fn declarations() {
        assert_eq!(
            keywords(
                "trait T {}\nrecord P(int x) {}\nsealed class S permits A, B {}\n\
                 non-sealed class N {}"
            ),
            "trait record int sealed class permits non-sealed class"
        );
        assert_eq!(
            keywords("def record = 1\nRecord record\nrecord.x()\ntrait = 2\nsealed = 3"),
            "def"
        );
    }

    #[test]
    fn yield_async_await_and_defer() {
        let count = |text, w| {
            kinds_of(text, Kind::Keyword)
                .into_iter()
                .filter(|k| *k == w)
                .count()
        };
        assert_eq!(
            count("def x = switch (y) { case 1 -> { yield 2 } }", "yield"),
            1
        );
        assert_eq!(
            count(
                "switch (y) { case 1 -> 2\ndefault -> { yield 3 } }",
                "yield"
            ),
            1
        );
        assert_eq!(count("x = switch (y) { case 1: yield 2 }", "yield"), 1);
        // A switch statement has no `yield`.
        assert_eq!(count("switch (y) { case 1: yield 2 }", "yield"), 0);
        assert_eq!(count("Thread.yield()\nyield(1)", "yield"), 0);
        assert_eq!(count("yield return 1", "yield"), 1);
        let text = "def t = async { defer { f() }; await t2 }";
        assert_eq!(count(text, "async"), 1);
        assert_eq!(count(text, "defer"), 1);
        assert_eq!(count(text, "await"), 1);
        assert_eq!(count("async (x) -> { defer x }", "defer"), 1);
        let text = "defer { f() }\nasync = 1\nawait()\nl.await()";
        assert_eq!(count(text, "defer"), 0);
        assert_eq!(count(text, "async"), 0);
        assert_eq!(count(text, "await"), 0);
        assert_eq!(count("await(t)\nawait\n  t", "await"), 2);
        assert_eq!(count("x = (T) await(t)\nif (x) await t", "await"), 1);
    }
}
