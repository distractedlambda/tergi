//! A lexer for Scala.
//!
//! It follows the scanner of the Scala 3 compiler, `Scanners.scala`, to
//! find where tokens start and end. That scanner keeps a stack of the
//! regions it's in, so that the code in an interpolation such as
//! `s"${f("a")}"` nests, and so does `Lexer`. It also reads XML literals,
//! which the compiler's parser reads itself.
//!
//! Scala 3 has soft keywords, such as `using`, `inline` and `derives`,
//! which are keywords only where the parser reads them as such, and names
//! elsewhere. So after lexing, `Words` looks at the tokens around each
//! word to decide, the way the parser does, as far as it can without
//! parsing. `dev/reference/scala` checks both against the compiler.

use std::ops::Range;

use logos::Logos;

use super::{Kind, Tokens};

/// What a token is, before we decide which words are keywords.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum T {
    /// An identifier that starts with a letter, `$` or `_`, which may be
    /// a keyword or a soft keyword.
    Word,
    /// An identifier that is never a soft keyword: one after `$` in a
    /// string, as in `s"$x"`, or after the `'` of a quote, as in `'x`.
    Name,
    /// An identifier made of operator characters, or a reserved symbol
    /// such as `=>` or `:`.
    Op,
    /// An identifier in backquotes.
    Backquoted,
    Number,
    /// A string or character literal, or a piece of one. Its colors are
    /// already decided.
    Literal,
    /// The name before an interpolated string, as in `s"..."`.
    Interpolator,
    /// The `'` of a quote, as in `'{ x }`, `'[T]` or `'x`.
    Quote,
    /// The `$` before a name or a block in an interpolated string.
    Dollar,
    /// `(`, `[` or `{`, with its byte.
    Open(u8),
    /// `)`, `]` or `}`, with its byte.
    Close(u8),
    Comma,
    Semi,
    Dot,
    /// The start of an XML literal, whose colors are already decided.
    Xml,
}

#[derive(Debug, Clone, Copy)]
struct Tok {
    start: usize,
    end: usize,
    t: T,
    /// Whether a line starts between the token before and this one, as
    /// the scanner's `isAfterLineEnd` says.
    nl: bool,
}

/// What the lexer is inside of, like the scanner's regions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Region {
    /// `(` or `[`.
    Paren(u8),
    /// `{`, and whether it holds Scala code in an XML literal.
    Brace { xml: bool },
    /// The text of an interpolated string, with its quote character, the
    /// number of quotes around it, and whether its escapes mean nothing,
    /// as with `raw"..."`.
    Str { quote: u8, count: usize, raw: bool },
    /// An XML literal, with the number of elements in it that are open,
    /// whether we're in the attributes of a start tag, and whether its
    /// first element has started.
    Xml {
        depth: usize,
        tag: bool,
        started: bool,
    },
}

/// The reserved words, which the scanner always reads as keywords, apart
/// from `end`, which it reads as one only at the end of a definition.
const KEYWORDS: &[&str] = &[
    "_",
    "abstract",
    "case",
    "catch",
    "class",
    "def",
    "do",
    "else",
    "enum",
    "export",
    "extends",
    "false",
    "final",
    "finally",
    "for",
    "forSome",
    "given",
    "if",
    "implicit",
    "import",
    "lazy",
    "macro",
    "match",
    "new",
    "null",
    "object",
    "override",
    "package",
    "private",
    "protected",
    "return",
    "sealed",
    "super",
    "then",
    "this",
    "throw",
    "trait",
    "true",
    "try",
    "type",
    "val",
    "var",
    "while",
    "with",
    "yield",
];

const LITERALS: &[&str] = &["true", "false", "null"];

/// The symbols that are reserved, rather than names of operators.
const RESERVED_OPS: &[&str] = &[
    ":", "=", "=>", "<-", "<:", ">:", "#", "@", "<%", "=>>", "?=>", "\u{21D2}", "\u{2190}",
];

/// The soft modifiers. `erased` and `tracked` need a language import, but
/// code without it can't have them where a modifier goes either.
const SOFT_MODIFIERS: &[&str] = &[
    "erased",
    "infix",
    "inline",
    "into",
    "opaque",
    "open",
    "tracked",
    "transparent",
];

/// The reserved modifiers.
const MODIFIERS: &[&str] = &[
    "abstract",
    "final",
    "sealed",
    "implicit",
    "lazy",
    "private",
    "protected",
    "override",
];

/// The words that start a definition.
const DEFINITIONS: &[&str] = &[
    "def", "val", "var", "type", "given", "class", "trait", "object", "enum",
];

/// The reserved words that can follow `end` in an end marker.
const END_MARKERS: &[&str] = &[
    "if", "while", "for", "match", "try", "new", "throw", "given", "val", "this",
];

/// `Character.isUnicodeIdentifierStart` for characters other than ASCII.
/// The JDK takes it from Unicode's ID_Start, and adds U+2E2F.
#[derive(Logos, PartialEq)]
enum IdStart {
    #[regex(r"[\p{ID_Start}\u{2E2F}]")]
    Yes,
}

/// `Character.isUnicodeIdentifierPart` for characters other than ASCII:
/// ID_Continue, U+2E2F and the characters that names ignore.
#[derive(Logos, PartialEq)]
enum IdPart {
    #[regex(r"[\p{ID_Continue}\u{2E2F}\p{Cf}\u{80}-\u{9F}]")]
    Yes,
}

/// Math and other symbols, which the scanner reads as operator characters.
#[derive(Logos, PartialEq)]
enum Special {
    #[regex(r"[\p{Sm}\p{So}]")]
    Yes,
}

/// The characters that can start the name of an XML tag.
#[derive(Logos, PartialEq)]
enum XmlStart {
    #[regex(r"[\p{Ll}\p{Lu}\p{Lo}\p{Lt}\p{Nl}_]")]
    Yes,
}

/// The characters that can go on with the name of an XML tag.
#[derive(Logos, PartialEq)]
enum XmlPart {
    #[regex(r"[\p{Ll}\p{Lu}\p{Lo}\p{Lt}\p{Nl}_\p{Mc}\p{Me}\p{Mn}\p{Lm}\p{Nd}.:\-]")]
    Yes,
}

fn one<'s, L>(c: char, buf: &'s mut [u8; 4]) -> bool
where
    L: Logos<'s, Source = str, Extras = ()> + PartialEq,
{
    let mut lex = L::lexer(c.encode_utf8(buf));
    matches!(lex.next(), Some(Ok(_))) && lex.remainder().is_empty()
}

/// `Character.isUnicodeIdentifierStart`.
fn unicode_start(c: char) -> bool {
    if c.is_ascii() {
        return c.is_ascii_alphabetic();
    }
    one::<IdStart>(c, &mut [0; 4])
}

/// `Character.isUnicodeIdentifierPart`, which takes in some control
/// characters.
fn unicode_part(c: char) -> bool {
    if c.is_ascii() {
        return c.is_ascii_alphanumeric()
            || c == '_'
            || matches!(c, '\0'..='\x08' | '\x0E'..='\x1B' | '\x7F');
    }
    one::<IdPart>(c, &mut [0; 4])
}

/// The scanner's `isIdentifierStart`.
fn ident_start(c: char) -> bool {
    c == '_' || c == '$' || unicode_start(c)
}

/// The scanner's `isIdentifierPart`.
fn ident_part(c: char) -> bool {
    c == '$' || unicode_part(c)
}

/// The scanner's `isSpecial`: a math or other symbol.
fn special(c: char) -> bool {
    !c.is_ascii() && one::<Special>(c, &mut [0; 4])
}

/// The scanner's `isOperatorPart`.
fn op_part(c: char) -> bool {
    "~!@#%^*+-<>?:=&|/\\".contains(c) || special(c)
}

/// Whether `c` can start the name of an XML tag. The compiler looks at
/// one UTF-16 unit, so a character outside the BMP can't.
fn xml_start(c: char) -> bool {
    if c.is_ascii() {
        return c.is_ascii_alphabetic() || c == '_';
    }
    c.len_utf16() == 1 && one::<XmlStart>(c, &mut [0; 4])
}

fn xml_part(c: char) -> bool {
    if c.is_ascii() {
        return c.is_ascii_alphanumeric() || "_.:-".contains(c);
    }
    c.len_utf16() == 1 && one::<XmlPart>(c, &mut [0; 4])
}

fn is_keyword(w: &str) -> bool {
    KEYWORDS.contains(&w)
}

/// Whether a byte breaks a line for the scanner's `isAfterLineEnd`. A
/// carriage return on its own doesn't.
fn starts_line(b: u8) -> bool {
    b == b'\n' || b == b'\x0C'
}

struct Lexer<'a> {
    text: &'a str,
    b: &'a [u8],
    pos: usize,
    toks: Vec<Tok>,
    /// Comments and the insides of literals, which get their colors
    /// right away.
    colored: Vec<(Range<usize>, Kind)>,
    stack: Vec<Region>,
    /// Whether a line started since the last token.
    nl: bool,
}

