//! A lexer for Swift.
//!
//! It follows the lexer of swift-syntax, the parser that the Swift
//! compiler uses, to find where comments, strings, regex literals and
//! the other tokens start and end. That lexer looks at the token before a
//! `/` to decide whether it starts a regex literal, and at the characters
//! around an operator to decide whether it's prefix, postfix or infix,
//! so `Lexer` keeps track of the same things.
//!
//! Most of Swift's keywords are contextual: words such as `get`, `some`,
//! `override` and `async` are keywords only where the parser reads them
//! as such, and names elsewhere. The reserved words, such as `func` and
//! `for`, can be argument labels and member names, where the parser
//! reads them as names. So after lexing, `Words` looks at the tokens
//! around each word to guess what the parser makes of it.
//! `dev/reference/swift` checks both against swift-syntax.
//!
//! Without a parser we can't know what an identifier names, so every
//! identifier gets a color from its name (see `Kind::Identifier`).

use std::cell::Cell;

use super::{Kind, Tokens};

/// What a token is, before we decide which words are keywords.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum T {
    Comment,
    /// A piece of a string or regex literal, including its delimiters.
    Str,
    /// An escape in a string or regex literal, such as `\n`.
    Escape,
    /// The `\(` that starts an interpolation in a string, or the `)`
    /// that ends it.
    Interp,
    Number,
    /// A plain identifier, which may be a contextual keyword.
    Word,
    /// An identifier that is never a keyword: one in backquotes, one that
    /// starts with `$`, or one that the lexer reads to report it.
    Name,
    /// A word that the lexer always reads as a keyword, such as `func`,
    /// `true` or `self`.
    Reserved,
    /// `_`.
    Wildcard,
    Operator,
    /// A `.` on its own.
    Period,
    /// `(`, `[` or `{`, with its byte.
    Open(u8),
    /// `)`, `]` or `}`, with its byte.
    Close(u8),
    Comma,
    Semicolon,
    Colon,
    ColonColon,
    /// `#if`, `#else`, `#elseif`, `#endif`, `#available`, `#unavailable`
    /// or `#sourceLocation`.
    Directive,
    /// Any other `#`, such as the one that starts a macro, as in
    /// `#selector`.
    Pound,
    At,
    Backtick,
    /// A `\` outside of a string, which starts a key path.
    Backslash,
    /// Text that gets no color, such as an editor placeholder or a stray
    /// `*/`.
    Plain,
}

#[derive(Debug, Clone, Copy)]
struct Tok {
    start: usize,
    end: usize,
    t: T,
}

/// The token before the current one, as far as the lexer cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Prev {
    /// The start of the text.
    Start,
    /// `(` or `[`.
    OpenParen,
    /// `{`.
    OpenBrace,
    Comma,
    Colon,
    ColonColon,
    Semicolon,
    /// A `?` that isn't postfix, as in `a ? b : c`.
    InfixQuestion,
    /// A prefix operator, or `&`.
    Prefix,
    /// An infix operator, or `=`.
    Infix,
    /// A postfix operator, or a postfix `!` or `?`.
    Postfix,
    /// `)`, `]` or `}`.
    Close,
    Period,
    /// A reserved word, with its text.
    Keyword,
    /// A token after which a regex literal can start, such as `#if` or a
    /// stray `*/`.
    Other,
    /// A token after which a regex literal can't start, such as a name,
    /// a literal, `->` or `@`.
    Operand,
}

/// What a string literal is like.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StrKind {
    /// Between `"`s, on one line.
    Single,
    /// Between `"""`s.
    Multi,
    /// Between `'`s, which Swift reads to report it.
    Quote,
}

/// What the lexer is inside of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// The text of a string literal, with the number of `#`s around it.
    Str { kind: StrKind, pounds: usize },
    /// The code in an interpolation, with the number of `(`s in it that
    /// are still open.
    Interp { kind: StrKind, parens: usize },
}

/// The reserved words, which the lexer always reads as keywords.
const RESERVED: &[&str] = &[
    "Any",
    "as",
    "associatedtype",
    "break",
    "case",
    "catch",
    "class",
    "continue",
    "default",
    "defer",
    "deinit",
    "do",
    "else",
    "enum",
    "extension",
    "fallthrough",
    "false",
    "fileprivate",
    "for",
    "func",
    "guard",
    "if",
    "import",
    "in",
    "init",
    "inout",
    "internal",
    "is",
    "let",
    "nil",
    "operator",
    "precedencegroup",
    "private",
    "protocol",
    "public",
    "repeat",
    "rethrows",
    "return",
    "self",
    "Self",
    "static",
    "struct",
    "subscript",
    "super",
    "switch",
    "throw",
    "throws",
    "true",
    "try",
    "typealias",
    "var",
    "where",
    "while",
];

struct Lexer<'a> {
    text: &'a str,
    b: &'a [u8],
    pos: usize,
    toks: Vec<Tok>,
    stack: Vec<State>,
    prev: Prev,
    /// The text of the reserved word before the current token, if the
    /// token before it is one.
    prev_word: &'a str,
    /// Set after `try?` and `try!`, where a `/` starts a regex literal
    /// rather than dividing.
    prefer_regex: bool,
    /// The last line that `placeholder_ends` looked at: where it looked
    /// from, where the line ends, and where its last `#>` is.
    placeholder_line: Cell<Option<(usize, usize, Option<usize>)>>,
    /// Where the last string in curly quotes that didn't end started, and
    /// where reading it stopped. One that starts in between stops there
    /// too, so we needn't read it again.
    curly_failed: (usize, usize),
}

impl<'a> Lexer<'a> {
    fn new(text: &'a str) -> Self {
        Lexer {
            text,
            b: text.as_bytes(),
            pos: 0,
            toks: Vec::new(),
            stack: Vec::new(),
            prev: Prev::Start,
            prev_word: "",
            prefer_regex: false,
            placeholder_line: Cell::new(None),
            curly_failed: (0, 0),
        }
    }

    fn at(&self, i: usize) -> Option<u8> {
        self.b.get(i).copied()
    }

    fn char_at(&self, i: usize) -> Option<char> {
        self.text.get(i..)?.chars().next()
    }

    fn push(&mut self, start: usize, end: usize, t: T) {
        if start < end {
            self.toks.push(Tok { start, end, t });
        }
    }

    /// Record a token that the parser sees, and what it means for a `/`
    /// after it.
    fn token(&mut self, start: usize, end: usize, t: T, prev: Prev) {
        self.push(start, end, t);
        self.prev = prev;
        self.prev_word = if prev == Prev::Keyword {
            &self.text[start..end]
        } else {
            ""
        };
    }

    fn run(mut self) -> Vec<Tok> {
        loop {
            match self.stack.last().copied() {
                Some(State::Str { kind, pounds }) => self.string_body(kind, pounds),
                Some(State::Interp { kind, parens }) => {
                    self.trivia(kind != StrKind::Multi);
                    match self.at(self.pos) {
                        None => break,
                        // A string on one line ends with its line, along
                        // with the interpolations in it.
                        Some(b'\n' | b'\r') => {
                            self.stack.pop();
                        }
                        Some(b'(') => {
                            self.set_top(State::Interp {
                                kind,
                                parens: parens + 1,
                            });
                            self.token(self.pos, self.pos + 1, T::Open(b'('), Prev::OpenParen);
                            self.pos += 1;
                        }
                        Some(b')') if parens == 0 => {
                            self.stack.pop();
                            self.token(self.pos, self.pos + 1, T::Interp, Prev::Close);
                            self.pos += 1;
                        }
                        Some(b')') => {
                            self.set_top(State::Interp {
                                kind,
                                parens: parens - 1,
                            });
                            self.token(self.pos, self.pos + 1, T::Close(b')'), Prev::Close);
                            self.pos += 1;
                        }
                        Some(_) => self.normal(),
                    }
                }
                None => {
                    self.trivia(false);
                    if self.pos >= self.b.len() {
                        break;
                    }
                    self.normal();
                }
            }
            if self.pos >= self.b.len() {
                break;
            }
        }
        self.toks
    }

    fn set_top(&mut self, state: State) {
        if let Some(top) = self.stack.last_mut() {
            *top = state;
        }
    }