impl<'a> Lexer<'a> {
    fn new(text: &'a str) -> Self {
        Lexer {
            text,
            b: text.as_bytes(),
            pos: 0,
            toks: Vec::new(),
            colored: Vec::new(),
            stack: Vec::new(),
            nl: false,
        }
    }

    fn at(&self, i: usize) -> Option<u8> {
        self.b.get(i).copied()
    }

    fn char_at(&self, i: usize) -> Option<char> {
        self.text.get(i..)?.chars().next()
    }

    fn char_len(&self, i: usize) -> usize {
        self.char_at(i).map_or(1, char::len_utf8)
    }

    fn tok(&mut self, start: usize, end: usize, t: T) {
        let nl = std::mem::take(&mut self.nl);
        self.toks.push(Tok { start, end, t, nl });
    }

    fn color(&mut self, start: usize, end: usize, kind: Kind) {
        if start < end {
            self.colored.push((start..end, kind));
        }
    }

    fn set_top(&mut self, region: Region) {
        if let Some(top) = self.stack.last_mut() {
            *top = region;
        }
    }

    fn run(mut self) -> (Vec<Tok>, Vec<(Range<usize>, Kind)>) {
        // A script that scala-cli or Ammonite runs can start with a `#!`
        // line, which they leave out.
        if self.text.starts_with("#!") {
            let end = self.text.find(['\n', '\r']).unwrap_or(self.text.len());
            self.color(0, end, Kind::Comment);
            self.pos = end;
        }
        loop {
            match self.stack.last().copied() {
                Some(Region::Str { quote, count, raw }) => self.string_part(quote, count, raw),
                Some(Region::Xml {
                    depth,
                    tag,
                    started,
                }) => self.xml(depth, tag, started),
                _ => {
                    self.trivia();
                    if self.pos >= self.b.len() {
                        break;
                    }
                    self.token();
                }
            }
        }
        (self.toks, self.colored)
    }

    /// Skip white space and comments.
    fn trivia(&mut self) {
        while let Some(c) = self.at(self.pos) {
            match c {
                b' ' | b'\t' | b'\r' => self.pos += 1,
                b'\n' | b'\x0C' => {
                    self.nl = true;
                    self.pos += 1;
                }
                b'/' if self.at(self.pos + 1) == Some(b'/') => {
                    let start = self.pos;
                    while !matches!(self.at(self.pos), None | Some(b'\n' | b'\r' | b'\x1A')) {
                        self.pos += 1;
                    }
                    self.color(start, self.pos, Kind::Comment);
                }
                b'/' if self.at(self.pos + 1) == Some(b'*') => {
                    let start = self.pos;
                    self.block_comment();
                    if self.b[start..self.pos].iter().any(|&b| starts_line(b)) {
                        self.nl = true;
                    }
                    self.color(start, self.pos, Kind::Comment);
                }
                _ => return,
            }
        }
    }

    /// Skip a block comment from its `/*`. Block comments nest, and one
    /// that isn't closed runs to the end of the text.
    fn block_comment(&mut self) {
        self.pos += 2;
        let mut depth = 1;
        while let Some(c) = self.at(self.pos) {
            self.pos += 1;
            match c {
                b'*' if self.at(self.pos) == Some(b'/') => {
                    self.pos += 1;
                    depth -= 1;
                    if depth == 0 {
                        return;
                    }
                }
                b'/' if self.at(self.pos) == Some(b'*') => {
                    self.pos += 1;
                    depth += 1;
                }
                _ => {}
            }
        }
    }

    /// Lex one token, at a character that isn't white space.
    fn token(&mut self) {
        let start = self.pos;
        let Some(c) = self.char_at(start) else {
            self.pos += 1;
            return;
        };
        let punct = |l: &mut Self, t| {
            l.pos += 1;
            l.tok(start, start + 1, t);
        };
        match c {
            'a'..='z' | 'A'..='Z' | '$' | '_' => self.ident(),
            '<' if self.xml_begins() => {
                self.tok(start, start + 1, T::Xml);
                self.stack.push(Region::Xml {
                    depth: 0,
                    tag: false,
                    started: false,
                });
            }
            '~' | '!' | '@' | '#' | '%' | '^' | '*' | '+' | '-' | '<' | '>' | '?' | ':' | '='
            | '&' | '|' | '\\' | '/' => {
                self.pos += 1;
                self.op_rest();
                self.tok(start, self.pos, T::Op);
            }
            '0'..='9' => self.number(),
            '`' => self.backquoted(),
            '"' => self.string(),
            '\'' => self.quote(),
            '.' if self.at(start + 1).is_some_and(|b| b.is_ascii_digit()) => {
                self.pos += 1;
                self.fraction();
                self.tok(start, self.pos, T::Number);
            }
            '.' => punct(self, T::Dot),
            ';' => punct(self, T::Semi),
            ',' => punct(self, T::Comma),
            '(' | '[' => {
                self.stack.push(Region::Paren(c as u8));
                punct(self, T::Open(c as u8));
            }
            '{' => {
                self.stack.push(Region::Brace { xml: false });
                punct(self, T::Open(b'{'));
            }
            ')' | ']' => {
                let open = if c == ')' { b'(' } else { b'[' };
                if self.stack.last() == Some(&Region::Paren(open)) {
                    self.stack.pop();
                }
                punct(self, T::Close(c as u8));
            }
            '}' => {
                // The scanner leaves every region up to the braces, and
                // all of them if there are none.
                while let Some(r) = self.stack.pop() {
                    if matches!(r, Region::Brace { .. }) {
                        break;
                    }
                }
                punct(self, T::Close(b'}'));
            }
            // The arrows that the scanner reads as `=>` and `<-`.
            '\u{21D2}' | '\u{2190}' => {
                self.pos += c.len_utf8();
                self.tok(start, self.pos, T::Op);
            }
            c if unicode_start(c) => self.ident(),
            c if special(c) => {
                self.pos += c.len_utf8();
                self.op_rest();
                self.tok(start, self.pos, T::Op);
            }
            // A character that can't start a token, which the scanner
            // reports and skips.
            c => self.pos += c.len_utf8(),
        }
    }

    /// Whether the `<` here starts an XML literal. The scanner decides
    /// from the character before it and the one after.
    fn xml_begins(&self) -> bool {
        let before = self.pos.checked_sub(1).map_or(b' ', |i| self.b[i]);
        matches!(before, b' ' | b'\t' | b'\n' | b'{' | b'(' | b'>')
            && self
                .char_at(self.pos + 1)
                .is_some_and(|c| xml_start(c) || c == '!' || c == '?')
    }

    /// Lex an identifier that starts with a letter, `$` or `_`, and the
    /// string after it if it's an interpolator.
    fn ident(&mut self) {
        let start = self.pos;
        self.pos += self.char_len(start);
        self.ident_rest();
        let end = self.pos;
        let word = &self.text[start..end];
        // A name right before a quote is an interpolator, unless it's
        // reserved. `end` is reserved here.
        if !is_keyword(word) && word != "end" {
            if self.at(end) == Some(b'"') {
                self.tok(start, end, T::Interpolator);
                self.interpolated(b'"', word == "raw");
                return;
            }
            if self.text[end..].starts_with("'''") {
                self.tok(start, end, T::Interpolator);
                self.interpolated(b'\'', word == "raw");
                return;
            }
            // The scanner reads a name before a single `'` as an
            // interpolator too, which the parser then rejects. The `'`
            // starts a token of its own.
            if self.at(end) == Some(b'\'') {
                self.tok(start, end, T::Interpolator);
                return;
            }
        }
        self.tok(start, end, T::Word);
    }

    /// The rest of an identifier, as the scanner's `getIdentRest` reads
    /// it. After a `_`, operator characters end it, as in `foo_+`.
    fn ident_rest(&mut self) {
        while let Some(c) = self.char_at(self.pos) {
            match c {
                'a'..='z' | 'A'..='Z' | '0'..='9' | '$' => self.pos += 1,
                '_' => {
                    self.pos += 1;
                    if !self.char_at(self.pos).is_some_and(ident_part) {
                        self.op_rest();
                        return;
                    }
                }
                '\x1A' => return,
                c if unicode_part(c) => self.pos += c.len_utf8(),
                _ => return,
            }
        }
    }

    /// The rest of an operator. A `/` that starts a comment ends it.
    fn op_rest(&mut self) {
        while let Some(c) = self.char_at(self.pos) {
            match c {
                '/' if matches!(self.at(self.pos + 1), Some(b'/' | b'*')) => return,
                c if op_part(c) => self.pos += c.len_utf8(),
                _ => return,
            }
        }
    }