    /// Skip white space and comments. In the interpolations of a string
    /// on one line, line breaks aren't skipped, because they end the
    /// string.
    fn trivia(&mut self, keep_newlines: bool) {
        while let Some(c) = self.at(self.pos) {
            match c {
                b'\n' | b'\r' if keep_newlines => return,
                b' ' | b'\t' | b'\n' | b'\r' | 0x0B | 0x0C | 0 => self.pos += 1,
                b'/' if self.at(self.pos + 1) == Some(b'/') => {
                    let start = self.pos;
                    while !matches!(self.at(self.pos), None | Some(b'\n' | b'\r')) {
                        self.pos += 1;
                    }
                    self.push(start, self.pos, T::Comment);
                }
                b'/' if self.at(self.pos + 1) == Some(b'*') => {
                    let start = self.pos;
                    self.block_comment();
                    self.push(start, self.pos, T::Comment);
                }
                _ if c.is_ascii() => {
                    // Every other character that can be in Swift code
                    // starts a token. The rest are errors that the lexer
                    // skips.
                    if c.is_ascii_graphic() {
                        return;
                    }
                    self.pos += 1;
                }
                _ => {
                    let Some(ch) = self.char_at(self.pos) else {
                        return;
                    };
                    if ch == '\u{FEFF}' || !(is_ident_cont(ch) || is_op_start(ch) || is_curly(ch)) {
                        self.pos += ch.len_utf8();
                    } else {
                        return;
                    }
                }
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

    /// Lex one token outside of a string, at a character that starts
    /// one.
    fn normal(&mut self) {
        let prefer_regex = std::mem::take(&mut self.prefer_regex);
        let start = self.pos;
        let Some(c) = self.char_at(start) else {
            return;
        };
        let one = |l: &mut Self, t, prev| {
            l.pos += 1;
            l.token(start, start + 1, t, prev);
        };
        match c {
            '@' => one(self, T::At, Prev::Operand),
            '(' | '[' => one(self, T::Open(c as u8), Prev::OpenParen),
            '{' => one(self, T::Open(b'{'), Prev::OpenBrace),
            ')' | ']' | '}' => one(self, T::Close(c as u8), Prev::Close),
            ',' => one(self, T::Comma, Prev::Comma),
            ';' => one(self, T::Semicolon, Prev::Semicolon),
            '\\' => one(self, T::Backslash, Prev::Operand),
            ':' if self.at(start + 1) == Some(b':') => {
                self.pos += 2;
                self.token(start, start + 2, T::ColonColon, Prev::ColonColon);
            }
            ':' => one(self, T::Colon, Prev::Colon),
            '#' => self.pound(),
            '!' | '?' if self.left_bound(start) => {
                if self.prev_word == "try" {
                    self.prefer_regex = true;
                }
                one(self, T::Operator, Prev::Postfix);
            }
            '<' if self.placeholder() => {}
            '$' => self.dollar(),
            '0'..='9' => self.number(),
            '"' | '\'' => self.string(0),
            '`' => self.backtick(),
            c if c == '_' || c.is_ascii_alphabetic() || (!c.is_ascii() && is_ident_start(c)) => {
                self.word();
            }
            c if is_op_start(c) => self.operator(prefer_regex),
            '\u{201C}' => {
                // A string in curly quotes, which the lexer reads as a
                // name to report it.
                self.pos += c.len_utf8();
                if let Some(end) = self.curly_string() {
                    self.pos = end;
                }
                self.token(start, self.pos, T::Name, Prev::Operand);
            }
            '\u{201D}' => {
                self.pos += c.len_utf8();
                self.token(start, self.pos, T::Plain, Prev::Other);
            }
            c => {
                // A character that can go on with a name but not start
                // one, such as a combining mark. The lexer reads it and
                // the characters after it as a name, to report it.
                self.pos += c.len_utf8();
                self.skip_ident_cont();
                self.token(start, self.pos, T::Name, Prev::Operand);
            }
        }
    }

    fn skip_ident_cont(&mut self) {
        while let Some(c) = self.char_at(self.pos) {
            if !is_ident_cont(c) {
                break;
            }
            self.pos += c.len_utf8();
        }
    }

    fn word(&mut self) {
        let start = self.pos;
        let c = self.char_at(start).map_or(1, char::len_utf8);
        self.pos += c;
        self.skip_ident_cont();
        let word = &self.text[start..self.pos];
        if word == "_" {
            self.token(start, self.pos, T::Wildcard, Prev::Operand);
        } else if RESERVED.contains(&word) {
            self.token(start, self.pos, T::Reserved, Prev::Keyword);
        } else {
            self.token(start, self.pos, T::Word, Prev::Operand);
        }
    }

    /// `$0`, `$x`, or `$` on its own, all of which are names.
    fn dollar(&mut self) {
        let start = self.pos;
        self.pos += 1;
        self.skip_ident_cont();
        self.token(start, self.pos, T::Name, Prev::Operand);
    }

    /// A name in backquotes, such as `` `class` `` or `` `a b` ``. One
    /// that isn't closed on its line is only a backquote.
    fn backtick(&mut self) {
        let start = self.pos;
        let rest = &self.b[start + 1..];
        let end = rest.iter().position(|&c| matches!(c, b'`' | b'\n' | b'\r'));
        if let Some(n) = end
            && rest[n] == b'`'
        {
            self.pos = start + n + 2;
            self.token(start, self.pos, T::Name, Prev::Operand);
        } else {
            self.pos += 1;
            self.token(start, self.pos, T::Backtick, Prev::Operand);
        }
    }

    /// An editor placeholder such as `<#name#>`, which gets no color.
    /// Returns false if there's none here.
    fn placeholder(&mut self) -> bool {
        let start = self.pos;
        if self.at(start + 1) != Some(b'#') {
            return false;
        }
        let mut i = start + 2;
        while let Some(c) = self.at(i) {
            i += 1;
            match c {
                b'\n' => return false,
                b'<' if self.at(i) == Some(b'#') => return false,
                b'#' if self.at(i) == Some(b'>') => {
                    self.pos = i + 1;
                    self.token(start, self.pos, T::Plain, Prev::Operand);
                    return true;
                }
                _ => {}
            }
        }
        false
    }

    /// Find the end of a string in curly quotes, after its opening quote.
    /// It ends at a straight or curly closing quote on the same line, and
    /// not at all if there's an interpolation or an error first.
    fn curly_string(&mut self) -> Option<usize> {
        let start = self.pos;
        let (from, stop) = self.curly_failed;
        if from < start && start <= stop {
            return None;
        }
        let end = self.curly_end(start);
        if let Err(stop) = end {
            self.curly_failed = (start, stop);
        }
        end.ok()
    }

    /// Read a string in curly quotes from `i`. Returns where it ends, or
    /// where reading it stopped.
    fn curly_end(&self, mut i: usize) -> Result<usize, usize> {
        loop {
            let c = self.char_at(i).ok_or(i)?;
            match c {
                '\\' => match self.char_at(i + 1).ok_or(i)? {
                    '0' | 'n' | 'r' | 't' | '"' | '\'' | '\\' => i += 2,
                    'u' => i = self.unicode_escape(i + 2).ok_or(i)?,
                    _ => return Err(i),
                },
                '"' | '\u{201D}' => return Ok(i + c.len_utf8()),
                // Including line breaks.
                c if c.is_ascii_control() => return Err(i),
                c => i += c.len_utf8(),
            }
        }
    }

    /// Where an operator at `start` is bound on its left, because a
    /// character other than white space, an opening bracket or a
    /// separator comes right before it.
    fn left_bound(&self, start: usize) -> bool {
        if start == 0 {
            return false;
        }
        match self.b[start - 1] {
            b' ' | b'\r' | b'\n' | b'\t' | b'(' | b'[' | b'{' | b',' | b';' | b':' | 0 => false,
            // The end of a block comment counts as white space.
            b'/' => start < 2 || self.b[start - 2] != b'*',
            // So does a no-break space.
            0xA0 => start < 2 || self.b[start - 2] != 0xC2,
            _ => true,
        }
    }

    /// Whether an operator that ends at `end` is bound on its right.
    fn right_bound(&self, end: usize, left: bool) -> bool {
        match self.at(end) {
            None
            | Some(b' ' | b'\r' | b'\n' | b'\t' | b')' | b']' | b'}' | b',' | b';' | b':' | 0) => {
                false
            }
            // `^` in `x^.y` is postfix, but in `^.y` it's prefix.
            Some(b'.') => !left,
            // A comment counts as white space.
            Some(b'/') => !matches!(self.at(end + 1), Some(b'/' | b'*')),
            Some(0xC2) => self.at(end + 1) != Some(0xA0),
            Some(_) => true,
        }
    }

    /// What the operator in `start..end` is, for the token after it.
    fn operator_prev(&self, start: usize, end: usize) -> Prev {
        let left = self.left_bound(start);
        let right = self.right_bound(end, left);
        let op = &self.text[start..end];
        match op {
            "=" => return Prev::Infix,
            "&" if !left && right => return Prev::Prefix,
            "." => return Prev::Period,
            "?" if left => return Prev::Postfix,
            "?" => return Prev::InfixQuestion,
            "->" => return Prev::Operand,
            "*/" => return Prev::Other,
            _ if op.len() > 2 && op.contains("*/") => return Prev::Other,
            _ => {}
        }
        match (left, right) {
            (true, false) => Prev::Postfix,
            (false, true) => Prev::Prefix,
            _ => Prev::Infix,
        }
    }

    fn operator(&mut self, prefer_regex: bool) {
        let start = self.pos;
        let first = self.char_at(start).unwrap_or(' ');
        self.pos += first.len_utf8();
        // `.` can only go on with an operator that starts with `.`, and an
        // editor placeholder ends one.
        loop {
            if self.at(self.pos) == Some(b'.') && first != '.' {
                break;
            }
            if self.b[self.pos..].starts_with(b"<#") && self.placeholder_ends(self.pos) {
                break;
            }
            match self.char_at(self.pos) {
                Some(c) if is_op_cont(c) => self.pos += c.len_utf8(),
                _ => break,
            }
        }
        let mut end = self.pos;
        // The first `/` in the operator may start a regex literal.
        if let Some(slash) = self.b[start..end].iter().position(|&c| c == b'/')
            && let Some(regex_end) = self.operator_regex(start + slash, start, end, prefer_regex)
        {
            if slash > 0 {
                let prev = self.operator_prev(start, start + slash);
                let t = if slash == 1 && first == '.' {
                    T::Period
                } else {
                    T::Operator
                };
                self.token(start, start + slash, t, prev);
            }
            self.regex(start + slash, regex_end);
            return;
        }
        // A `//` or `/*` after the first character starts a comment.
        if end - start > 2
            && let Some(i) = self.b[start + 1..end]
                .windows(2)
                .position(|w| w[0] == b'/' && matches!(w[1], b'/' | b'*'))
        {
            end = start + 1 + i;
            self.pos = end;
        }
        let prev = self.operator_prev(start, end);
        let op = &self.text[start..end];
        let t = if op == "." {
            T::Period
        } else if prev == Prev::Other {
            T::Plain
        } else {
            T::Operator
        };
        self.token(start, end, t, prev);
    }

    /// Whether an editor placeholder at `i` ends on its line.
    fn placeholder_ends(&self, i: usize) -> bool {
        let last = match self.placeholder_line.get() {
            Some((from, end, last)) if from <= i && i < end => last,
            _ => {
                let rest = &self.b[i..];
                let end = i + rest.iter().position(|&c| c == b'\n').unwrap_or(rest.len());
                let last = self.b[i..end]
                    .windows(2)
                    .rposition(|w| w == b"#>")
                    .map(|p| i + p);
                self.placeholder_line.set(Some((i, end, last)));
                last
            }
        };
        last.is_some_and(|l| l >= i)
    }

    /// Whether a regex literal can start after the token before this one.
    fn regex_position(&self) -> bool {
        match self.prev {
            Prev::Start
            | Prev::OpenParen
            | Prev::OpenBrace
            | Prev::Comma
            | Prev::Colon
            | Prev::Semicolon
            | Prev::InfixQuestion
            | Prev::Prefix
            | Prev::Infix
            | Prev::Other => true,
            Prev::Keyword => !matches!(
                self.prev_word,
                "true" | "false" | "Any" | "nil" | "self" | "Self" | "super"
            ),
            Prev::ColonColon | Prev::Postfix | Prev::Close | Prev::Period | Prev::Operand => false,
        }
    }

    /// Whether the `/` at `slash`, in the operator `start..end`, starts a
    /// regex literal, and where that ends.
    fn operator_regex(
        &self,
        slash: usize,
        start: usize,
        end: usize,
        prefer_regex: bool,
    ) -> Option<usize> {
        let left = self.left_bound(start);
        if left || matches!(self.prev_word, "func" | "operator") {
            return None;
        }
        let right = self.right_bound(end, left);
        let mut must = false;
        if !right {
            must = prefer_regex;
            if !must && !self.regex_position() {
                return None;
            }
            // After these, `/` is more likely to divide, or to be an
            // operator passed as an argument, as in `reduce(0, /)`.
            if !matches!(
                self.prev,
                Prev::OpenParen | Prev::Comma | Prev::Colon | Prev::ColonColon
            ) {
                must = true;
            }
        }
        self.scan_regex(slash, must)
    }

    /// Find the end of a regex literal that starts at `start`, at its
    /// first `#` or its `/`, the way the lexer does. Returns `None` if
    /// it's not one, which only happens when `must` is false.
    fn scan_regex(&self, start: usize, must: bool) -> Option<usize> {
        let b = self.b;
        let mut i = start;
        while self.at(i) == Some(b'#') {
            i += 1;
        }
        let pounds = i - start;
        if self.at(i) != Some(b'/') {
            return None;
        }
        let open = i;
        i += 1;
        let mut first_newline = None;
        if pounds == 0 {
            match self.at(i) {
                Some(b' ' | b'\t') if !must => return None,
                Some(b'*' | b'/') => return None,
                _ => {}
            }
            if open > 0 && b[open - 1] == b'*' {
                return None;
            }
        } else {
            // An extended literal such as `#/` followed by a line break
            // goes on for several lines.
            let mut j = i;
            while matches!(self.at(j), Some(b' ' | b'\t')) {
                j += 1;
            }
            if matches!(self.at(j), Some(b'\n' | b'\r')) {
                first_newline = Some(j);
                i = j;
            }
        }
        let multiline = first_newline.is_some();
        let unterminated = |at: usize| must.then_some(at);
        let mut groups = 0usize;
        let mut classes = 0usize;
        let mut last_space = None;
        loop {
            if self.at(i) == Some(b'/') {
                let mut j = i + 1;
                let mut close = 0;
                if pounds > 0 {
                    while self.at(j) == Some(b'#') {
                        close += 1;
                        j += 1;
                    }
                }
                if close >= pounds {
                    if close == 0 {
                        if matches!(self.at(j), Some(b'*' | b'/')) {
                            return unterminated(i);
                        }
                        if last_space.is_some_and(|s| s + 1 == i) && !must {
                            return None;
                        }
                    }
                    return Some(j);
                }
            }
            let Some(c) = self.char_at(i) else {
                return unterminated(first_newline.unwrap_or(i));
            };
            let at = i;
            i += c.len_utf8();
            match c {
                '\n' | '\r' if !multiline => return unterminated(at),
                '\\' => {
                    let Some(c) = self.char_at(i) else {
                        return unterminated(first_newline.unwrap_or(i));
                    };
                    if matches!(c, '\n' | '\r') && !multiline {
                        return unterminated(i);
                    }
                    i += c.len_utf8();
                }
                '(' if classes == 0 => groups += 1,
                ')' if classes == 0 => {
                    if groups == 0 {
                        if !must {
                            return None;
                        }
                    } else {
                        groups -= 1;
                    }
                }
                '[' => classes += 1,
                ']' => classes = classes.saturating_sub(1),
                // The lexer takes a tab in a literal on one line for an
                // error before it gets here, so only a space counts.
                ' ' => last_space = Some(at),
                '\t' if multiline => last_space = Some(at),
                _ => {}
            }
        }
    }

    /// Record the regex literal in `start..end`, with its escapes.
    fn regex(&mut self, start: usize, end: usize) {
        let mut plain = start;
        let mut i = start;
        while i < end {
            if self.b[i] == b'\\' && i + 1 < end {
                let len = self.char_at(i + 1).map_or(1, char::len_utf8);
                self.push(plain, i, T::Str);
                self.push(i, i + 1 + len, T::Escape);
                i += 1 + len;
                plain = i;
            } else {
                i += 1;
            }
        }
        self.push(plain, end, T::Str);
        self.pos = end;
        self.prev = Prev::Operand;
        self.prev_word = "";
    }

    /// A `#`: a shebang line, a raw string, an extended regex literal, a
    /// directive such as `#if`, or a `#` on its own.
    fn pound(&mut self) {
        let start = self.pos;
        // The lexer takes the text after a NUL for the start of a file.
        if (start == 0 || self.b[start - 1] == 0) && self.at(start + 1) == Some(b'!') {
            while !matches!(self.at(self.pos), None | Some(b'\n' | b'\r')) {
                self.pos += 1;
            }
            self.token(start, self.pos, T::Comment, Prev::Operand);
            return;
        }
        let mut i = start;
        while self.at(i) == Some(b'#') {
            i += 1;
        }
        if self.at(i) == Some(b'"') {
            self.pos = i;
            self.string(i - start);
            return;
        }
        if let Some(end) = self.scan_regex(start, true) {
            self.regex(start, end);
            return;
        }
        // The lexer reads letters and `_`s after the `#`, so `#if_x` is a
        // `#` and a name.
        let letters = self.b[start + 1..]
            .iter()
            .take_while(|&&c| c.is_ascii_alphabetic() || c == b'_')
            .count();
        let word = &self.text[start + 1..start + 1 + letters];
        if matches!(
            word,
            "sourceLocation" | "if" | "else" | "elseif" | "endif" | "available" | "unavailable"
        ) {
            self.pos = start + 1 + letters;
            let prev = if matches!(word, "if" | "else" | "elseif" | "endif") {
                Prev::Other
            } else {
                Prev::Operand
            };
            self.token(start, self.pos, T::Directive, prev);
        } else {
            self.pos += 1;
            self.token(start, self.pos, T::Pound, Prev::Operand);
        }
    }

    /// A number, from its first digit. The lexer reads any letters and
    /// digits right after one as part of it, to report them.
    fn number(&mut self) {
        let start = self.pos;
        let b = self.b;
        let digits = |mut i: usize, ok: fn(u8) -> bool| {
            while i < b.len() && (ok(b[i]) || b[i] == b'_') {
                i += 1;
            }
            i
        };
        let end = match (b[start], self.at(start + 1)) {
            (b'0', Some(b'x')) => self.hex_number(start + 2),
            (b'0', Some(b'o')) => self.based_number(start + 2, |c| matches!(c, b'0'..=b'7')),
            (b'0', Some(b'b')) => self.based_number(start + 2, |c| matches!(c, b'0' | b'1')),
            _ => {
                let mut i = digits(start, |c| c.is_ascii_digit());
                let fraction = self.at(i) == Some(b'.')
                    && self.at(i + 1).is_some_and(|c| c.is_ascii_digit())
                    && self.prev != Prev::Period;
                if fraction || matches!(self.at(i), Some(b'e' | b'E')) {
                    if fraction {
                        i = digits(i + 1, |c| c.is_ascii_digit());
                    }
                    if matches!(self.at(i), Some(b'e' | b'E')) {
                        i = self.exponent(i + 1);
                    }
                    i
                } else if self.at(i) == Some(b'.') {
                    i
                } else {
                    self.ident_cont_end(i)
                }
            }
        };
        self.pos = end;
        self.token(start, end, T::Number, Prev::Operand);
    }

    /// Skip the characters that can go on with a name, from `i`.
    fn ident_cont_end(&self, mut i: usize) -> usize {
        while let Some(c) = self.char_at(i) {
            if !is_ident_cont(c) {
                break;
            }
            i += c.len_utf8();
        }
        i
    }

    /// The rest of an exponent after its `e` or `p`, from `i`.
    fn exponent(&self, mut i: usize) -> usize {
        if matches!(self.at(i), Some(b'+' | b'-')) {
            i += 1;
        }
        if !self.at(i).is_some_and(|c| c.is_ascii_digit()) {
            return self.ident_cont_end(i);
        }
        while self.at(i).is_some_and(|c| c.is_ascii_digit() || c == b'_') {
            i += 1;
        }
        self.ident_cont_end(i)
    }

    /// An octal or binary number, from the digit after `0o` or `0b`.
    fn based_number(&self, mut i: usize, ok: fn(u8) -> bool) -> usize {
        if self.at(i).is_some_and(|c| !ok(c)) {
            return self.ident_cont_end(i);
        }
        while self.at(i).is_some_and(|c| ok(c) || c == b'_') {
            i += 1;
        }
        self.ident_cont_end(i)
    }

    /// A hexadecimal number, from the digit after `0x`. It can have a
    /// fraction and a binary exponent, as in `0x1.8p3`.
    fn hex_number(&self, mut i: usize) -> usize {
        let hex = |c: Option<u8>| c.is_some_and(|c| c.is_ascii_hexdigit());
        match self.at(i) {
            None => return i,
            Some(c) if !c.is_ascii_hexdigit() => return self.ident_cont_end(i),
            _ => {}
        }
        while self
            .at(i)
            .is_some_and(|c| c.is_ascii_hexdigit() || c == b'_')
        {
            i += 1;
        }
        if !matches!(self.at(i), Some(b'.' | b'p' | b'P')) {
            return self.ident_cont_end(i);
        }
        let mut dot = None;
        if self.at(i) == Some(b'.') {
            dot = Some(i);
            // `0xff.description` is a member of an integer.
            if self.at(i + 1).is_some() && !hex(self.at(i + 1)) {
                return i;
            }
            i += 1;
            while self
                .at(i)
                .is_some_and(|c| c.is_ascii_hexdigit() || c == b'_')
            {
                i += 1;
            }
            if !matches!(self.at(i), Some(b'p' | b'P')) {
                if self.at(i + 1).is_some_and(|c| !c.is_ascii_digit()) {
                    return dot.unwrap_or(i);
                }
                return i;
            }
        }
        // The `p` of the exponent.
        i += 1;
        let signed = matches!(self.at(i), Some(b'+' | b'-'));
        if signed {
            i += 1;
        }
        if self.at(i).is_some_and(|c| !c.is_ascii_digit()) {
            if let Some(dot) = dot
                && self.at(dot + 1).is_some_and(|c| !c.is_ascii_digit())
                && !signed
            {
                return dot;
            }
            return self.ident_cont_end(i);
        }
        while self.at(i).is_some_and(|c| c.is_ascii_digit() || c == b'_') {
            i += 1;
        }
        self.ident_cont_end(i)
    }

    /// The opening quote of a string, after `pounds` `#`s at the start of
    /// a raw string.
    fn string(&mut self, pounds: usize) {
        let start = self.pos - pounds;
        let b = self.b;
        let q = self.pos;
        let kind = if b[q] == b'\'' {
            StrKind::Quote
        } else if !b[q..].starts_with(b"\"\"\"") || self.single_line_raw(q, pounds) {
            StrKind::Single
        } else {
            StrKind::Multi
        };
        self.pos = q + if kind == StrKind::Multi { 3 } else { 1 };
        self.push(start, self.pos, T::Str);
        self.prev = Prev::Operand;
        self.prev_word = "";
        self.stack.push(State::Str { kind, pounds });
    }

    /// Whether a raw string that starts with `"""` at `q` is a string on
    /// one line, as in `#"""#`, because a `"` and its `#`s close it on the
    /// same line.
    fn single_line_raw(&self, q: usize, pounds: usize) -> bool {
        if pounds == 0 {
            return false;
        }
        let mut i = q + 3;
        if self.delim_end(i, pounds).is_some() {
            return true;
        }
        while !matches!(self.at(i), None | Some(b'\n' | b'\r')) {
            if self.b[i] == b'"' && self.delim_end(i + 1, pounds).is_some() {
                return true;
            }
            i += 1;
        }
        false
    }

    /// Where the `#`s of a raw string's delimiter end, if at least
    /// `pounds` of them come at `i`. Like the lexer, this takes one `#`
    /// more than it needs if there is one, so in a string that starts
    /// with `#"`, `\##(` starts an interpolation.
    fn delim_end(&self, i: usize, pounds: usize) -> Option<usize> {
        if pounds == 0 {
            return Some(i);
        }
        let n = self.pounds(i);
        (n >= pounds).then_some(i + n.min(pounds + 1))
    }

    /// The number of `#`s at `i` that end a string with `pounds` of them.
    fn closing_pounds(&self, i: usize, pounds: usize) -> usize {
        if pounds == 0 { 0 } else { self.pounds(i) }
    }

    /// The number of `#`s at `i`.
    fn pounds(&self, i: usize) -> usize {
        self.b[i.min(self.b.len())..]
            .iter()
            .take_while(|&&c| c == b'#')
            .count()
    }

    /// Lex the text of a string up to its end, the end of its line if it
    /// can't go on to the next, or an interpolation.
    fn string_body(&mut self, kind: StrKind, pounds: usize) {
        let b = self.b;
        let mut plain = self.pos;
        let mut i = self.pos;
        loop {
            let Some(c) = self.char_at(i) else {
                self.push(plain, i, T::Str);
                self.pos = i;
                self.stack.pop();
                return;
            };
            let after = match c {
                '\\' | '"' => self.delim_end(
                    i + if c == '"' && kind == StrKind::Multi {
                        3
                    } else {
                        1
                    },
                    pounds,
                ),
                _ => None,
            };
            match c {
                '\\' if let Some(after) = after => {
                    if self.at(after) == Some(b'(') {
                        self.push(plain, i, T::Str);
                        self.push(i, after + 1, T::Interp);
                        self.pos = after + 1;
                        self.prev = Prev::OpenParen;
                        self.prev_word = "";
                        self.stack.push(State::Interp { kind, parens: 0 });
                        return;
                    }
                    // In a multi-line string, a backslash at the end of a
                    // line leaves out the line break.
                    let mut j = after;
                    while matches!(self.at(j), Some(b' ' | b'\t')) {
                        j += 1;
                    }
                    if kind == StrKind::Multi && matches!(self.at(j), Some(b'\n' | b'\r')) {
                        self.push(plain, i, T::Str);
                        self.push(i, after, T::Escape);
                        i = j;
                        plain = j;
                        continue;
                    }
                    match self.escape(after) {
                        Ok(end) => {
                            self.push(plain, i, T::Str);
                            self.push(i, end, T::Escape);
                            i = end;
                            plain = end;
                        }
                        Err(end) => i = end,
                    }
                }
                '\n' | '\r' if kind != StrKind::Multi => {
                    self.push(plain, i, T::Str);
                    self.pos = i;
                    self.stack.pop();
                    return;
                }
                // The closing quote takes all the `#`s after it.
                '"' if kind == StrKind::Single && after.is_some() => {
                    return self.close_string(plain, i + 1 + self.closing_pounds(i + 1, pounds));
                }
                '"' if kind == StrKind::Multi
                    && b[i..].starts_with(b"\"\"\"")
                    && after.is_some() =>
                {
                    return self.close_string(plain, i + 3 + self.closing_pounds(i + 3, pounds));
                }
                '\'' if kind == StrKind::Quote => return self.close_string(plain, i + 1),
                c => i += c.len_utf8(),
            }
        }
    }

    fn close_string(&mut self, plain: usize, end: usize) {
        self.push(plain, end, T::Str);
        self.pos = end;
        self.stack.pop();
        self.prev = Prev::Operand;
        self.prev_word = "";
    }

    /// Read an escape in a string after its backslash and `#`s, at `i`.
    /// Returns where it ends if it's valid, and where the lexer goes on
    /// if it isn't.
    fn escape(&self, i: usize) -> Result<usize, usize> {
        match self.at(i) {
            Some(b'0' | b'n' | b'r' | b't' | b'"' | b'\'' | b'\\') => Ok(i + 1),
            Some(b'u') if self.at(i + 1) == Some(b'{') => self.unicode_escape(i + 1).ok_or(i + 1),
            // The lexer takes a letter or digit after the backslash into
            // the escape that isn't valid.
            Some(c) if c.is_ascii_alphanumeric() => Err(i + 1),
            _ => Err(i),
        }
    }

    /// Read `{1F600}` at `i`, after the `\u` of an escape. Returns where
    /// it ends if it's valid.
    fn unicode_escape(&self, i: usize) -> Option<usize> {
        if self.at(i) != Some(b'{') {
            return None;
        }
        let digits = self.b[i + 1..]
            .iter()
            .take_while(|c| c.is_ascii_hexdigit())
            .count();
        let end = i + 1 + digits;
        if self.at(end) != Some(b'}') || !(1..=8).contains(&digits) {
            return None;
        }
        let value = u32::from_str_radix(&self.text[i + 1..end], 16).ok()?;
        char::from_u32(value)?;
        Some(end + 1)
    }
}

/// The ranges of characters that can go on with a name, from the
/// recommendations for C and C++ that Swift follows. They're sorted.
const IDENT_CONT: &[(u32, u32)] = &[
    (0xA8, 0xA8),
    (0xAA, 0xAA),
    (0xAD, 0xAD),
    (0xAF, 0xAF),
    (0xB2, 0xB5),
    (0xB7, 0xBA),
    (0xBC, 0xBE),
    (0xC0, 0xD6),
    (0xD8, 0xF6),
    (0xF8, 0xFF),
    (0x100, 0x167F),
    (0x1681, 0x180D),
    (0x180F, 0x1FFF),
    (0x200B, 0x200D),
    (0x202A, 0x202E),
    (0x203F, 0x2040),
    (0x2054, 0x2054),
    (0x2060, 0x206F),
    (0x2070, 0x218F),
    (0x2460, 0x24FF),
    (0x2776, 0x2793),
    (0x2C00, 0x2DFF),
    (0x2E80, 0x2FFF),
    (0x3004, 0x3007),
    (0x3021, 0x302F),
    (0x3031, 0x303F),
    (0x3040, 0xD7FF),
    (0xF900, 0xFD3D),
    (0xFD40, 0xFDCF),
    (0xFDF0, 0xFE44),
    (0xFE47, 0xFFF8),
    (0x10000, 0x1FFFD),
    (0x20000, 0x2FFFD),
    (0x30000, 0x3FFFD),
    (0x40000, 0x4FFFD),
    (0x50000, 0x5FFFD),
    (0x60000, 0x6FFFD),
    (0x70000, 0x7FFFD),
    (0x80000, 0x8FFFD),
    (0x90000, 0x9FFFD),
    (0xA0000, 0xAFFFD),
    (0xB0000, 0xBFFFD),
    (0xC0000, 0xCFFFD),
    (0xD0000, 0xDFFFD),
    (0xE0000, 0xEFFFD),
];

fn in_ranges(c: char, ranges: &[(u32, u32)]) -> bool {
    let c = c as u32;
    let i = ranges.partition_point(|&(_, hi)| hi < c);
    ranges.get(i).is_some_and(|&(lo, _)| lo <= c)
}

fn is_ident_cont(c: char) -> bool {
    if c.is_ascii() {
        return c.is_ascii_alphanumeric() || c == '_' || c == '$';
    }
    in_ranges(c, IDENT_CONT)
}

/// Combining marks can go on with a name but not start one.
const COMBINING: &[(u32, u32)] = &[
    (0x300, 0x36F),
    (0x1DC0, 0x1DFF),
    (0x20D0, 0x20FF),
    (0xFE20, 0xFE2F),
];

fn is_ident_start(c: char) -> bool {
    if c.is_ascii() {
        return c.is_ascii_alphabetic() || c == '_';
    }
    is_ident_cont(c) && !in_ranges(c, COMBINING)
}

/// The characters other than ASCII that can start an operator: symbols,
/// arrows, dingbats and box drawing. They're sorted.
const OP_START: &[(u32, u32)] = &[
    (0xA1, 0xA7),
    (0xA9, 0xA9),
    (0xAB, 0xAC),
    (0xAE, 0xAE),
    (0xB0, 0xB1),
    (0xB6, 0xB6),
    (0xBB, 0xBB),
    (0xBF, 0xBF),
    (0xD7, 0xD7),
    (0xF7, 0xF7),
    (0x2016, 0x2017),
    (0x2020, 0x2027),
    (0x2030, 0x203E),
    (0x2041, 0x2053),
    (0x2055, 0x205E),
    (0x2190, 0x23FF),
    (0x2500, 0x2775),
    (0x2794, 0x2BFF),
    (0x2E00, 0x2E7F),
    (0x3001, 0x3003),
    (0x3008, 0x3030),
];

fn is_op_start(c: char) -> bool {
    if c.is_ascii() {
        return "/=-+*%<>!&|^~.?".contains(c);
    }
    in_ranges(c, OP_START)
}

/// Combining marks and variation selectors can go on with an operator.
const OP_CONT: &[(u32, u32)] = &[
    (0x300, 0x36F),
    (0x1DC0, 0x1DFF),
    (0x20D0, 0x20FF),
    (0xFE00, 0xFE0F),
    (0xFE20, 0xFE2F),
    (0xE0100, 0xE01EF),
];

fn is_op_cont(c: char) -> bool {
    is_op_start(c) || in_ranges(c, OP_CONT)
}

/// Curly quotes, which the lexer reads to report them.
fn is_curly(c: char) -> bool {
    matches!(c, '\u{201C}' | '\u{201D}')
}

pub fn lex(text: &str, out: &mut Tokens) {
    let toks = Lexer::new(text).run();
    let mut words = Words::new(text, &toks);
    words.decide();
    words.emit(out);
}

/// The modifiers that a declaration can start with, other than the
/// reserved ones such as `public` and `static`.
const MODIFIERS: &[&str] = &[
    "__consuming",
    "__setter_access",
    "_const",
    "_local",
    "async",
    "borrowing",
    "consuming",
    "convenience",
    "distributed",
    "dynamic",
    "final",
    "indirect",
    "infix",
    "isolated",
    "lazy",
    "mutating",
    "nonisolated",
    "nonmutating",
    "open",
    "optional",
    "override",
    "package",
    "postfix",
    "prefix",
    "required",
    "sending",
    "unowned",
    "weak",
];

/// The modifiers that can have a detail in parentheses, as in
/// `private(set)` or `unowned(unsafe)`.
const DETAILED: &[&str] = &[
    "fileprivate",
    "internal",
    "nonisolated",
    "package",
    "private",
    "public",
    "unowned",
];

/// The reserved words that start a declaration.
const DECLARATIONS: &[&str] = &[
    "associatedtype",
    "case",
    "class",
    "deinit",
    "enum",
    "extension",
    "func",
    "import",
    "init",
    "inout",
    "let",
    "operator",
    "precedencegroup",
    "protocol",
    "struct",
    "subscript",
    "typealias",
    "var",
];

/// The reserved words that are modifiers.
const RESERVED_MODIFIERS: &[&str] = &["fileprivate", "internal", "private", "public", "static"];

/// The words that name an accessor, as in `get` or `willSet`.
const ACCESSORS: &[&str] = &[
    "get",
    "set",
    "didSet",
    "willSet",
    "unsafeAddress",
    "addressWithOwner",
    "addressWithNativeOwner",
    "unsafeMutableAddress",
    "mutableAddressWithOwner",
    "mutableAddressWithNativeOwner",
    "_read",
    "_modify",
    "init",
    "borrow",
    "mutate",
];

/// The modifiers that an accessor can have, as in `mutating get`.
const ACCESSOR_MODIFIERS: &[&str] = &[
    "__consuming",
    "consuming",
    "borrowing",
    "mutating",
    "nonmutating",
    "yielding",
];

/// The words that can come before the type of a parameter, as in
/// `borrowing T`.
const TYPE_SPECIFIERS: &[&str] = &[
    "__shared",
    "__owned",
    "isolated",
    "_const",
    "borrowing",
    "consuming",
    "sending",
];

/// The words that an availability list can have, as in
/// `@available(*, deprecated, renamed: "f")`.
const AVAILABILITY: &[&str] = &[
    "message",
    "renamed",
    "introduced",
    "deprecated",
    "obsoleted",
    "unavailable",
    "noasync",
];

/// The attributes whose arguments are availability lists.
const AVAILABILITY_ATTRIBUTES: &[&str] = &["available", "_spi_available", "backDeployed"];

/// What a declaration we're in the middle of can have after it in
/// braces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decl {
    None,
    /// A `var` or `let`, which can have accessors. With an initializer,
    /// as in `var x = 1 { didSet { ... } }`, it can only have observers.
    Binding {
        init: bool,
    },
    /// A `subscript`, which has accessors.
    Subscript,
    /// A `precedencegroup`, whose braces hold its relations.
    PrecedenceGroup,
}

/// Decides what each word means from the tokens around it.
struct Words<'a> {
    text: &'a str,
    toks: &'a [Tok],
    /// The indexes of the tokens that the parser sees, which leaves out
    /// comments, escapes, and the pieces of a string after its first.
    sig: Vec<usize>,
    /// For each token in `sig`, the position in `sig` of the bracket that
    /// matches it, if it's a bracket that has one.
    pair: Vec<Option<usize>>,
    /// For each token in `sig`, the position in `sig` of the innermost
    /// bracket that it's inside of.
    parent: Vec<Option<usize>>,
    /// Whether each token in `sig` is in a `where` clause, as in
    /// `where Element == Int`.
    in_where: Vec<bool>,
    /// The colors of the tokens in `sig` that we've decided.
    kinds: Vec<Option<Kind>>,
    /// Numbers that the parser reads as versions, as in `macOS 10.15`,
    /// whose periods are punctuation.
    versions: Vec<bool>,
}

impl<'a> Words<'a> {
    fn new(text: &'a str, toks: &'a [Tok]) -> Self {
        let mut sig = Vec::new();
        for (i, t) in toks.iter().enumerate() {
            match t.t {
                T::Comment | T::Escape => {}
                T::Str if i > 0 && matches!(toks[i - 1].t, T::Str | T::Escape) => {}
                _ => sig.push(i),
            }
        }
        let n = sig.len();
        let mut pair = vec![None; n];
        let mut parent = vec![None; n];
        let mut in_where = vec![false; n];
        // The open brackets, and for each kind of bracket, the indexes in
        // `open` of the ones of that kind.
        let mut open: Vec<usize> = Vec::new();
        let mut kinds: [Vec<usize>; 3] = Default::default();
        // Whether we're in a `where` clause inside each open bracket, and
        // outside of them all first.
        let mut wheres = vec![false];
        for (k, &i) in sig.iter().enumerate() {
            parent[k] = open.last().copied();
            in_where[k] = wheres.last() == Some(&true);
            let t = toks[i].t;
            let c = text.as_bytes()[toks[i].start];
            let kind = match c {
                b'(' | b')' | b'\\' => 0,
                b'[' | b']' => 1,
                _ => 2,
            };
            match t {
                T::Open(_) | T::Interp if c != b')' => {
                    if let Some(w) = wheres.last_mut() {
                        *w &= c != b'{';
                    }
                    kinds[kind].push(open.len());
                    open.push(k);
                    wheres.push(false);
                }
                // A closer closes the innermost bracket of its kind, and
                // the ones inside that. One that matches nothing closes
                // nothing.
                T::Close(_) | T::Interp => {
                    if let Some(p) = kinds[kind].pop() {
                        let o = open[p];
                        open.truncate(p);
                        wheres.truncate(p + 1);
                        for of_kind in &mut kinds {
                            while of_kind.last().is_some_and(|&x| x >= p) {
                                of_kind.pop();
                            }
                        }
                        pair[o] = Some(k);
                        pair[k] = Some(o);
                    }
                }
                T::Reserved if &text[toks[i].start..toks[i].end] == "where" => {
                    if let Some(w) = wheres.last_mut() {
                        *w = true;
                    }
                }
                T::Semicolon => {
                    if let Some(w) = wheres.last_mut() {
                        *w = false;
                    }
                }
                _ => {}
            }
        }
        Words {
            text,
            toks,
            sig,
            pair,
            parent,
            in_where,
            kinds: vec![None; n],
            versions: vec![false; n],
        }
    }

    fn tok(&self, k: usize) -> Option<&Tok> {
        self.toks.get(*self.sig.get(k)?)
    }

    fn t(&self, k: usize) -> Option<T> {
        self.tok(k).map(|t| t.t)
    }

    fn prev_t(&self, k: usize) -> Option<T> {
        self.t(k.checked_sub(1)?)
    }

    fn word(&self, k: usize) -> &'a str {
        self.tok(k).map_or("", |t| &self.text[t.start..t.end])
    }

    fn prev_word(&self, k: usize) -> &'a str {
        k.checked_sub(1).map_or("", |k| self.word(k))
    }

    /// Whether the tokens at `a` and `b` touch.
    fn adjacent(&self, a: usize, b: usize) -> bool {
        match (self.tok(a), self.tok(b)) {
            (Some(x), Some(y)) => x.end == y.start,
            _ => false,
        }
    }

    /// Whether a line break comes between the tokens at `a` and `b`.
    fn newline_between(&self, a: usize, b: usize) -> bool {
        match (self.tok(a), self.tok(b)) {
            (Some(x), Some(y)) => self.text[x.end..y.start].contains(['\n', '\r']),
            _ => false,
        }
    }

    /// Whether the token at `k` starts a line.
    fn starts_line(&self, k: usize) -> bool {
        k == 0 || self.newline_between(k - 1, k)
    }

    /// Decide the colors of the words, in order, keeping track of the
    /// declarations whose braces can hold accessors.
    fn decide(&mut self) {
        // The declaration that each open bracket is in the middle of,
        // with the whole text first.
        let mut decls = vec![Decl::None];
        // The positions of the open brackets.
        let mut open: Vec<usize> = Vec::new();
        for k in 0..self.sig.len() {
            let t = self.t(k);
            if let Some(T::Word | T::Reserved) = t
                && self.kinds[k].is_none()
            {
                let kind = if t == Some(T::Word) {
                    self.word_kind(k)
                } else {
                    self.reserved_kind(k)
                };
                self.kinds[k] = Some(kind);
            }
            // A binding ends with its line, unless the next line goes on
            // with it.
            if matches!(decls.last(), Some(Decl::Binding { .. }))
                && self.starts_line(k)
                && k > 0
                && !matches!(
                    t,
                    Some(T::Open(b'{') | T::Operator | T::Period | T::Close(_))
                )
                && !matches!(self.prev_t(k), Some(T::Operator | T::Comma | T::Colon))
                && let Some(d) = decls.last_mut()
            {
                *d = Decl::None;
            }
            let decl = decls.last().copied().unwrap_or(Decl::None);
            match t {
                Some(T::At) => self.attribute(k),
                Some(T::Pound)
                    if self.adjacent(k, k + 1) && self.t(k + 1).is_some_and(is_wordlike) =>
                {
                    self.kinds[k] = Some(Kind::Keyword);
                    // The name can follow its module, as in
                    // `#Testing::sourceLocation`.
                    let name = if self.t(k + 2) == Some(T::ColonColon)
                        && self.t(k + 3).is_some_and(is_wordlike)
                    {
                        self.kinds[k + 1] = Some(Kind::Identifier);
                        k + 3
                    } else {
                        k + 1
                    };
                    self.kinds[name] = Some(Kind::Keyword);
                }
                Some(T::Directive) if matches!(self.word(k), "#available" | "#unavailable") => {
                    self.availability(k + 1);
                }
                Some(T::Directive) if self.word(k) == "#sourceLocation" => {
                    for j in [k + 2, k + 6] {
                        if matches!(self.word(j), "file" | "line")
                            && self.t(j + 1) == Some(T::Colon)
                        {
                            self.kinds[j] = Some(Kind::Keyword);
                        }
                    }
                }
                Some(T::Reserved) => {
                    let new = match self.word(k) {
                        "var" | "let" if self.at_decl_start(k) => {
                            Some(Decl::Binding { init: false })
                        }
                        "subscript" if self.kinds[k] == Some(Kind::Keyword) => {
                            Some(Decl::Subscript)
                        }
                        "precedencegroup" => Some(Decl::PrecedenceGroup),
                        _ => None,
                    };
                    if let (Some(new), Some(d)) = (new, decls.last_mut()) {
                        *d = new;
                    }
                }
                Some(T::Operator)
                    if self.word(k) == "=" && matches!(decl, Decl::Binding { .. }) =>
                {
                    if let Some(d) = decls.last_mut() {
                        *d = Decl::Binding { init: true };
                    }
                }
                Some(T::Comma) if matches!(decl, Decl::Binding { .. }) => {
                    if let Some(d) = decls.last_mut() {
                        *d = Decl::Binding { init: false };
                    }
                }
                Some(T::Semicolon) => {
                    if let Some(d) = decls.last_mut() {
                        *d = Decl::None;
                    }
                }
                _ => {}
            }
            match t {
                Some(T::Open(c)) => {
                    if c == b'{' {
                        match decl {
                            Decl::Binding { init: false } | Decl::Subscript => self.accessors(k),
                            Decl::Binding { init: true } if self.observers(k) => self.accessors(k),
                            Decl::PrecedenceGroup => self.precedence_group(k),
                            _ => {}
                        }
                        if let Some(d) = decls.last_mut() {
                            *d = Decl::None;
                        }
                    }
                    open.push(k);
                    decls.push(Decl::None);
                }
                Some(T::Interp) if self.word(k).starts_with('\\') => {
                    open.push(k);
                    decls.push(Decl::None);
                }
                Some(T::Close(_) | T::Interp) => {
                    if let Some(o) = self.pair[k]
                        && let Some(p) = open.iter().rposition(|&x| x == o)
                    {
                        open.truncate(p);
                        decls.truncate(p + 1);
                    }
                }
                _ => {}
            }
        }
    }

    /// Write out the tokens with the colors we decided.
    fn emit(&self, out: &mut Tokens) {
        let mut kinds: Vec<Option<Kind>> = self.toks.iter().map(|t| base_kind(t.t)).collect();
        let mut versions = vec![false; self.toks.len()];
        for (k, &i) in self.sig.iter().enumerate() {
            if let Some(kind) = self.kinds[k] {
                kinds[i] = Some(kind);
            }
            versions[i] = self.versions[k];
        }
        for ((t, kind), version) in self.toks.iter().zip(kinds).zip(versions) {
            if version {
                // A version's periods separate its numbers.
                let mut start = t.start;
                for (n, _) in self.text[t.start..t.end].match_indices('.') {
                    out.push(start..t.start + n, Kind::Number);
                    out.push(t.start + n..t.start + n + 1, Kind::Punctuation);
                    start = t.start + n + 1;
                }
                out.push(start..t.end, Kind::Number);
            } else if t.t == T::Operator && is_key_path_operator(&self.text[t.start..t.end]) {
                // The parser reads each `.` on its own.
                for (n, c) in self.text[t.start..t.end].char_indices() {
                    let kind = if c == '.' {
                        Kind::Punctuation
                    } else {
                        Kind::Operator
                    };
                    out.push(t.start + n..t.start + n + 1, kind);
                }
            } else if let Some(kind) = kind {
                out.push(t.start..t.end, kind);
            }
        }
    }

    /// Color the name of the attribute whose `@` is at `k`, as in `@objc`
    /// or `@Foo.Bar`, and the words in its arguments that are keywords.
    fn attribute(&mut self, k: usize) {
        let mut j = k + 1;
        if !self.t(j).is_some_and(is_wordlike) {
            return;
        }
        let name = self.word(j);
        self.kinds[j] = Some(Kind::Attribute);
        while self.t(j + 1) == Some(T::Period)
            && self.adjacent(j, j + 1)
            && self.adjacent(j + 1, j + 2)
            && matches!(self.t(j + 2), Some(T::Word | T::Name))
        {
            self.kinds[j + 1] = Some(Kind::Attribute);
            self.kinds[j + 2] = Some(Kind::Attribute);
            j += 2;
        }
        if self.t(j + 1) != Some(T::Open(b'(')) {
            return;
        }
        if AVAILABILITY_ATTRIBUTES.contains(&name) {
            self.availability(j + 1);
        }
        // Labels that these attributes read as keywords.
        let labels: &[&str] = match name {
            "_documentation" => &["visibility", "metadata"],
            "backDeployed" => &["before"],
            "_originallyDefinedIn" => &["module"],
            _ => &[],
        };
        let close = self.pair[j + 1].unwrap_or(self.sig.len());
        for l in j + 2..close {
            if self.t(l) == Some(T::Word)
                && labels.contains(&self.word(l))
                && self.t(l + 1) == Some(T::Colon)
                && matches!(self.t(l - 1), Some(T::Open(b'(') | T::Comma))
            {
                self.kinds[l] = Some(Kind::Keyword);
            }
        }
    }

    /// Color the words of the availability list in the parentheses at
    /// `k`, as in `(macOS 10.15, *)` or `(*, deprecated, message: "m")`.
    fn availability(&mut self, k: usize) {
        if self.t(k) != Some(T::Open(b'(')) {
            return;
        }
        let close = self.pair[k].unwrap_or(self.sig.len());
        // Each argument starts after the `(` or a `,`.
        let mut j = k + 1;
        while j < close {
            if self.t(j) == Some(T::Word) && AVAILABILITY.contains(&self.word(j)) {
                self.kinds[j] = Some(Kind::Keyword);
            } else if matches!(self.t(j), Some(T::Word | T::Name))
                && self.t(j + 1) == Some(T::Number)
            {
                // A platform and its version.
                self.versions[j + 1] = self.word(j + 1).contains('.');
            }
            // Skip to the next argument.
            while j < close && self.t(j) != Some(T::Comma) {
                if let (Some(T::Colon | T::Word | T::Name), Some(T::Number)) =
                    (self.t(j), self.t(j + 1))
                {
                    self.versions[j + 1] = self.word(j + 1).contains('.');
                }
                j = match self.t(j) {
                    Some(T::Open(_)) => self.pair[j].unwrap_or(close),
                    _ => j,
                } + 1;
            }
            j += 1;
        }
    }

    /// Whether the braces at `k`, after a variable with an initializer,
    /// hold observers such as `didSet`, rather than a trailing closure.
    fn observers(&self, k: usize) -> bool {
        matches!(self.word(k + 1), "didSet" | "willSet" | "init") || self.t(k + 1) == Some(T::At)
    }

    /// Color the accessors in the braces at `k`, as in
    /// `{ get async throws }` or `{ mutating set(v) { ... } }`. The parser
    /// reads them as accessors as long as each one starts with the name
    /// of one, after attributes and modifiers. Otherwise the braces hold
    /// the body of a getter, and have no accessors.
    fn accessors(&mut self, k: usize) {
        let close = self.pair[k].unwrap_or(self.sig.len());
        let mut j = k + 1;
        while j < close {
            while self.t(j) == Some(T::At) {
                j += 2;
                while self.t(j) == Some(T::Period) && self.adjacent(j - 1, j) {
                    j += 2;
                }
                if self.t(j) == Some(T::Open(b'(')) {
                    j = self.pair[j].unwrap_or(close) + 1;
                }
            }
            let modifiers = j;
            while self.t(j) == Some(T::Word) && ACCESSOR_MODIFIERS.contains(&self.word(j)) {
                j += 1;
            }
            if !(matches!(self.t(j), Some(T::Word | T::Reserved))
                && ACCESSORS.contains(&self.word(j)))
            {
                return;
            }
            self.kinds[modifiers..=j].fill(Some(Kind::Keyword));
            let accessor = self.word(j);
            j += 1;
            if matches!(accessor, "set" | "willSet" | "didSet" | "init")
                && self.t(j) == Some(T::Open(b'('))
            {
                j = self.pair[j].unwrap_or(close) + 1;
            }
            loop {
                match self.word(j) {
                    "async" | "reasync" if self.t(j) == Some(T::Word) => {
                        self.kinds[j] = Some(Kind::Keyword);
                        j += 1;
                    }
                    "throws" | "rethrows" if self.t(j) == Some(T::Reserved) => {
                        j += 1;
                        if self.t(j) == Some(T::Open(b'(')) && self.adjacent(j - 1, j) {
                            j = self.pair[j].unwrap_or(close) + 1;
                        }
                    }
                    _ => break,
                }
            }
            if self.t(j) == Some(T::Open(b'{')) {
                j = self.pair[j].unwrap_or(close) + 1;
            }
        }
    }

    /// Color the relations in the braces of a precedence group at `k`, as
    /// in `{ higherThan: A associativity: left }`.
    fn precedence_group(&mut self, k: usize) {
        let close = self.pair[k].unwrap_or(self.sig.len());
        for j in k + 1..close {
            if self.t(j) != Some(T::Word) {
                continue;
            }
            let label = matches!(
                self.word(j),
                "higherThan" | "lowerThan" | "associativity" | "assignment"
            ) && self.t(j + 1) == Some(T::Colon);
            let value = matches!(self.word(j), "left" | "right" | "none")
                && self.t(j - 1) == Some(T::Colon)
                && self.word(j - 2) == "associativity";
            if label || value {
                self.kinds[j] = Some(Kind::Keyword);
            }
        }
    }

    fn reserved_kind(&self, k: usize) -> Kind {
        let word = self.word(k);
        // After a `.`, a reserved word is the name of a member, except
        // for these.
        if self.prev_t(k) == Some(T::Period) && !matches!(word, "init" | "self" | "Self") {
            return Kind::Identifier;
        }
        if word != "inout" && self.is_label(k) {
            return Kind::Identifier;
        }
        // The label of a trailing closure, as in `} catch: {`.
        if self.prev_t(k) == Some(T::Close(b'}'))
            && self.t(k + 1) == Some(T::Colon)
            && !self.newline_between(k - 1, k)
        {
            return Kind::Identifier;
        }
        // The role of an attached macro, as in `@attached(extension)`.
        if matches!(self.prev_t(k), Some(T::Open(b'(') | T::Comma))
            && matches!(self.t(k + 1), Some(T::Comma | T::Close(b')')))
            && self.enclosing(k).is_some_and(|o| {
                o > 0
                    && self.kinds[o - 1] == Some(Kind::Attribute)
                    && matches!(self.word(o - 1), "attached" | "freestanding")
            })
        {
            return Kind::Identifier;
        }
        match word {
            "true" | "false" | "nil" => Kind::Constant,
            _ => Kind::Keyword,
        }
    }

    /// Whether the word at `k` is an argument label, as in `f(for: x)`,
    /// `a[i, default: 0]` or `func f(in x: Int)`, or the name of a
    /// parameter, as in `func f(_ in: Int)`. A label in a compound name,
    /// as in `f(for:)`, stays a keyword.
    fn is_label(&self, k: usize) -> bool {
        // A label comes first in an argument or parameter, maybe after
        // attributes, and the name of a parameter comes after its label.
        let second = matches!(
            self.prev_t(k),
            Some(T::Word | T::Name | T::Wildcard | T::Reserved)
        ) && self.kinds[k - 1] != Some(Kind::Attribute);
        let lead = if second { k - 1 } else { k };
        if !self.starts_argument(lead) {
            return false;
        }
        let colon = match self.t(k + 1) {
            Some(T::Colon) => k + 1,
            Some(T::Word | T::Name | T::Wildcard | T::Reserved)
                if !second && self.t(k + 2) == Some(T::Colon) =>
            {
                k + 2
            }
            _ => return false,
        };
        let compound = self.adjacent(colon, colon + 1)
            && match self.t(colon + 1) {
                Some(T::Close(b')')) => true,
                Some(T::Word | T::Reserved | T::Wildcard) => {
                    self.t(colon + 2) == Some(T::Colon) && self.adjacent(colon + 1, colon + 2)
                }
                _ => false,
            };
        if compound {
            return false;
        }
        match self.enclosing(k) {
            Some(o) if self.t(o) == Some(T::Interp) => true,
            Some(o) if self.t(o) == Some(T::Open(b'(')) => {
                // This attribute has a `for:` of its own.
                o == 0 || self.word(o - 1) != "_dynamicReplacement"
            }
            // The brackets of a subscript touch what they follow.
            Some(o) if self.t(o) == Some(T::Open(b'[')) => {
                o > 0
                    && self.adjacent(o - 1, o)
                    && (matches!(
                        self.t(o - 1),
                        Some(T::Word | T::Name | T::Reserved | T::Close(_))
                    ) || matches!(self.word(o - 1), "?" | "!"))
            }
            _ => false,
        }
    }

    /// Whether the token at `k` starts an argument or a parameter: it
    /// comes after a `(`, `[` or `,`, or after the attributes of a
    /// parameter, as in `(@ViewBuilder else content: ...)`.
    fn starts_argument(&self, k: usize) -> bool {
        let mut p = k;
        loop {
            match self.prev_t(p) {
                Some(T::Open(b'(' | b'[') | T::Comma) => return true,
                Some(T::Interp) => return self.word(p - 1).starts_with('\\'),
                Some(T::Word | T::Name | T::Period)
                    if self.kinds[p - 1] == Some(Kind::Attribute) =>
                {
                    p -= 1;
                }
                Some(T::At) => p -= 1,
                // The generic arguments of an attribute, as in
                // `@Builder<A> content: ...`.
                Some(T::Operator) if self.word(p - 1).bytes().all(|c| c == b'>') => {
                    match self.generic_start(p - 1) {
                        Some(m) if m > 0 && self.kinds[m - 1] == Some(Kind::Attribute) => p = m,
                        _ => return false,
                    }
                }
                _ => return false,
            }
        }
    }

    /// The position in `sig` of the bracket that the token at `k` is
    /// inside of.
    fn enclosing(&self, k: usize) -> Option<usize> {
        self.parent.get(k).copied().flatten()
    }

    /// Whether a declaration can start at `k`: at the start of a
    /// statement, or after attributes or modifiers.
    fn at_decl_start(&self, k: usize) -> bool {
        let Some(p) = k.checked_sub(1) else {
            return true;
        };
        let after_modifier = match self.t(p) {
            Some(T::Open(b'{') | T::Close(b'}') | T::Semicolon | T::Directive) => return true,
            _ if self.kinds[p] == Some(Kind::Attribute) => true,
            Some(T::Word) => {
                self.kinds[p] == Some(Kind::Keyword) && MODIFIERS.contains(&self.prev_word(k))
            }
            Some(T::Reserved) => {
                RESERVED_MODIFIERS.contains(&self.prev_word(k)) || self.prev_word(k) == "class"
            }
            // The `)` of a modifier's detail, as in `private(set)`, or of
            // an attribute's arguments.
            Some(T::Close(b')')) => self.pair[p].is_some_and(|o| {
                o > 0
                    && (self.kinds[o - 1] == Some(Kind::Attribute)
                        || DETAILED.contains(&self.word(o - 1))
                            && self.kinds[o - 1] == Some(Kind::Keyword))
            }),
            // The arguments of `@abi` hold a declaration.
            Some(T::Open(b'(')) => p > 0 && self.kinds[p - 1] == Some(Kind::Attribute),
            _ => false,
        };
        after_modifier || (self.newline_between(p, k) && !self.continues(p))
    }

    /// Whether the token at `k`, at the end of a line, makes the next
    /// line go on with the same statement.
    fn continues(&self, k: usize) -> bool {
        match self.t(k) {
            // A `:` at the end of a line usually ends the label of a case.
            Some(T::Comma | T::Open(_) | T::Period | T::Backslash | T::At) => true,
            // An infix operator, which isn't bound to the token before it.
            Some(T::Operator) => k == 0 || !self.adjacent(k - 1, k),
            _ => false,
        }
    }

    /// Whether the modifier at `k` starts a declaration: whether, after
    /// it and any other modifiers, comes a word that starts one.
    fn is_modifier(&self, k: usize) -> bool {
        let mut j = k;
        loop {
            let word = self.word(j);
            let modifier = match self.t(j) {
                Some(T::Word) => MODIFIERS.contains(&word),
                Some(T::Reserved) => RESERVED_MODIFIERS.contains(&word),
                _ => false,
            };
            if !modifier {
                break;
            }
            j += 1;
            // `open(x)` is more likely a call.
            if word != "open" && DETAILED.contains(&word) && self.t(j) == Some(T::Open(b'(')) {
                match self.pair[j] {
                    Some(c) => j = c + 1,
                    None => return false,
                }
            }
        }
        match self.t(j) {
            Some(T::Reserved) => DECLARATIONS.contains(&self.word(j)),
            Some(T::Word) => match self.word(j) {
                "actor" | "macro" => matches!(self.t(j + 1), Some(T::Word | T::Name)),
                "_compilerInitialized" => true,
                _ => false,
            },
            Some(T::Pound) => true,
            _ => false,
        }
    }

    /// Whether the token at `k` comes where the parser reads a type, so
    /// that a word such as `some` or `borrowing` before one is a keyword.
    fn at_type(&self, k: usize) -> bool {
        // A word followed by a name and a `:` is the label of a parameter,
        // as in `f(sending x: Int)`.
        if matches!(self.t(k + 1), Some(T::Word | T::Name | T::Wildcard))
            && self.t(k + 2) == Some(T::Colon)
        {
            return false;
        }
        if self.prev_t(k) == Some(T::Operator)
            && matches!(self.prev_word(k), "?" | "!")
            && k >= 2
            && self.word(k - 2) == "as"
        {
            return true;
        }
        match self.prev_t(k) {
            Some(T::Colon | T::Open(b'(' | b'[') | T::Comma) => true,
            Some(T::Operator) => matches!(self.prev_word(k), "->" | "<" | "&"),
            Some(T::Reserved) => matches!(self.prev_word(k), "as" | "is" | "inout" | "repeat"),
            Some(T::Word) => {
                self.kinds[k - 1] == Some(Kind::Keyword)
                    && (TYPE_SPECIFIERS.contains(&self.prev_word(k))
                        || matches!(self.prev_word(k), "some" | "any" | "each"))
            }
            _ => self.kinds.get(k.wrapping_sub(1)) == Some(&Some(Kind::Attribute)),
        }
    }

    /// Whether a type starts at `k`, on the same line as the token before.
    fn type_follows(&self, k: usize) -> bool {
        if self.newline_between(k - 1, k) {
            return false;
        }
        match self.t(k) {
            Some(T::Word | T::Name | T::Open(b'(' | b'[') | T::At) => true,
            Some(T::Reserved) => matches!(self.word(k), "Self" | "Any"),
            Some(T::Operator) => self.word(k) == "~",
            _ => false,
        }
    }

    /// Whether the word at `k` starts an expression with the expression
    /// after it, as `copy` does in `copy x`. `postfix` says whether a
    /// `.`, `(` or `[` after the word goes with it instead, as in
    /// `copy(x)`.
    fn prefixes(&self, k: usize, postfix: bool, closure: bool) -> bool {
        let next = k + 1;
        if self.starts_line(next) {
            return false;
        }
        match self.t(next) {
            Some(T::Word | T::Name | T::Wildcard | T::Number | T::Str) => true,
            Some(T::At | T::Backslash | T::Pound) => true,
            Some(T::Operator) => {
                // A prefix operator, or `&`, touches what follows it.
                self.adjacent(next, next + 1) && !self.adjacent(k, next)
            }
            Some(T::Reserved) => matches!(
                self.word(next),
                "Any"
                    | "Self"
                    | "self"
                    | "super"
                    | "init"
                    | "true"
                    | "false"
                    | "nil"
                    | "repeat"
                    | "try"
                    | "if"
                    | "switch"
            ),
            Some(T::Period | T::Open(b'(' | b'[')) => !postfix && !self.adjacent(k, next),
            Some(T::Open(b'{')) => closure,
            _ => false,
        }
    }

    /// Whether the `Type` or `Protocol` at `k`, after a `.`, makes a
    /// metatype, as in `T.Type`. That only happens in a type. In an
    /// expression such as `T.Type.self`, it's the name of a member.
    fn metatype(&self, k: usize) -> bool {
        let mut next = k + 1;
        while self.t(next) == Some(T::Operator) && matches!(self.word(next), "?" | "!") {
            next += 1;
        }
        if self.word(next + 1) == "self" && self.t(next) == Some(T::Period) {
            return false;
        }
        // Find the start of the type before the `.`.
        let mut j = k - 1;
        loop {
            let Some(before) = j.checked_sub(1) else {
                return false;
            };
            j = match self.t(before) {
                Some(T::Close(b')')) => match self.pair[before] {
                    Some(o) => o,
                    None => return false,
                },
                Some(T::Word | T::Name | T::Reserved) => before,
                Some(T::Operator) if matches!(self.word(before), "?" | "!") => {
                    j = before;
                    continue;
                }
                // Generic arguments, as in `Array<Int>.Type`.
                Some(T::Operator) if self.word(before).bytes().all(|c| c == b'>') => {
                    match self.generic_start(before) {
                        Some(m) => {
                            j = m;
                            continue;
                        }
                        None => return false,
                    }
                }
                _ => return false,
            };
            if j == 0 || self.t(j - 1) != Some(T::Period) {
                break;
            }
            j -= 1;
        }
        // A type in brackets that's called is an expression, as in
        // `[Any.Type]()`.
        if self.prev_t(j) == Some(T::Open(b'['))
            && let Some(close) = self.pair[j - 1]
            && self.t(close + 1) == Some(T::Open(b'('))
            && self.adjacent(close, close + 1)
        {
            return false;
        }
        self.at_type(j) || (self.prev_word(j) == "==" && self.in_where[j])
    }

    /// The position of the `<` that opens the generic arguments that end
    /// with the `>` at `k`, as in `Array<Int>`.
    fn generic_start(&self, k: usize) -> Option<usize> {
        let mut depth = 0;
        let mut m = k;
        loop {
            let w = self.word(m);
            match self.t(m) {
                Some(T::Operator) if w.bytes().all(|c| c == b'>') => depth += w.len(),
                Some(T::Operator) if w.bytes().all(|c| c == b'<') => {
                    depth = depth.saturating_sub(w.len());
                    if depth == 0 {
                        return Some(m);
                    }
                }
                Some(T::Open(b'{') | T::Close(b'}') | T::Semicolon) | None => return None,
                _ => {}
            }
            m = m.checked_sub(1)?;
        }
    }

    /// Whether the token before `k` ends an operand, such as a name, a
    /// literal or a `)`.
    fn after_operand(&self, k: usize) -> bool {
        if self.starts_line(k) {
            return false;
        }
        match self.prev_t(k) {
            Some(T::Word | T::Name | T::Number | T::Str | T::Close(_)) => true,
            Some(T::Reserved) => matches!(
                self.prev_word(k),
                "self" | "Self" | "super" | "true" | "false" | "nil" | "Any"
            ),
            _ => false,
        }
    }

    fn word_kind(&self, k: usize) -> Kind {
        let word = self.word(k);
        let prev = self.prev_t(k);
        if prev == Some(T::Period) {
            return if matches!(word, "Type" | "Protocol") && self.metatype(k) {
                Kind::Keyword
            } else {
                Kind::Identifier
            };
        }
        // The name of a declaration, as in `func async()` or `case some`.
        if prev == Some(T::Reserved)
            && matches!(
                self.prev_word(k),
                "case" | "func" | "var" | "let" | "typealias" | "associatedtype"
            )
        {
            return Kind::Identifier;
        }
        if self.is_label(k) {
            return Kind::Identifier;
        }
        let keyword = match word {
            // A capture in a closure, as in `{ [weak self] in`.
            "weak" | "unowned"
                if matches!(prev, Some(T::Open(b'[') | T::Comma))
                    && self
                        .enclosing(k)
                        .is_some_and(|o| self.t(o) == Some(T::Open(b'[')))
                    && (matches!(self.t(k + 1), Some(T::Word | T::Name))
                        || self.word(k + 1) == "self"
                        || self.t(k + 1) == Some(T::Open(b'('))) =>
            {
                true
            }
            _ if MODIFIERS.contains(&word) && self.at_decl_start(k) && self.is_modifier(k) => true,
            "actor" | "macro" => {
                self.at_decl_start(k) && matches!(self.t(k + 1), Some(T::Word | T::Name))
            }
            // After the parameters of a function or closure, or before
            // what comes after them, as in `{ x async in`.
            "async" | "reasync" => {
                prev == Some(T::Close(b')'))
                    || matches!(self.word(k + 1), "in" | "throws" | "rethrows" | "->")
            }
            // The kind of an `unowned` capture, as in `[unowned(safe) x]`.
            // The same words after the modifier are names.
            "safe" | "unsafe"
                if prev == Some(T::Open(b'('))
                    && self.word(k - 2) == "unowned"
                    && self.kinds[k - 2] == Some(Kind::Keyword)
                    && self
                        .enclosing(k - 2)
                        .is_some_and(|o| self.t(o) == Some(T::Open(b'['))) =>
            {
                true
            }
            "await" => {
                !matches!(self.t(k + 1), Some(T::Colon | T::Comma | T::Close(_)))
                    && !(self.t(k + 1) == Some(T::Operator) && self.word(k + 1) == "=")
            }
            // The count of an inline array, as in `[4 of Int]`.
            "of" => prev == Some(T::Number) && self.type_follows(k + 1),
            "unsafe" => self.prefixes(k, false, true),
            "copy" | "consume" | "borrow" => self.prefixes(k, true, false),
            "each" => {
                self.prefixes(k, true, false) || (self.at_type(k) && self.type_follows(k + 1))
            }
            "any" => {
                self.prefixes(k, true, false)
                    || (self.at_type(k) && self.type_follows(k + 1))
                    || (self.t(k + 1) == Some(T::Operator) && self.word(k + 1) == "~")
            }
            "some" => {
                self.at_type(k)
                    && self.type_follows(k + 1)
                    && !(self.t(k + 1) == Some(T::Open(b'(')) && self.adjacent(k, k + 1))
            }
            "yield" | "discard" => !self.after_operand(k) && self.prefixes(k, true, false),
            _ if TYPE_SPECIFIERS.contains(&word) => self.at_type(k) && self.type_follows(k + 1),
            _ => false,
        };
        if keyword {
            Kind::Keyword
        } else {
            Kind::Identifier
        }
    }
}