    /// A number, as the scanner's `getNumber` reads it. Letters after an
    /// integer start a name, so `1.toString` is a number, a period and a
    /// name, and so is `1.` before a name.
    fn number(&mut self) {
        let start = self.pos;
        let mut base = 10;
        if self.b[start] == b'0' {
            self.pos += 1;
            match self.at(self.pos) {
                Some(b'x' | b'X') => {
                    base = 16;
                    self.pos += 1;
                }
                Some(b'b' | b'B') => {
                    base = 2;
                    self.pos += 1;
                }
                _ => {}
            }
        }
        while let Some(c) = self.at(self.pos)
            && (c == b'_' || (c as char).is_digit(base))
        {
            self.pos += 1;
        }
        if base == 10 && self.at(self.pos) == Some(b'.') {
            if self.at(self.pos + 1).is_some_and(|b| b.is_ascii_digit()) {
                self.pos += 1;
                self.fraction();
            }
        } else {
            match self.at(self.pos) {
                Some(b'e' | b'E' | b'f' | b'F' | b'd' | b'D') if base == 10 => self.fraction(),
                Some(b'l' | b'L') => self.pos += 1,
                _ => {}
            }
        }
        self.tok(start, self.pos, T::Number);
    }

    /// The digits after a decimal point, an exponent and a suffix, as the
    /// scanner's `getFraction` reads them.
    fn fraction(&mut self) {
        let digits = |l: &mut Self| {
            while l.at(l.pos).is_some_and(|b| b.is_ascii_digit() || b == b'_') {
                l.pos += 1;
            }
        };
        digits(self);
        if matches!(self.at(self.pos), Some(b'e' | b'E')) {
            let mut i = self.pos + 1;
            if matches!(self.at(i), Some(b'+' | b'-')) {
                i += 1;
            }
            if self.at(i).is_some_and(|b| b.is_ascii_digit()) {
                self.pos = i;
                digits(self);
            }
        }
        if matches!(self.at(self.pos), Some(b'd' | b'D' | b'f' | b'F')) {
            self.pos += 1;
        }
    }

    /// An identifier in backquotes. One that its line doesn't close is an
    /// error, which gets no color.
    fn backquoted(&mut self) {
        let start = self.pos;
        let mut i = start + 1;
        loop {
            match self.at(i) {
                Some(b'`') => {
                    self.pos = i + 1;
                    self.tok(start, self.pos, T::Backquoted);
                    return;
                }
                None | Some(b'\n' | b'\r' | b'\x1A') => {
                    self.pos = i;
                    return;
                }
                Some(b'\\') => i = self.skip_escape(i),
                Some(_) => i += self.char_len(i),
            }
        }
    }

    /// Where the escape that starts with the backslash at `i` ends, as
    /// the scanner reads it, whether it's valid or not.
    fn skip_escape(&self, i: usize) -> usize {
        let mut j = i + 1;
        match self.at(j) {
            Some(b'u' | b'U') => {
                while matches!(self.at(j), Some(b'u' | b'U')) {
                    j += 1;
                }
                for _ in 0..4 {
                    if !self.at(j).is_some_and(|b| b.is_ascii_hexdigit()) {
                        break;
                    }
                    j += 1;
                }
            }
            Some(c @ b'0'..=b'7') => {
                j += 1;
                if matches!(self.at(j), Some(b'0'..=b'7')) {
                    j += 1;
                    if c <= b'3' && matches!(self.at(j), Some(b'0'..=b'7')) {
                        j += 1;
                    }
                }
            }
            Some(b'\r') if self.at(j + 1) == Some(b'\n') => j += 2,
            Some(_) => j += self.char_len(j),
            None => {}
        }
        j
    }

    /// Where the valid escape that starts with the backslash at `i` ends.
    /// Octal escapes are errors in Scala 3.
    fn valid_escape(&self, i: usize) -> Option<usize> {
        match self.at(i + 1)? {
            b'b' | b't' | b'n' | b'f' | b'r' | b's' | b'"' | b'\'' | b'\\' => Some(i + 2),
            b'u' | b'U' => {
                let mut j = i + 1;
                while matches!(self.at(j), Some(b'u' | b'U')) {
                    j += 1;
                }
                let hex = self.b.get(j..j + 4)?;
                hex.iter().all(u8::is_ascii_hexdigit).then_some(j + 4)
            }
            _ => None,
        }
    }

    /// Color the text of a literal, with its escapes if it has any.
    fn color_text(&mut self, start: usize, end: usize, escapes: bool) {
        if !escapes {
            self.color(start, end, Kind::String);
            return;
        }
        let mut text = start;
        let mut i = start;
        while i < end {
            if self.b[i] != b'\\' {
                i += 1;
                continue;
            }
            match self.valid_escape(i).filter(|&e| e <= end) {
                Some(e) => {
                    self.color(text, i, Kind::String);
                    self.color(i, e, Kind::Escape);
                    i = e;
                    text = e;
                }
                None => i = self.skip_escape(i).min(end),
            }
        }
        self.color(text, end, Kind::String);
    }

    /// Where a string that `count` quotes close ends, from `i`. The
    /// closing quotes take in any more quotes right after them. One that
    /// doesn't end runs to the end of the text.
    fn multi_end(&self, mut i: usize, quote: u8, count: usize) -> usize {
        while let Some(c) = self.at(i) {
            if c == quote {
                let run = self.b[i..].iter().take_while(|&&b| b == quote).count();
                i += run;
                if run >= count {
                    return i;
                }
            } else {
                i += 1;
            }
        }
        self.b.len()
    }

    /// A string that no interpolator comes before.
    fn string(&mut self) {
        let start = self.pos;
        if self.at(start + 1) == Some(b'"') {
            // A string between `"""`s has no escapes and can go on over
            // several lines.
            let end = if self.at(start + 2) == Some(b'"') {
                self.multi_end(start + 3, b'"', 3)
            } else {
                start + 2
            };
            self.color(start, end, Kind::String);
            self.pos = end;
            self.tok(start, end, T::Literal);
            return;
        }
        // A string between single quotes ends with its line, but an
        // escape can take in the line break, which is an error.
        let mut i = start + 1;
        loop {
            match self.at(i) {
                Some(b'"') => {
                    i += 1;
                    break;
                }
                None | Some(b'\n' | b'\r' | b'\x1A') => break,
                Some(b'\\') => i = self.skip_escape(i),
                Some(_) => i += self.char_len(i),
            }
        }
        self.color_text(start, i, true);
        self.pos = i;
        self.tok(start, i, T::Literal);
    }

    /// The opening quotes of an interpolated string, at its first quote.
    /// Three or more `'`s start a dedented string, which an experimental
    /// language feature adds. Without it, they're always an error.
    fn interpolated(&mut self, quote: u8, raw: bool) {
        let start = self.pos;
        let mut count = 1;
        if quote == b'\'' {
            count = self.b[start..].iter().take_while(|&&b| b == b'\'').count();
        } else if self.at(start + 1) == Some(b'"') {
            if self.at(start + 2) != Some(b'"') {
                // `s""` is empty.
                self.pos = start + 2;
                self.color(start, self.pos, Kind::String);
                self.tok(start, self.pos, T::Literal);
                return;
            }
            count = 3;
        }
        self.pos = start + count;
        self.color(start, self.pos, Kind::String);
        self.tok(start, self.pos, T::Literal);
        self.stack.push(Region::Str { quote, count, raw });
    }

    /// The text of an interpolated string, up to its end, a name after
    /// `$`, or a block after `$`.
    fn string_part(&mut self, quote: u8, count: usize, raw: bool) {
        let multi = count >= 3;
        let start = self.pos;
        let mut text = start;
        let mut i = start;
        // Color the text before `i`, and end the piece of the string
        // there.
        let piece = |l: &mut Self, text: usize, i: usize, piece_start: usize| {
            l.color_text(text, i, !raw);
            if piece_start < i {
                l.tok(piece_start, i, T::Literal);
            }
        };
        let mut piece_start = start;
        loop {
            let Some(c) = self.at(i) else {
                piece(self, text, i, piece_start);
                self.stack.pop();
                self.pos = i;
                return;
            };
            if c == quote {
                let run = if multi {
                    self.b[i..].iter().take_while(|&&b| b == quote).count()
                } else {
                    1
                };
                i += run;
                if run >= count {
                    piece(self, text, i, piece_start);
                    self.stack.pop();
                    self.pos = i;
                    return;
                }
                continue;
            }
            match c {
                // On one line, a backslash keeps a quote or a backslash
                // after it from meaning anything.
                b'\\' if !multi => {
                    i += 1;
                    if matches!(self.at(i), Some(b'"' | b'\\')) {
                        i += 1;
                    }
                }
                b'$' => match self.at(i + 1) {
                    Some(b'$') => {
                        self.color_text(text, i, !raw);
                        self.color(i, i + 2, Kind::Escape);
                        i += 2;
                        text = i;
                    }
                    Some(c) if c == quote => {
                        self.color_text(text, i, !raw);
                        self.color(i, i + 2, Kind::Escape);
                        i += 2;
                        text = i;
                    }
                    Some(b'{') => {
                        piece(self, text, i, piece_start);
                        self.tok(i, i + 1, T::Dollar);
                        self.tok(i + 1, i + 2, T::Open(b'{'));
                        self.stack.push(Region::Brace { xml: false });
                        self.pos = i + 2;
                        return;
                    }
                    Some(_)
                        if self
                            .char_at(i + 1)
                            .is_some_and(|c| c == '_' || unicode_start(c)) =>
                    {
                        piece(self, text, i, piece_start);
                        self.tok(i, i + 1, T::Dollar);
                        let mut j = i + 1 + self.char_len(i + 1);
                        while let Some(c) = self.char_at(j)
                            && c != '\x1A'
                            && unicode_part(c)
                        {
                            j += c.len_utf8();
                        }
                        self.tok(i + 1, j, T::Name);
                        i = j;
                        text = j;
                        piece_start = j;
                    }
                    // Anything else after `$` is an error.
                    _ => i += 1,
                },
                // A string on one line ends with it.
                b'\n' | b'\r' | b'\x1A' if !multi => {
                    piece(self, text, i, piece_start);
                    self.stack.pop();
                    self.pos = i;
                    return;
                }
                _ => i += self.char_len(i),
            }
        }
    }

    /// A `'`, which starts a character literal, a quote such as `'{ x }`
    /// or `'x`, or a dedented string.
    fn quote(&mut self) {
        let start = self.pos;
        if self.text[start..].starts_with("'''") {
            let count = self.b[start..].iter().take_while(|&&b| b == b'\'').count();
            let end = self.multi_end(start + count, b'\'', count);
            self.color(start, end, Kind::String);
            self.pos = end;
            self.tok(start, end, T::Literal);
            return;
        }
        let char_literal = |l: &mut Self, end: usize| {
            l.color_text(start, end, true);
            l.pos = end;
            l.tok(start, end, T::Literal);
        };
        let Some(c) = self.char_at(start + 1) else {
            char_literal(self, start + 1);
            return;
        };
        let after = start + 1 + c.len_utf8();
        // The scanner looks at one UTF-16 unit here, so a character
        // outside the BMP can only be in a character literal.
        let bmp = c.len_utf16() == 1;
        if bmp && (ident_start(c) || (op_part(c) && c != '\\')) {
            if self.at(after) == Some(b'\'') {
                char_literal(self, after + 1);
                return;
            }
            self.pos = after;
            let t = if ident_start(c) {
                self.ident_rest();
                T::Name
            } else {
                self.op_rest();
                T::Op
            };
            self.tok(start, start + 1, T::Quote);
            self.tok(start + 1, self.pos, t);
            return;
        }
        match c {
            '{' | '[' | ' ' | '\t' if self.at(after) != Some(b'\'') => {
                self.pos = start + 1;
                self.tok(start, start + 1, T::Quote);
            }
            '\n' | '\r' | '\x1A' => char_literal(self, start + 1),
            _ => {
                let end = if c == '\\' {
                    self.skip_escape(start + 1)
                } else {
                    after
                };
                if self.at(end) == Some(b'\'') && c != '\'' {
                    char_literal(self, end + 1);
                } else {
                    char_literal(self, end);
                }
            }
        }
    }

    /// Skip XML white space.
    fn xml_space(&mut self) {
        while matches!(self.at(self.pos), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    /// The name of an XML tag or attribute, colored with `kind`.
    fn xml_name(&mut self, kind: Kind) {
        let start = self.pos;
        if self.char_at(self.pos).is_some_and(xml_start) {
            self.pos += self.char_len(self.pos);
            while let Some(c) = self.char_at(self.pos)
                && xml_part(c)
            {
                self.pos += c.len_utf8();
            }
        }
        self.color(start, self.pos, kind);
    }

    /// Color XML up to `end`, which is found after `from`, or to the end
    /// of the text.
    fn xml_until(&mut self, from: usize, end: &str, kind: Kind) {
        let start = self.pos;
        let stop = self.text[from..]
            .find(end)
            .map_or(self.b.len(), |i| from + i + end.len());
        self.color(start, stop, kind);
        self.pos = stop;
    }

    /// Lex XML, as the compiler's `MarkupParsers` reads it, until the
    /// literal ends or a `{` starts Scala code in it.
    fn xml(&mut self, mut depth: usize, mut tag: bool, mut started: bool) {
        loop {
            let save = |l: &mut Self, depth, tag, started| {
                l.set_top(Region::Xml {
                    depth,
                    tag,
                    started,
                });
            };
            let p = self.pos;
            let Some(c) = self.char_at(p) else {
                self.stack.pop();
                return;
            };
            if tag {
                // The attributes of a start tag, and its end.
                match c {
                    ' ' | '\t' | '\n' | '\r' => self.xml_space(),
                    '>' => {
                        self.color(p, p + 1, Kind::Punctuation);
                        self.pos += 1;
                        tag = false;
                        depth += 1;
                    }
                    '/' if self.at(p + 1) == Some(b'>') => {
                        self.color(p, p + 2, Kind::Punctuation);
                        self.pos += 2;
                        tag = false;
                    }
                    '=' => {
                        self.color(p, p + 1, Kind::Punctuation);
                        self.pos += 1;
                    }
                    '"' | '\'' => {
                        let end = self.text[p + 1..]
                            .find(c)
                            .map_or(self.b.len(), |i| p + 1 + i + 1);
                        self.color(p, end, Kind::String);
                        self.pos = end;
                    }
                    '{' => {
                        save(self, depth, tag, started);
                        self.pos += 1;
                        self.tok(p, p + 1, T::Open(b'{'));
                        self.stack.push(Region::Brace { xml: true });
                        return;
                    }
                    c if xml_start(c) => self.xml_name(Kind::Attribute),
                    // An error, which ends the literal for the parser.
                    _ => self.pos += c.len_utf8(),
                }
                continue;
            }
            if depth == 0 && started {
                // Another element can follow, after white space. In a
                // pattern, nothing can, so a `<-` after one isn't XML.
                self.xml_space();
                let next = self.char_at(self.pos + 1);
                if self.at(self.pos) != Some(b'<')
                    || !next.is_some_and(|c| xml_start(c) || c == '!' || c == '?')
                {
                    self.pos = p;
                    self.stack.pop();
                    return;
                }
            }
            started = true;
            let p = self.pos;
            let Some(c) = self.char_at(p) else {
                self.stack.pop();
                return;
            };
            match c {
                '<' => match self.char_at(p + 1) {
                    Some('/') => {
                        self.color(p, p + 2, Kind::Punctuation);
                        self.pos += 2;
                        self.xml_name(Kind::Keyword);
                        self.xml_space();
                        if self.at(self.pos) == Some(b'>') {
                            self.color(self.pos, self.pos + 1, Kind::Punctuation);
                            self.pos += 1;
                        }
                        depth = depth.saturating_sub(1);
                    }
                    Some('!') if self.text[p..].starts_with("<![CDATA[") => {
                        self.xml_until(p + 9, "]]>", Kind::String);
                    }
                    Some('!') => self.xml_until(p + 2, "-->", Kind::Comment),
                    Some('?') => self.xml_until(p + 2, "?>", Kind::Keyword),
                    _ => {
                        self.color(p, p + 1, Kind::Punctuation);
                        self.pos += 1;
                        self.xml_name(Kind::Keyword);
                        tag = true;
                    }
                },
                // `{{` and `}}` stand for braces.
                '{' | '}' if self.at(p + 1) == Some(c as u8) => self.pos += 2,
                '{' => {
                    save(self, depth, tag, started);
                    self.pos += 1;
                    self.tok(p, p + 1, T::Open(b'{'));
                    self.stack.push(Region::Brace { xml: true });
                    return;
                }
                '&' => {
                    let rest = &self.b[p + 1..];
                    let n = rest
                        .iter()
                        .take_while(|&&b| b.is_ascii_alphanumeric() || b == b'#')
                        .count();
                    let end = if rest.get(n) == Some(&b';') {
                        p + n + 2
                    } else {
                        p + 1 + n
                    };
                    self.color(p, end, Kind::Escape);
                    self.pos = end;
                }
                _ => {
                    // Text, which is plain.
                    self.pos += c.len_utf8();
                    while !matches!(self.at(self.pos), None | Some(b'<' | b'{' | b'}' | b'&')) {
                        self.pos += 1;
                    }
                }
            }
        }
    }
}

pub fn lex(text: &str, out: &mut Tokens) {
    let (toks, mut colored) = Lexer::new(text).run();
    let mut words = Words::new(text, &toks);
    words.decide();
    for (tok, kind) in toks.iter().zip(&words.kinds) {
        if let Some(kind) = *kind {
            colored.push((tok.start..tok.end, kind));
        }
    }
    colored.sort_by_key(|(r, _)| r.start);
    for (r, kind) in colored {
        out.push(r, kind);
    }
}

/// What `Words` knows about where a token is.
#[derive(Debug, Clone, Copy)]
struct Cx {
    /// In an import or export clause.
    import: bool,
    /// In the header of a class, trait, object or enum, before its body.
    header: bool,
    /// Right inside `[`.
    bracket: bool,
    /// Where a context bound can be: in `[...]`, or in a `type`
    /// definition.
    bound: bool,
    /// In a pattern.
    pattern: bool,
}

/// Decides the color of each token, and which words are soft keywords.
struct Words<'a> {
    text: &'a str,
    toks: &'a [Tok],
    kinds: Vec<Option<Kind>>,
}

impl<'a> Words<'a> {
    fn new(text: &'a str, toks: &'a [Tok]) -> Self {
        Words {
            text,
            toks,
            kinds: vec![None; toks.len()],
        }
    }