/// Whether an operator is made of the `.`s, `?`s and `!`s of a key path,
/// as in `\.!` or `\A?.?.b`, which only come in key paths.
fn is_key_path_operator(op: &str) -> bool {
    op.starts_with('.')
        && op.contains(['?', '!'])
        && op.bytes().all(|c| matches!(c, b'.' | b'?' | b'!'))
}

/// Whether a token can be the name of an attribute or a macro.
fn is_wordlike(t: T) -> bool {
    matches!(t, T::Word | T::Name | T::Reserved)
}

/// The color of a token that doesn't depend on the tokens around it.
fn base_kind(t: T) -> Option<Kind> {
    Some(match t {
        T::Comment => Kind::Comment,
        T::Str => Kind::String,
        T::Escape => Kind::Escape,
        T::Interp => Kind::Punctuation,
        T::Number => Kind::Number,
        T::Word | T::Name => Kind::Identifier,
        T::Reserved | T::Wildcard | T::Directive => Kind::Keyword,
        T::Operator | T::Backslash => Kind::Operator,
        T::Period
        | T::Open(_)
        | T::Close(_)
        | T::Comma
        | T::Semicolon
        | T::Colon
        | T::ColonColon
        | T::Backtick
        | T::Pound => Kind::Punctuation,
        T::At => Kind::Attribute,
        T::Plain => return None,
    })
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
    fn lexes_a_function() {
        use Kind::*;
        assert_eq!(
            tokens("public func f(_ x: Int) -> [String] { return \"\\(x)\" }"),
            [
                ("public", Keyword),
                ("func", Keyword),
                ("(", Punctuation),
                ("_", Keyword),
                (":", Punctuation),
                (")", Punctuation),
                ("->", Operator),
                ("[", Punctuation),
                ("]", Punctuation),
                ("{", Punctuation),
                ("return", Keyword),
                ("\"", String),
                ("\\(", Punctuation),
                (")", Punctuation),
                ("\"", String),
                ("}", Punctuation),
            ]
        );
    }

    #[test]
    fn comments() {
        assert_eq!(
            kinds_of("a /* b /* c */ d */ e // f\n/// g\nh /* i", Kind::Comment),
            ["/* b /* c */ d */", "// f", "/// g", "/* i"]
        );
        // A shebang line at the top is a comment.
        assert_eq!(
            kinds_of("#!/usr/bin/env swift\nprint(1)", Kind::Comment),
            ["#!/usr/bin/env swift"]
        );
        // A comment after an operator ends it.
        assert_eq!(
            tokens("a +/* b */c"),
            [("+", Kind::Operator), ("/* b */", Kind::Comment)]
        );
    }

    #[test]
    fn strings_and_escapes() {
        use Kind::*;
        assert_eq!(
            tokens(r#""a\n\"\u{1F600}\q" 'c'"#),
            [
                ("\"a", String),
                ("\\n\\\"\\u{1F600}", Escape),
                ("\\q\"", String),
                ("'c'", String),
            ]
        );
        // A string on one line ends with it.
        assert_eq!(tokens("\"open\nx"), [("\"open", String)]);
        // Escapes that aren't valid are plain string.
        assert_eq!(
            tokens(r#""\u{110000}\u{} \u12""#),
            [("\"\\u{110000}\\u{} \\u12\"", String)]
        );
    }

    #[test]
    fn interpolations() {
        use Kind::*;
        assert_eq!(
            tokens(r#""a \(f(x) + "b\(1)") c""#),
            [
                ("\"a ", String),
                ("\\(", Punctuation),
                ("(", Punctuation),
                (")", Punctuation),
                ("+", Operator),
                ("\"b", String),
                ("\\(", Punctuation),
                ("1", Number),
                (")", Punctuation),
                ("\"", String),
                (")", Punctuation),
                (" c\"", String),
            ]
        );
        // An interpolation in a string on one line ends with the line,
        // and so does the string.
        assert_eq!(
            tokens("\"a\\(b\nc\""),
            [("\"a", String), ("\\(", Punctuation), ("\"", String)]
        );
    }

    #[test]
    fn raw_strings() {
        use Kind::*;
        assert_eq!(
            tokens(r##"#"a\n"b"# #"\#n"#"##),
            [
                (r##"#"a\n"b"#"##, String),
                ("#\"", String),
                ("\\#n", Escape),
                ("\"#", String),
            ]
        );
        assert_eq!(
            tokens(r##"#"\#(x) \(y)"#"##),
            [
                ("#\"", String),
                ("\\#(", Punctuation),
                (")", Punctuation),
                (r##" \(y)"#"##, String),
            ]
        );
        // Like the lexer, the delimiter takes one `#` more than it needs,
        // and the closing quote takes all the `#`s after it.
        assert_eq!(
            tokens(r####"#"\##(x)"# #"a"### b"####),
            [
                ("#\"", String),
                ("\\##(", Punctuation),
                (")", Punctuation),
                ("\"#", String),
                ("#\"a\"###", String),
            ]
        );
        // `#"""#` is a string on one line that holds a quote.
        assert_eq!(tokens(r##"#"""# x"##), [(r##"#"""#"##, String)]);
    }

    #[test]
    fn multi_line_strings() {
        use Kind::*;
        assert_eq!(
            tokens("\"\"\"\n  a \"b\" \\\n  c\n  \"\"\" d"),
            [
                ("\"\"\"\n  a \"b\" ", String),
                ("\\", Escape),
                ("\n  c\n  \"\"\"", String),
            ]
        );
        assert_eq!(
            tokens("#\"\"\"\n\"\"\"\n\"\"\"#"),
            [("#\"\"\"\n\"\"\"\n\"\"\"#", String)]
        );
    }

    #[test]
    fn regex_literals() {
        use Kind::*;
        assert_eq!(
            tokens(r"let r = /a+\/\d/"),
            [
                ("let", Keyword),
                ("=", Operator),
                ("/a+", String),
                (r"\/\d", Escape),
                ("/", String),
            ]
        );
        // Like the lexer, a `/` ends the literal even in a class.
        assert_eq!(kinds_of("x = /[/]/", String), ["/[/"]);
        assert_eq!(
            kinds_of("#/a/b/# #/\n  a # b\n/#", String),
            ["#/a/b/#", "#/\n  a # b\n/#"]
        );
        // After an operand, a `/` divides.
        assert_eq!(kinds_of("x = a / b / c", String), Vec::<&str>::new());
        assert_eq!(kinds_of("x = a/b/c", String), Vec::<&str>::new());
        assert_eq!(kinds_of("func /(a: A, b: B)", String), Vec::<&str>::new());
        // A `/` with spaces on both sides must start a literal after an
        // operator, but not after `(` or `,`, where it can be an operator
        // passed as an argument.
        assert_eq!(kinds_of("x = / a/", String), ["/ a/"]);
        assert_eq!(kinds_of("f(x, / a/)", String), Vec::<&str>::new());
        assert_eq!(
            kinds_of("reduce(0, /) + f(1, /)", String),
            Vec::<&str>::new()
        );
        // Otherwise a `)` that closes no group, or a space before the
        // closing `/`, means it's no literal.
        assert_eq!(kinds_of("f(x /y) /z", String), Vec::<&str>::new());
        assert_eq!(kinds_of("x = (/y /)", String), Vec::<&str>::new());
        assert_eq!(kinds_of("x = try? /y )/", String), Vec::<&str>::new());
    }

    #[test]
    fn numbers() {
        assert_eq!(
            kinds_of(
                "0x1.8p3 0xff 1_000 1.5e-3 0b102 0o17 1abc 2.5x 0xff.description 1..<2 x.0.1",
                Kind::Number
            ),
            [
                "0x1.8p3", "0xff", "1_000", "1.5e-3", "0b102", "0o17", "1abc", "2.5", "0xff", "1",
                "2", "0", "1"
            ]
        );
    }

    #[test]
    fn operators_and_punctuation() {
        use Kind::*;
        assert_eq!(
            tokens("a?.b! ?? c...d; &x"),
            [
                ("?", Operator),
                (".", Punctuation),
                ("!", Operator),
                ("??", Operator),
                ("...", Operator),
                (";", Punctuation),
                ("&", Operator),
            ]
        );
        // The periods of a key path are punctuation.
        assert_eq!(
            tokens(r"\.a!.b \A?.?.c"),
            [
                ("\\", Operator),
                (".", Punctuation),
                ("!", Operator),
                (".", Punctuation),
                ("\\", Operator),
                ("?", Operator),
                (".", Punctuation),
                ("?", Operator),
                (".", Punctuation),
            ]
        );
        // Unicode operators.
        assert_eq!(kinds_of("a ≥ b → c", Operator), ["≥", "→"]);
    }

    #[test]
    fn attributes_macros_and_directives() {
        use Kind::*;
        assert_eq!(
            tokens("@objc(f:) @Foo.Bar @MainActor\n#if DEBUG\n#selector(f) #Testing::loc\n#endif"),
            [
                ("@objc", Attribute),
                ("(", Punctuation),
                (":)", Punctuation),
                ("@Foo.Bar", Attribute),
                ("@MainActor", Attribute),
                ("#if", Keyword),
                ("#selector", Keyword),
                ("(", Punctuation),
                (")", Punctuation),
                ("#", Keyword),
                ("::", Punctuation),
                ("loc", Keyword),
                ("#endif", Keyword),
            ]
        );
        assert_eq!(identifiers("#Testing::loc"), ["Testing"]);
        // The periods in a version are punctuation, and the words of an
        // availability list are keywords.
        assert_eq!(
            tokens("@available(macOS 10.15, *, deprecated, message: \"m\")"),
            [
                ("@available", Attribute),
                ("(", Punctuation),
                ("10", Number),
                (".", Punctuation),
                ("15", Number),
                (",", Punctuation),
                ("*", Operator),
                (",", Punctuation),
                ("deprecated", Keyword),
                (",", Punctuation),
                ("message", Keyword),
                (":", Punctuation),
                ("\"m\"", String),
                (")", Punctuation),
            ]
        );
        assert_eq!(
            kinds_of("if #available(iOS 13, *) {}", Keyword),
            ["if", "#available"]
        );
    }

    #[test]
    fn modifiers() {
        assert_eq!(
            kinds_of(
                "public final class A {\n  override func f() {}\n  lazy var x = 1\n  private(set) weak var y: B?\n}",
                Kind::Keyword
            ),
            [
                "public", "final", "class", "override", "func", "lazy", "var", "private", "weak",
                "var"
            ]
        );
        // They're names where no declaration follows.
        assert_eq!(
            kinds_of("let lazy = 1\nfinal = lazy\nopen(url)", Kind::Keyword),
            ["let"]
        );
        assert_eq!(
            kinds_of("nonisolated(unsafe) static var x: Int", Kind::Keyword),
            ["nonisolated", "static", "var"]
        );
        assert_eq!(
            identifiers("nonisolated(unsafe) static var x: Int"),
            ["unsafe", "x", "Int"]
        );
        assert_eq!(
            kinds_of("actor A {}\nlet actor = 1", Kind::Keyword),
            ["actor", "let"]
        );
    }

    #[test]
    fn accessors() {
        assert_eq!(
            kinds_of("var x: Int { get set }", Kind::Keyword),
            ["var", "get", "set"]
        );
        assert_eq!(
            kinds_of(
                "subscript(i: Int) -> T {\n  @inlinable mutating get async throws { f() }\n  set(v) { }\n}",
                Kind::Keyword
            ),
            ["subscript", "mutating", "get", "async", "throws", "set"]
        );
        // Observers can follow an initial value.
        assert_eq!(
            kinds_of("var x = 0 {\n  willSet { }\n  didSet { }\n}", Kind::Keyword),
            ["var", "willSet", "didSet"]
        );
        // Braces that start with something else hold a getter's body, or
        // a closure.
        assert_eq!(
            kinds_of("var x: Int { f()\n get }\nvar y = f { set }", Kind::Keyword),
            ["var", "var"]
        );
        // `if let` binds no property.
        assert_eq!(kinds_of("if let x { get }", Kind::Keyword), ["if", "let"]);
    }

    #[test]
    fn types() {
        assert_eq!(
            kinds_of(
                "var body: some View\nfunc f(_ x: borrowing T, y: any P) -> sending U",
                Kind::Keyword
            ),
            ["var", "some", "func", "_", "borrowing", "any", "sending"]
        );
        // Optional's `some`, and parameters named like specifiers.
        assert_eq!(
            kinds_of(
                "case some(Wrapped)\nf(sending x: Int)\nx.some",
                Kind::Keyword
            ),
            ["case"]
        );
        // `Type` and `Protocol` after a `.` make metatypes in types only.
        assert_eq!(
            kinds_of(
                "let t: A.Type = B<C>.Type.self\nif x is P.Protocol {}",
                Kind::Keyword
            ),
            ["let", "Type", "self", "if", "is", "Protocol"]
        );
    }

    #[test]
    fn effects_and_expressions() {
        assert_eq!(
            kinds_of(
                "func f() async throws -> Int {\n  async let x = g()\n  return try await x\n}",
                Kind::Keyword
            ),
            [
                "func", "async", "throws", "async", "let", "return", "try", "await"
            ]
        );
        assert_eq!(
            kinds_of("queue.async { }\nlet f = { x async in }", Kind::Keyword),
            ["let", "async", "in"]
        );
        assert_eq!(
            kinds_of(
                "_ = consume x\n_ = copy(x)\nyield &x\nlet y = unsafe f()",
                Kind::Keyword
            ),
            ["_", "consume", "_", "yield", "let", "unsafe"]
        );
        assert_eq!(
            kinds_of("f { [weak self, unowned(safe) x] in }", Kind::Keyword),
            ["weak", "self", "unowned", "safe", "in"]
        );
    }

    #[test]
    fn reserved_words_as_names() {
        assert_eq!(
            kinds_of(
                "f(for: x, in: y)\nd[k, default: 0]\nx.default = .init()\nfunc g(in x: Int)",
                Kind::Keyword
            ),
            ["init", "func"]
        );
        assert_eq!(
            identifiers("f(for: x, in: y)\nfunc g(in x: Int, _ case: Int)"),
            [
                "f", "for", "x", "in", "y", "g", "in", "x", "Int", "case", "Int"
            ]
        );
        // The label of a trailing closure.
        assert_eq!(
            kinds_of(
                "f {\n} catch: {\n}\nswitch x {\ndefault: break\n}",
                Kind::Keyword
            ),
            ["switch", "default", "break"]
        );
        // Labels in a compound name stay keywords.
        assert_eq!(kinds_of("map(f(for:in:))", Kind::Keyword), ["for", "in"]);
        // A dictionary's key isn't a label.
        assert_eq!(kinds_of("[true: 1]", Kind::Constant), ["true"]);
    }

    #[test]
    fn precedence_groups() {
        assert_eq!(
            kinds_of(
                "precedencegroup P {\n  higherThan: A\n  associativity: left\n  assignment: true\n}",
                Kind::Keyword
            ),
            [
                "precedencegroup",
                "higherThan",
                "associativity",
                "left",
                "assignment"
            ]
        );
    }

    #[test]
    fn names() {
        assert_eq!(
            identifiers("naïve $0 $x `class` `a b` Self.x x$y"),
            ["naïve", "$0", "$x", "`class`", "`a b`", "x", "x$y"]
        );
        // A backquote without a closing one on its line is punctuation.
        assert_eq!(kinds_of("`a\nb`", Kind::Punctuation), ["`", "`"]);
        // A combining mark can't start a name, but the lexer reads one
        // that it starts to report it.
        assert_eq!(identifiers("\u{301}a"), ["\u{301}a"]);
        // So does a string in curly quotes.
        assert_eq!(identifiers("“a b” c"), ["“a b”", "c"]);
    }
}