    fn s(&self, i: usize) -> &'a str {
        let text: &'a str = self.text;
        self.toks.get(i).map_or("", |t| &text[t.start..t.end])
    }

    fn t(&self, i: usize) -> Option<T> {
        self.toks.get(i).map(|t| t.t)
    }

    fn prev_t(&self, i: usize) -> Option<T> {
        i.checked_sub(1).and_then(|i| self.t(i))
    }

    fn is_word(&self, i: usize, w: &str) -> bool {
        self.t(i) == Some(T::Word) && self.s(i) == w
    }

    fn is_op(&self, i: usize, op: &str) -> bool {
        self.t(i) == Some(T::Op) && self.s(i) == op
    }

    /// Whether the token at `i` is a word that the scanner reads as an
    /// identifier, such as a soft keyword or `end`.
    fn is_ident_word(&self, i: usize) -> bool {
        self.t(i) == Some(T::Word) && !is_keyword(self.s(i))
    }

    /// Whether the token at `i` is an identifier to the scanner: a word
    /// that isn't reserved, a name in backquotes, or an operator.
    fn is_ident(&self, i: usize) -> bool {
        match self.t(i) {
            Some(T::Word) => !is_keyword(self.s(i)),
            Some(T::Backquoted) => true,
            Some(T::Op) => !RESERVED_OPS.contains(&self.s(i)),
            _ => false,
        }
    }

    /// Whether the text between two tokens breaks a line, as the
    /// compiler counts lines.
    fn line_between(&self, a: usize, b: usize) -> bool {
        let (Some(a), Some(b)) = (self.toks.get(a), self.toks.get(b)) else {
            return true;
        };
        self.text.as_bytes()[a.end..b.start]
            .iter()
            .any(|&c| matches!(c, b'\n' | b'\r' | b'\x0C' | b'\x1A'))
    }

    /// Whether a blank line comes between two tokens, as the scanner's
    /// `pastBlankLine` decides. A line with a comment isn't blank.
    fn blank_line_between(&self, a: usize, b: usize) -> bool {
        let (Some(a), Some(b)) = (self.toks.get(a), self.toks.get(b)) else {
            return false;
        };
        let mut blank = false;
        for &c in &self.text.as_bytes()[a.end..b.start] {
            if starts_line(c) {
                if blank {
                    return true;
                }
                blank = true;
            } else if c > b' ' {
                blank = false;
            }
        }
        false
    }

    /// Whether the token at `i` can end an operand, so that a name after
    /// it on the same line is an infix operator.
    fn ends_operand(&self, i: usize) -> bool {
        match self.t(i) {
            Some(T::Word) => {
                let w = self.s(i);
                !is_keyword(w) || matches!(w, "this" | "super" | "null" | "true" | "false" | "_")
            }
            Some(
                T::Name
                | T::Backquoted
                | T::Number
                | T::Literal
                | T::Close(_)
                | T::Xml
                | T::Interpolator,
            ) => true,
            _ => false,
        }
    }

    /// Whether the token at `i` can start an expression, as the
    /// scanner's `canStartExprTokens` has it.
    fn starts_expr(&self, i: usize) -> bool {
        match self.t(i) {
            Some(T::Word) => {
                let w = self.s(i);
                !is_keyword(w)
                    || matches!(
                        w,
                        "this"
                            | "super"
                            | "null"
                            | "true"
                            | "false"
                            | "_"
                            | "return"
                            | "new"
                            | "if"
                            | "while"
                            | "for"
                            | "try"
                            | "throw"
                    )
            }
            Some(T::Op) => !RESERVED_OPS.contains(&self.s(i)),
            Some(
                T::Backquoted
                | T::Number
                | T::Literal
                | T::Interpolator
                | T::Quote
                | T::Open(_)
                | T::Xml,
            ) => true,
            _ => false,
        }
    }

    fn decide(&mut self) {
        let mut stack: Vec<u8> = Vec::new();
        // The depth of the import or export clause we're in.
        let mut import: Option<usize> = None;
        // The depth of the header of the class, trait, object or enum
        // we're in, before its body.
        let mut header: Option<usize> = None;
        // The depth of the pattern we're in: after `case`, `val` or `var`,
        // or at the start of a generator in the brackets of a `for`.
        let mut pattern: Option<usize> = None;
        let mut line_pattern = false;
        // The depth of the generators of a `for`: inside its brackets, or
        // the depth of the `for` itself until `do` or `yield`.
        let mut generators: Option<usize> = None;
        // The depth of the `type` definition we're in.
        let mut type_def: Option<usize> = None;
        // The depth of the `:` in a pattern that a type follows, as in
        // `case x: (A @unchecked) =>`.
        let mut typed: Option<usize> = None;
        for i in 0..self.toks.len() {
            let tok = self.toks[i];
            let depth = stack.len();
            let ends_statement = tok.nl || tok.t == T::Semi;
            if import.is_some_and(|d| depth < d || depth == d && ends_statement) {
                import = None;
            }
            if type_def
                .is_some_and(|d| depth < d || depth == d && (ends_statement || self.is_op(i, "=")))
            {
                type_def = None;
            }
            if header.is_some_and(|d| depth < d || depth == d && self.ends_header(i)) {
                header = None;
            }
            let ends_generators = self.is_word(i, "do") || self.is_word(i, "yield");
            if generators.is_some_and(|d| depth < d || depth == d && ends_generators) {
                generators = None;
            }
            // The pattern of a `val` or a generator ends with its line,
            // since a `var` needn't have a value. The pattern of a `case`
            // can go on over several lines.
            if pattern.is_some_and(|d| {
                depth < d || depth == d && ((line_pattern && tok.nl) || self.ends_pattern(i))
            }) {
                pattern = None;
            }
            if generators == Some(depth) && (tok.nl || self.prev_t(i) == Some(T::Semi)) {
                pattern = Some(depth);
                line_pattern = true;
            }
            if typed.is_some_and(|d| {
                pattern.is_none()
                    || depth < d
                    || depth == d && (tok.t == T::Comma || self.is_op(i, "|"))
            }) {
                typed = None;
            }
            match tok.t {
                T::Op if pattern.is_some() && self.s(i) == ":" => typed = Some(depth),
                T::Word if self.s(i) == "case" => {
                    if !(self.is_word(i + 1, "class") || self.is_word(i + 1, "object")) {
                        pattern = Some(depth);
                        line_pattern = false;
                    }
                }
                T::Word if matches!(self.s(i), "val" | "var") => {
                    pattern = Some(depth);
                    line_pattern = true;
                }
                T::Word if self.s(i) == "type" && self.prev_t(i) != Some(T::Dot) => {
                    type_def = Some(depth);
                }
                T::Word if self.s(i) == "for" => {
                    if !matches!(self.t(i + 1), Some(T::Open(b'(' | b'{'))) {
                        generators = Some(depth);
                        pattern = Some(depth);
                        line_pattern = true;
                    }
                }
                T::Open(b'(' | b'{') if i > 0 && self.is_word(i - 1, "for") => {
                    generators = Some(depth + 1);
                    pattern = Some(depth + 1);
                    line_pattern = true;
                }
                _ => {}
            }
            // In `[...]`, or in braces in it, as in `[T: {A, B as b}]`.
            let n = stack.len();
            let bracket = stack.last() == Some(&b'[');
            let bound = bracket || (n >= 2 && stack[n - 2] == b'[' && stack[n - 1] == b'{');
            let cx = Cx {
                import: import.is_some(),
                header: header.is_some(),
                bracket,
                bound: bound || type_def.is_some(),
                pattern: pattern.is_some() && typed.is_none(),
            };
            match tok.t {
                T::Open(b) => stack.push(b),
                T::Close(b')') if stack.last() == Some(&b'(') => {
                    stack.pop();
                }
                T::Close(b']') if stack.last() == Some(&b'[') => {
                    stack.pop();
                }
                T::Close(b'}') => {
                    while let Some(b) = stack.pop() {
                        if b == b'{' {
                            break;
                        }
                    }
                }
                _ => {}
            }
            if self.kinds[i].is_some() {
                continue;
            }
            let kind = match tok.t {
                T::Word => {
                    let w = self.s(i);
                    if matches!(w, "import" | "export") {
                        import = Some(depth);
                    }
                    if matches!(w, "class" | "trait" | "object" | "enum") {
                        header = Some(depth);
                    }
                    self.word(i, cx)
                }
                T::Name => {
                    let w = self.s(i);
                    if LITERALS.contains(&w) {
                        Kind::Constant
                    } else if is_keyword(w) {
                        Kind::Keyword
                    } else {
                        Kind::Identifier
                    }
                }
                T::Op => self.op(i, cx),
                T::Backquoted | T::Interpolator => Kind::Identifier,
                T::Number => Kind::Number,
                T::Literal | T::Xml => continue,
                T::Quote => Kind::Keyword,
                T::Dollar | T::Open(_) | T::Close(_) | T::Comma | T::Semi | T::Dot => {
                    Kind::Punctuation
                }
            };
            self.kinds[i] = Some(kind);
        }
    }

    /// Whether the token at `i` ends the header of a class, at the
    /// header's depth: its body starts, or the next statement does.
    fn ends_header(&self, i: usize) -> bool {
        let tok = self.toks[i];
        match tok.t {
            T::Open(b'{') | T::Semi => return true,
            T::Op if matches!(self.s(i), "=" | ":") => return true,
            _ => {}
        }
        tok.nl
            && !(self.is_word(i, "extends")
                || self.is_word(i, "with")
                || self.is_word(i, "derives"))
            && !(i > 0
                && (self.is_word(i - 1, "extends")
                    || self.is_word(i - 1, "with")
                    || self.prev_t(i) == Some(T::Comma)))
    }

    /// Whether the token at `i` ends the pattern we're in, at its depth.
    fn ends_pattern(&self, i: usize) -> bool {
        match self.t(i) {
            Some(T::Op) => matches!(self.s(i), "=>" | "\u{21D2}" | "=" | "<-" | "\u{2190}"),
            Some(T::Word) => self.s(i) == "if",
            // The braces after `$` in a string, and those of a quoted
            // pattern, as in `case '{ f($x) } =>`, hold more of the
            // pattern.
            Some(T::Open(b'{')) => !matches!(self.prev_t(i), Some(T::Dollar | T::Quote)),
            Some(T::Semi) => true,
            _ => false,
        }
    }

    /// The color of a reserved symbol or an operator.
    fn op(&mut self, i: usize, cx: Cx) -> Kind {
        // A quoted operator, as in `'+`, is just an operator, even `':`.
        if self.prev_t(i) == Some(T::Quote) && self.toks[i - 1].end == self.toks[i].start {
            return Kind::Operator;
        }
        match self.s(i) {
            ":" => Kind::Punctuation,
            // In type arguments, as in `List[T @unchecked]`, it's an
            // annotation.
            "@" if cx.pattern && !cx.bracket && self.binder(i) => Kind::Operator,
            "@" => {
                // An annotation, whose `@` and name get the attribute
                // color, as in `@a.b.C`.
                let mut j = i + 1;
                if self.is_ident_word(j) || self.t(j) == Some(T::Backquoted) {
                    self.kinds[j] = Some(Kind::Attribute);
                    while self.t(j + 1) == Some(T::Dot)
                        && (self.is_ident_word(j + 2) || self.t(j + 2) == Some(T::Backquoted))
                    {
                        self.kinds[j + 1] = Some(Kind::Attribute);
                        self.kinds[j + 2] = Some(Kind::Attribute);
                        j += 2;
                    }
                }
                Kind::Attribute
            }
            _ => Kind::Operator,
        }
    }

    /// Whether the `@` at `i`, in a pattern, binds a name to a pattern, as
    /// in `case x @ Some(_)`, rather than starting an annotation. The name
    /// comes right before it on the same line, and not after a `:` or a
    /// `.`, where it would be a type.
    fn binder(&self, i: usize) -> bool {
        // The name of another annotation can come before one.
        if i == 0 || self.line_between(i - 1, i) || self.kinds[i - 1] == Some(Kind::Attribute) {
            return false;
        }
        let name = match self.t(i - 1) {
            Some(T::Backquoted) => true,
            Some(T::Word) => {
                let w = self.s(i - 1);
                w == "_" || !is_keyword(w)
            }
            // An operator can be bound too, as in `case * @ _`.
            Some(T::Op) => !RESERVED_OPS.contains(&self.s(i - 1)),
            _ => false,
        };
        let after_type = i >= 2
            && (self.is_op(i - 2, ":") || self.is_op(i - 2, "#") || self.t(i - 2) == Some(T::Dot));
        name && !after_type
    }

    /// The color of a word.
    fn word(&self, i: usize, cx: Cx) -> Kind {
        let w = self.s(i);
        if LITERALS.contains(&w) {
            return Kind::Constant;
        }
        if w == "end" {
            return if self.end_marker(i) {
                Kind::Keyword
            } else {
                Kind::Identifier
            };
        }
        if is_keyword(w) {
            return Kind::Keyword;
        }
        // The `$` of a splice, as in `${ x }`.
        if w == "$" && self.t(i + 1) == Some(T::Open(b'{')) {
            return Kind::Keyword;
        }
        // A word after a `.` names a member, and one after `def` or the
        // like names what it defines. In `x.type`, `type` defines
        // nothing.
        if i > 0
            && (self.prev_t(i) == Some(T::Dot)
                || (self.t(i - 1) == Some(T::Word)
                    && DEFINITIONS.contains(&self.s(i - 1))
                    && !self.line_between(i - 1, i)
                    && !(i > 1 && self.t(i - 2) == Some(T::Dot))))
        {
            return Kind::Identifier;
        }
        let keyword = match w {
            _ if SOFT_MODIFIERS.contains(&w) => self.soft_modifier(i, cx),
            "using" => self.using(i),
            "extension" => self.extension(i),
            "derives" => cx.header && self.derives(i),
            "as" => self.as_rename(i, cx),
            _ => false,
        };
        if keyword {
            Kind::Keyword
        } else {
            Kind::Identifier
        }
    }

    /// Whether the `end` at `i` is an end marker, as the scanner's
    /// `isEndMarker` decides: it starts a line, and an identifier or one
    /// of a few reserved words follows on the same line, which nothing
    /// else follows.
    fn end_marker(&self, i: usize) -> bool {
        let n = i + 1;
        let target = self.is_ident(n) || END_MARKERS.iter().any(|w| self.is_word(n, w));
        self.toks[i].nl && target && !self.line_between(i, n) && self.line_between(n, n + 1)
    }

    /// Whether the soft modifier at `i` is a modifier.
    fn soft_modifier(&self, i: usize, cx: Cx) -> bool {
        // Before a reserved modifier or a definition, after any other
        // soft modifiers, as in the scanner's `inModifierPosition`.
        // A blank line in between ends the statement.
        let mut j = i + 1;
        while self.t(j) == Some(T::Word) && SOFT_MODIFIERS.contains(&self.s(j)) {
            j += 1;
        }
        if self.t(j) == Some(T::Word) && !(i..j).any(|k| self.blank_line_between(k, k + 1)) {
            let w = self.s(j);
            if MODIFIERS.contains(&w)
                || DEFINITIONS.contains(&w)
                || (w == "case" && (self.is_word(j + 1, "class") || self.is_word(j + 1, "object")))
            {
                return true;
            }
        }
        // At the start of a parameter, as in `(inline x: Int)`,
        // `(using erased x: T)` or `(tracked val x: Int)`.
        let param_start = i > 0
            && (matches!(self.prev_t(i), Some(T::Open(b'(') | T::Comma))
                || (self.is_word(i - 1, "using") && self.using(i - 1)));
        if param_start {
            // A lambda's parameters can go without types, as in
            // `(erased x, y) => y`.
            let named = (self.is_ident_word(j) || self.t(j) == Some(T::Backquoted))
                && (self.is_op(j + 1, ":")
                    || matches!(self.t(j + 1), Some(T::Comma | T::Close(b')'))));
            if j > i + 1 || named || self.is_word(j, "val") || self.is_word(j, "var") {
                return true;
            }
        }
        // `inline` before an `if` or a `match` where an expression
        // starts, rather than as an infix operator or in a pattern. An
        // operator after it other than a prefix one would be an error.
        let prefix = self.t(i + 1) != Some(T::Op) || matches!(self.s(i + 1), "-" | "+" | "!" | "~");
        self.s(i) == "inline"
            && !cx.pattern
            && self.starts_expr(i + 1)
            && prefix
            && !(i > 0 && self.ends_operand(i - 1) && !self.line_between(i - 1, i))
    }

    /// Whether the `using` at `i` starts a clause of parameters or
    /// arguments, as in `(using ctx: Context)` or `f(using ctx)`.
    fn using(&self, i: usize) -> bool {
        i > 0
            && self.prev_t(i) == Some(T::Open(b'('))
            && !matches!(
                self.t(i + 1),
                None | Some(T::Close(_) | T::Comma | T::Dot | T::Semi)
            )
            && !self.is_op(i + 1, ":")
            && !self.is_op(i + 1, "=")
    }

    /// Whether the `extension` at `i` starts extension methods, as in
    /// `extension (x: Int) def f = x`. It starts a statement, and a `(`
    /// or a `[` follows.
    fn extension(&self, i: usize) -> bool {
        let starts =
            i == 0 || self.toks[i].nl || matches!(self.prev_t(i), Some(T::Open(b'{') | T::Semi));
        starts && matches!(self.t(i + 1), Some(T::Open(b'(' | b'[')))
    }

    /// Whether the `derives` at `i`, in the header of a class, starts
    /// the type classes it derives, as in `enum E derives Eq`.
    fn derives(&self, i: usize) -> bool {
        let after_parent = i > 0
            && (self.is_ident_word(i - 1)
                || matches!(self.prev_t(i), Some(T::Backquoted | T::Close(b')' | b']'))));
        let before_class = self.is_ident_word(i + 1) || self.t(i + 1) == Some(T::Backquoted);
        after_parent && before_class
    }

    /// Whether the `as` at `i` renames something in an import or an
    /// export, as in `import a.{b as c}`, or names a context bound, as in
    /// `[T: Ord as ord]`.
    fn as_rename(&self, i: usize, cx: Cx) -> bool {
        if i == 0 {
            return false;
        }
        let before = if cx.import {
            self.is_ident(i - 1)
        } else {
            cx.bound && (self.is_ident(i - 1) || self.prev_t(i) == Some(T::Close(b']')))
        };
        // An import can rename something to an operator.
        let after = self.is_ident_word(i + 1)
            || self.is_word(i + 1, "_")
            || self.t(i + 1) == Some(T::Backquoted)
            || (cx.import && self.t(i + 1) == Some(T::Op) && self.is_ident(i + 1));
        before && after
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

    #[test]
    fn lexes_a_class() {
        use Kind::*;
        assert_eq!(
            tokens("case class A[T](x: Int = 0x1F) extends B { def f = null }"),
            [
                ("case", Keyword),
                ("class", Keyword),
                ("[", Punctuation),
                ("](", Punctuation),
                (":", Punctuation),
                ("=", Operator),
                ("0x1F", Number),
                (")", Punctuation),
                ("extends", Keyword),
                ("{", Punctuation),
                ("def", Keyword),
                ("=", Operator),
                ("null", Constant),
                ("}", Punctuation),
            ]
        );
        assert_eq!(
            identifiers("case class A[T](x: Int) extends B { def f = y }"),
            ["A", "T", "x", "Int", "B", "f", "y"]
        );
    }

    #[test]
    fn keywords_and_literals() {
        assert_eq!(
            kinds_of(
                "then given enum export forSome macro this super _ true null x.type",
                Kind::Keyword
            ),
            [
                "then", "given", "enum", "export", "forSome", "macro", "this", "super", "_", "type"
            ]
        );
        assert_eq!(
            kinds_of("true false null", Kind::Constant),
            ["true", "false", "null"]
        );
        assert_eq!(identifiers("$x _y x_1 café"), ["$x", "_y", "x_1", "café"]);
    }

    #[test]
    fn comments() {
        use Kind::*;
        assert_eq!(
            tokens("/* a /* b */ c */ x // d\r\n/** e */ /*/ f */ /*"),
            [
                ("/* a /* b */ c */", Comment),
                ("// d", Comment),
                ("/** e */", Comment),
                ("/*/ f */", Comment),
                ("/*", Comment),
            ]
        );
        assert_eq!(
            tokens("#!/usr/bin/env -S scala-cli shebang\nval"),
            [
                ("#!/usr/bin/env -S scala-cli shebang", Comment),
                ("val", Keyword)
            ]
        );
        // A `/` that starts a comment ends an operator.
        assert_eq!(tokens("a +// c\nb"), [("+", Operator), ("// c", Comment)]);
    }

    #[test]
    fn names_and_operators() {
        use Kind::*;
        assert_eq!(
            identifiers("foo_+ bar_ x_y_= `type` a_b_1"),
            ["foo_+", "bar_", "x_y_=", "`type`", "a_b_1"]
        );
        // After the `_`, the operator ends the name.
        assert_eq!(identifiers("foo_+bar"), ["foo_+", "bar"]);
        assert_eq!(
            tokens("a :: b +: c |> d ≤ e ⇒ f ← g"),
            [
                ("::", Operator),
                ("+:", Operator),
                ("|>", Operator),
                ("≤", Operator),
                ("⇒", Operator),
                ("←", Operator),
            ]
        );
        assert_eq!(
            tokens("(a, b); c.d"),
            [
                ("(", Punctuation),
                (",", Punctuation),
                (");", Punctuation),
                (".", Punctuation),
            ]
        );
        assert_eq!(
            tokens("x: A => B <: C >: D # E <- f"),
            [
                (":", Punctuation),
                ("=>", Operator),
                ("<:", Operator),
                (">:", Operator),
                ("#", Operator),
                ("<-", Operator),
            ]
        );
    }

    #[test]
    fn numbers() {
        assert_eq!(
            kinds_of(
                "0 1L 0x1F 0XffL 0b1010 1_000 1.5 1.5e10 1e-3 1.5f 2d 1F .5 0.5e+3D 012",
                Kind::Number
            ),
            [
                "0", "1L", "0x1F", "0XffL", "0b1010", "1_000", "1.5", "1.5e10", "1e-3", "1.5f",
                "2d", "1F", ".5", "0.5e+3D", "012"
            ]
        );
        // A name can follow a number.
        assert_eq!(
            tokens("1.toString 1. x 1e 10Lx 1abc"),
            [
                ("1", Kind::Number),
                (".", Kind::Punctuation),
                ("1", Kind::Number),
                (".", Kind::Punctuation),
                ("1", Kind::Number),
                ("10L", Kind::Number),
                ("1", Kind::Number),
            ]
        );
        assert_eq!(
            identifiers("1.toString 1e 10Lx 1abc"),
            ["toString", "e", "x", "abc"]
        );
        // `1..2` is `1`, `.` and `.2`.
        assert_eq!(
            tokens("1..2"),
            [
                ("1", Kind::Number),
                (".", Kind::Punctuation),
                (".2", Kind::Number)
            ]
        );
    }

    #[test]
    fn strings_and_escapes() {
        use Kind::*;
        assert_eq!(
            tokens(r#""a\n\t\"\\\u00e9\uuu0041\s\q\101""#),
            [
                ("\"a", String),
                (r#"\n\t\"\\\u00e9\uuu0041\s"#, Escape),
                ("\\q\\101\"", String),
            ]
        );
        // A string ends with its line.
        assert_eq!(
            tokens("\"open\nval"),
            [("\"open", String), ("val", Keyword)]
        );
        // A string between `"""`s has no escapes, and takes in the quotes
        // after its closing ones.
        assert_eq!(
            tokens("\"\"\"a\\n\n\"\" b\"\"\"\" val"),
            [("\"\"\"a\\n\n\"\" b\"\"\"\"", String), ("val", Keyword)]
        );
        assert_eq!(tokens("\"\" x"), [("\"\"", String)]);
    }

    #[test]
    fn interpolated_strings() {
        use Kind::*;
        assert_eq!(
            tokens(r#"s"a $x ${f("b")} $$ $" \n""#),
            [
                ("\"a ", String),
                ("$", Punctuation),
                (" ", String),
                ("${", Punctuation),
                ("(", Punctuation),
                ("\"b\"", String),
                (")}", Punctuation),
                (" ", String),
                ("$$", Escape),
                (" ", String),
                ("$\"", Escape),
                (" ", String),
                ("\\n", Escape),
                ("\"", String),
            ]
        );
        assert_eq!(identifiers(r#"s"a $x ${f("b")}""#), ["s", "x", "f"]);
        // `raw` leaves escapes alone, and a backslash keeps a quote from
        // ending the string.
        assert_eq!(tokens(r#"raw"a\n\"b" x"#), [("\"a\\n\\\"b\"", String)]);
        // On several lines, a backslash means nothing to the scanner.
        assert_eq!(
            tokens("f\"\"\"a\n$this \\\"\"\" x"),
            [
                ("\"\"\"a\n", String),
                ("$", Punctuation),
                ("this", Keyword),
                (" ", String),
                ("\\\"", Escape),
                ("\"\"", String),
            ]
        );
        // Interpolations nest.
        assert_eq!(kinds_of(r#"s"${s"${1}"}" + 2"#, Number), ["1", "2"]);
        // A reserved word before a quote isn't an interpolator.
        assert_eq!(identifiers(r#"if"a""#), [] as [&str; 0]);
        // A string on one line ends with it, with its interpolations.
        assert_eq!(
            tokens("s\"a ${b\nval"),
            [("\"a ", String), ("${", Punctuation), ("val", Keyword)]
        );
    }

    #[test]
    fn characters_and_quotes() {
        use Kind::*;
        assert_eq!(
            tokens(r"'a' '\n' '\'' '+' ' ' '{'"),
            [
                ("'a'", String),
                ("'", String),
                ("\\n", Escape),
                ("'", String),
                ("'", String),
                ("\\'", Escape),
                ("'", String),
                ("'+'", String),
                ("' '", String),
                ("'{'", String),
            ]
        );
        // A quote of a name, or Scala 2's symbol literal, and quotes and
        // splices of code.
        assert_eq!(
            tokens("'foo '+= '{ x } '[T] ${ y } 'this"),
            [
                ("'", Keyword),
                ("'", Keyword),
                ("+=", Operator),
                ("'", Keyword),
                ("{", Punctuation),
                ("}", Punctuation),
                ("'", Keyword),
                ("[", Punctuation),
                ("]", Punctuation),
                ("$", Keyword),
                ("{", Punctuation),
                ("}", Punctuation),
                ("'this", Keyword),
            ]
        );
        assert_eq!(identifiers("'foo"), ["foo"]);
        // A quoted operator is an operator, even `@` or `:`.
        assert_eq!(
            tokens("'@ ':"),
            [
                ("'", Keyword),
                ("@", Operator),
                ("'", Keyword),
                (":", Operator)
            ]
        );
        // The scanner reads a name before a `'` as an interpolator.
        assert_eq!(
            tokens("x'a' @y'b'"),
            [("'a'", String), ("@", Attribute), ("'b'", String)]
        );
        assert_eq!(identifiers("x'a' @y'b'"), ["x", "y"]);
        // A dedented string.
        assert_eq!(
            tokens("'''\n  a'b\n  ''' x"),
            [("'''\n  a'b\n  '''", String)]
        );
    }

    #[test]
    fn annotations_and_binders() {
        use Kind::*;
        assert_eq!(
            tokens("@main @a.b.C(1) def f(@unused x: Int @uv) = x: @unchecked"),
            [
                ("@main", Attribute),
                ("@a.b.C", Attribute),
                ("(", Punctuation),
                ("1", Number),
                (")", Punctuation),
                ("def", Keyword),
                ("(", Punctuation),
                ("@unused", Attribute),
                (":", Punctuation),
                ("@uv", Attribute),
                (")", Punctuation),
                ("=", Operator),
                (":", Punctuation),
                ("@unchecked", Attribute),
            ]
        );
        assert_eq!(
            kinds_of("case x @ Some(_) => case (a @ _, _ @ B) =>", Operator),
            ["@", "=>", "@", "@", "=>"]
        );
        assert_eq!(
            kinds_of("case x: T @unchecked =>", Attribute),
            ["@unchecked"]
        );
        // An annotation at the start of a line after a name.
        assert_eq!(kinds_of("val x = y\n@main def f", Attribute), ["@main"]);
        // Outside of patterns, and in types in them, `@` starts an
        // annotation.
        assert_eq!(
            kinds_of(
                "class C(using @unused ctx: Ctx)\n\
                 val (x: List[B @unchecked], y) = z\n\
                 case p: ((N @unchecked, T @uv)) => p\n\
                 case _: String | _ @ A() => 1\n\
                 @(deprecated @companionMethod)\n\
                 var v: Int\n\
                 @a val w = 1",
                Attribute
            ),
            [
                "@unused",
                "@unchecked",
                "@unchecked",
                "@uv",
                "@",
                "@companionMethod",
                "@a"
            ]
        );
        // Binders can be capitals or operators, and a pattern can go on
        // over several lines.
        assert_eq!(
            kinds_of(
                "case Rest @ _* => case * @ x => case A(\n  b @ C) =>\nval s\"${R @ _}\" = t\n\
                 case '{ f(${y @ M()}) } =>\n\
                 for (a @ B <- cs; d @ E <- fs) yield 1\nfor\n  x <- y\n  z @ W = x\ndo ()",
                Operator
            ),
            [
                "@", "*", "=>", "*", "@", "=>", "@", "=>", "@", "=", "@", "=>", "@", "<-", "@",
                "<-", "<-", "@", "="
            ]
        );
    }

    #[test]
    fn soft_modifiers() {
        let keywords = |text| {
            kinds_of(text, Kind::Keyword)
                .into_iter()
                .filter(|w| SOFT_MODIFIERS.contains(w))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            keywords(
                "transparent inline def f(inline x: Int) = 1\n\
                 opaque type T = Int\n\
                 open class A(tracked val x: Int)\n\
                 private infix def +(y: Int) = y\n\
                 erased val e = 1\n\
                 into trait I\n\
                 open\n\
                 class B"
            ),
            [
                "transparent",
                "inline",
                "inline",
                "opaque",
                "open",
                "tracked",
                "infix",
                "erased",
                "into",
                "open",
            ]
        );
        assert_eq!(
            keywords("inline if a then b else c; val y = inline x match { case _ => 1 }"),
            ["inline", "inline"]
        );
        // After `using`, in a lambda's parameters, after `x.type`, and
        // after a modifier that ends a line.
        assert_eq!(
            keywords(
                "def f(using erased x: T) = 1\n\
                 g((erased x, y) => y)\n\
                 type T = x.type\n\
                 inline val c = 1\n\
                 transparent\n\
                 trait U"
            ),
            ["erased", "erased", "inline", "transparent"]
        );
        // Elsewhere they're names.
        assert_eq!(
            keywords(
                "val open = 1; def inline(x: Int) = x; f.open(); open(file); f(inline, x); \
                 a inline b; g(opaque = 1); val x: open = y; case inline :: Nil =>"
            ),
            [] as [&str; 0]
        );
        // A blank line ends the statement, as does a definition's name.
        assert_eq!(
            keywords(
                "transparent\n\ninline def f = 1\nclass A(val into: Boolean)\n  into\n\n  def g = 1"
            ),
            ["inline"]
        );
    }

    #[test]
    fn using_clauses() {
        let usings = |text| {
            kinds_of(text, Kind::Keyword)
                .into_iter()
                .filter(|w| *w == "using")
                .count()
        };
        assert_eq!(usings("def f(x: Int)(using ctx: Ctx) = g(using ctx)"), 2);
        assert_eq!(usings("given (using Ord[T]): Ord[List[T]] = ???"), 1);
        assert_eq!(
            usings("val using = 1; f(using); g(using, x); h(using = 1)"),
            0
        );
    }

    #[test]
    fn extensions_and_derives() {
        use Kind::*;
        assert_eq!(
            kinds_of(
                "extension (x: Int)\n  def f = x\nextension [T](xs: List[T]) def g = xs\n\
                 val extension = 1\nextension.f(x)",
                Keyword
            ),
            ["extension", "def", "extension", "def", "val"]
        );
        assert_eq!(
            kinds_of(
                "enum Color derives Eq:\n  case Red\n\
                 case class P(x: Int) extends Q\n  derives Show, Eq\n\
                 x derives y",
                Keyword
            ),
            [
                "enum", "derives", "case", "case", "class", "extends", "derives"
            ]
        );
    }

    #[test]
    fn renames() {
        let ases = |text| {
            kinds_of(text, Kind::Keyword)
                .into_iter()
                .filter(|w| *w == "as")
                .count()
        };
        assert_eq!(ases("import a.{b as c, d as _}\nimport e.f as g"), 3);
        assert_eq!(ases("export x.{y as z}"), 1);
        assert_eq!(ases("def f[T: Ord as ord] = 1"), 1);
        assert_eq!(ases("def f[N: {A, B as b}] = 1\ntype P: V as v"), 2);
        assert_eq!(ases("import Predef.implicitly as ?"), 1);
        assert_eq!(ases("json.as[Foo]; x as y; val as = 1"), 0);
        assert_eq!(ases("import a.b\nx as y"), 0);
    }

    #[test]
    fn end_markers() {
        let ends = |text| {
            kinds_of(text, Kind::Keyword)
                .into_iter()
                .filter(|w| *w == "end")
                .count()
        };
        assert_eq!(ends("object A:\n  def f = 1\nend A\n"), 1);
        assert_eq!(ends("  if x then\n    y\n  end if"), 1);
        assert_eq!(ends("def f =\n  1\nend f // c\n"), 1);
        // `end` must start a line, and nothing may follow the name on it.
        assert_eq!(
            ends("val end = 1\nend + 1\nend\nx.end\na end b\nend f g\nend = 2"),
            0
        );
        assert_eq!(identifiers("end f g"), ["end", "f", "g"]);
    }

    #[test]
    fn xml_literals() {
        use Kind::*;
        assert_eq!(
            tokens("val x = <a href=\"u\" n={1}>t &amp; {y}<!-- c --><b/></a> <c/>\n1"),
            [
                ("val", Keyword),
                ("=", Operator),
                ("<", Punctuation),
                ("a", Keyword),
                ("href", Attribute),
                ("=", Punctuation),
                ("\"u\"", String),
                ("n", Attribute),
                ("={", Punctuation),
                ("1", Number),
                ("}>", Punctuation),
                ("&amp;", Escape),
                ("{", Punctuation),
                ("}", Punctuation),
                ("<!-- c -->", Comment),
                ("<", Punctuation),
                ("b", Keyword),
                ("/></", Punctuation),
                ("a", Keyword),
                (">", Punctuation),
                ("<", Punctuation),
                ("c", Keyword),
                ("/>", Punctuation),
                ("1", Number),
            ]
        );
        // A `<` that touches a name isn't XML.
        assert_eq!(kinds_of("a<b && c <= d", Operator), ["<", "&&", "<="]);
        // A character outside the BMP can't start a tag's name.
        assert_eq!(kinds_of(" <𐐀", Operator), ["<"]);
        // After a pattern, `<-` isn't another element.
        assert_eq!(
            kinds_of("for (case t @ <b>x</b> <- xs) yield t", Operator),
            ["@", "<-"]
        );
        assert_eq!(identifiers("x = <a>{y}</a>"), ["x", "y"]);
    }
}
