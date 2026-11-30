//! A lexer for VHDL.
//!
//! It follows the scanner of GHDL, a VHDL compiler, in
//! `src/vhdl/vhdl-scanner.adb`, as it reads VHDL-2019. Keywords are those
//! of VHDL-2019, and don't depend on case. Without a parser we can't know
//! what an identifier names, so every identifier gets a color from its
//! name (see `Kind::Identifier`).
//!
//! VHDL's text is made of Latin-1 characters. We read the characters of
//! the text as Latin-1 where they fit, so `é` is a letter, and any
//! character past Latin-1 as a symbol that has no meaning outside strings
//! and comments.

use std::ops::Range;

use logos::{Lexer, Logos};

use super::{Kind, Tokens};

#[derive(Logos, Debug, Clone, Copy, PartialEq, Eq)]
#[logos(skip r"[ \t\n\r\x0B\x0C\u{A0}]+")]
enum Token {
    // A comment ends with its line, or at a vertical tab, a form feed or
    // an EOT character, which GHDL takes as ends of lines too.
    #[regex(r"--[^\r\n\x0B\x0C\x04]*", allow_greedy = true)]
    #[token("/*", block_comment)]
    Comment,

    // Strings, and their old form with percent signs. `lex` reads them.
    #[token("\"")]
    Quote,

    #[token("%")]
    Percent,

    // A number. `lex` reads the rest of it.
    #[regex(r"[0-9]")]
    Digit,

    // A name or a keyword, or the base of a bit string, such as the `x`
    // of `x"FF"`. Latin-1's letters can be in names too. One that starts
    // with `_` isn't allowed, but GHDL reads it as a name.
    #[regex(r"[A-Za-z_\u{C0}-\u{D6}\u{D8}-\u{F6}\u{F8}-\u{FF}][A-Za-z0-9_\u{C0}-\u{D6}\u{D8}-\u{F6}\u{F8}-\u{FF}]*")]
    Name,

    // An extended identifier, such as `\a b\`. `lex` reads the rest.
    #[token("\\")]
    Backslash,

    // An attribute's tick, as in `x'length`, or the start of a character
    // literal, as in `'a'`. `lex` tells them apart.
    #[token("'")]
    Tick,

    // A tool directive, such as `` `if `` in VHDL-2019. It takes in the
    // rest of its line.
    #[token("`")]
    Backtick,

    #[regex(r"[(\[{]")]
    Open,

    #[regex(r"[)\]}]")]
    Close,

    #[token(",")]
    Comma,

    #[token(";")]
    Semicolon,

    #[token(":")]
    Colon,

    #[token(".")]
    Dot,

    // These three start Git's conflict markers too, as in `<<<<<<<`,
    // which GHDL skips to the end of the line when they start one.
    #[token("<<")]
    #[token(">>")]
    #[token("==")]
    Marker,

    // `..`, `!`, `!=`, `==`, `~` and the `^` before VHDL-2008 aren't
    // VHDL, but GHDL reads them as the operators that they look like.
    #[token("..")]
    #[token("!")]
    #[token("!=")]
    #[token("&")]
    #[token("*")]
    #[token("**")]
    #[token("+")]
    #[token("-")]
    #[token("/")]
    #[token("/=")]
    #[token(":=")]
    #[token("<")]
    #[token("<=")]
    #[token("<>")]
    #[token("=")]
    #[token("=>")]
    #[token(">")]
    #[token(">=")]
    #[token("?")]
    #[token("??")]
    #[token("?<")]
    #[token("?<=")]
    #[token("?=")]
    #[token("?/=")]
    #[token("?>")]
    #[token("?>=")]
    #[token("@")]
    #[token("^")]
    #[token("|")]
    #[token("~")]
    Operator,
}

/// Skip to the end of a block comment, which is the end of the text if
/// it has no `*/`. Block comments don't nest.
fn block_comment(lex: &mut Lexer<Token>) {
    let rest = lex.remainder();
    lex.bump(rest.find("*/").map_or(rest.len(), |i| i + 2));
}

/// Whether `c` ends a line for GHDL, where comments and tool directives
/// end.
fn ends_line(c: u8) -> bool {
    matches!(c, b'\r' | b'\n' | b'\x0B' | b'\x0C' | b'\x04')
}

/// Whether `c` is one of the format effectors: a tab, a line feed, a
/// vertical tab, a form feed or a carriage return.
fn format_effector(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\x0B' | '\x0C' | '\r')
}

/// Whether `c` is a graphic character, which can be in strings and the
/// like. The others are the control characters of ASCII and Latin-1.
fn graphic(c: char) -> bool {
    !(c < ' ' || ('\x7F'..='\u{9F}').contains(&c))
}

/// Whether `c` is a letter, in ASCII or Latin-1.
fn letter(c: char) -> bool {
    c.is_ascii_alphabetic()
        || matches!(c, '\u{C0}'..='\u{D6}' | '\u{D8}'..='\u{F6}' | '\u{F8}'..='\u{FF}')
}

/// Whether a name followed by a quote is the base of a bit string, as in
/// `x"FF"`, `12UB"1"` or `D"255"`. The width, such as `12`, is a number
/// of its own.
fn is_base(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "b" | "o" | "x" | "d" | "ub" | "uo" | "ux" | "sb" | "so" | "sx"
    )
}

/// Whether `word`, in lower case, is a keyword of VHDL-2019.
fn is_keyword(word: &str) -> bool {
    matches!(
        word,
        // VHDL-87.
        "abs" | "access" | "after" | "alias" | "all" | "and" | "architecture" | "array"
            | "assert" | "attribute" | "begin" | "block" | "body" | "buffer" | "bus" | "case"
            | "component" | "configuration" | "constant" | "disconnect" | "downto" | "else"
            | "elsif" | "end" | "entity" | "exit" | "file" | "for" | "function" | "generate"
            | "generic" | "guarded" | "if" | "in" | "inout" | "is" | "label" | "library"
            | "linkage" | "loop" | "map" | "mod" | "nand" | "new" | "next" | "nor" | "not"
            | "null" | "of" | "on" | "open" | "or" | "others" | "out" | "package" | "port"
            | "procedure" | "process" | "range" | "record" | "register" | "rem" | "report"
            | "return" | "select" | "severity" | "signal" | "subtype" | "then" | "to"
            | "transport" | "type" | "units" | "until" | "use" | "variable" | "wait" | "when"
            | "while" | "with" | "xor"
            // VHDL-93.
            | "group" | "impure" | "inertial" | "literal" | "postponed" | "pure" | "reject"
            | "rol" | "ror" | "shared" | "sla" | "sll" | "sra" | "srl" | "unaffected" | "xnor"
            // VHDL-2000.
            | "protected"
            // VHDL-2008, which has PSL's directives and declarations.
            | "assume" | "context" | "cover" | "default" | "force" | "inherit" | "parameter"
            | "property" | "release" | "restrict" | "restrict_guarantee" | "sequence"
            | "vmode" | "vprop" | "vunit"
            // VHDL-2019.
            | "private" | "view"
    )
}

/// The token before, as far as a `'` after it goes. After a name or a
/// character literal, a `'` is a tick. Otherwise it can start a
/// character literal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Prev {
    Name,
    Char,
    Other,
}

/// A tick, as in `x'length`, whose color depends on the token after it,
/// and the comments that come between them.
struct Tick {
    span: Range<usize>,
    after: Vec<(Range<usize>, Kind)>,
}

struct State<'a> {
    text: &'a str,
    out: &'a mut Tokens,
    prev: Prev,
    tick: Option<Tick>,
    /// Whether we're in the rest of a tool directive's line.
    directive: bool,
}

impl State<'_> {
    fn bytes(&self) -> &[u8] {
        self.text.as_bytes()
    }

    /// The byte at `i`, or 0 past the end, which stops everything that
    /// looks at it.
    fn at(&self, i: usize) -> u8 {
        self.bytes().get(i).copied().unwrap_or(0)
    }

    /// Add a token after the ones before, or after the tick that waits for
    /// the token after it.
    fn emit(&mut self, r: Range<usize>, kind: Kind) {
        match &mut self.tick {
            Some(t) => t.after.push((r, kind)),
            None => self.out.push(r, kind),
        }
    }

    /// Start a token, rather than a comment, after a tick that waits for
    /// it, and say whether the tick is an attribute's. It is when a name
    /// or a keyword follows it, as in `x'length` or `x'range`, which name
    /// the attribute. Otherwise it's an operator, as in the qualified
    /// expression `t'(x)`. The rest of a tool directive's line is ignored
    /// here, as GHDL ignores it.
    fn start(&mut self, name: bool) -> bool {
        if self.directive {
            return false;
        }
        let Some(t) = self.tick.take() else {
            return false;
        };
        let kind = if name {
            Kind::Attribute
        } else {
            Kind::Operator
        };
        self.out.push(t.span, kind);
        for (r, k) in t.after {
            self.out.push(r, k);
        }
        name
    }

    fn token(&mut self, lex: &mut Lexer<Token>, token: Result<Token, ()>, span: Range<usize>) {
        let token = match token {
            Ok(t) => t,
            // Characters such as `#` and `$` aren't VHDL, and GHDL skips
            // them.
            Err(()) => return,
        };
        match token {
            Token::Comment => self.emit(span, Kind::Comment),
            Token::Quote | Token::Percent => self.string(lex, span),
            Token::Digit => {
                let end = self.number(span.start);
                lex.bump(end - span.end);
                self.start(false);
                self.emit(span.start..end, Kind::Number);
                self.prev = Prev::Other;
            }
            Token::Name => self.name(lex, span),
            Token::Backslash => {
                let end = self.extended(span.start);
                lex.bump(end - span.end);
                let kind = if self.start(true) {
                    Kind::Attribute
                } else {
                    Kind::Identifier
                };
                self.emit(span.start..end, kind);
                self.prev = Prev::Name;
            }
            Token::Tick => self.tick(lex, span),
            Token::Backtick => self.directive(lex, span),
            Token::Marker if self.marker(span.start) => {
                let end = self.line_end(span.start);
                lex.bump(end - span.end);
            }
            Token::Open
            | Token::Close
            | Token::Comma
            | Token::Semicolon
            | Token::Colon
            | Token::Dot => {
                self.start(false);
                self.emit(span, Kind::Punctuation);
                self.prev = Prev::Other;
            }
            Token::Marker | Token::Operator => {
                self.start(false);
                self.emit(span, Kind::Operator);
                self.prev = Prev::Other;
            }
        }
    }

    /// Where the line that `from` is in ends, as GHDL sees it.
    fn line_end(&self, from: usize) -> usize {
        self.bytes()[from..]
            .iter()
            .position(|&c| ends_line(c))
            .map_or(self.text.len(), |i| from + i)
    }

    /// Whether a Git conflict marker, such as `<<<<<<< HEAD`, starts at
    /// `at`: four of the same character at the start of a line.
    fn marker(&self, at: usize) -> bool {
        let line_start = at == 0 || matches!(self.at(at - 1), b'\n' | b'\r');
        let c = self.at(at);
        line_start && (at..at + 4).all(|i| self.at(i) == c)
    }

    /// Read a number from `start`, and return where it ends. It's an
    /// integer such as `1_000`, a real such as `1.5e-3`, or a based
    /// literal such as `16#FF#` or `2#1.1#e4`, whose `#` can be `:`.
    /// Underscores can come anywhere after the first digit. GHDL reads
    /// on through mistakes, such as an exponent without digits or a digit
    /// beyond the base, and so do we.
    fn number(&self, start: usize) -> usize {
        let digits = |mut i: usize| {
            while self.at(i).is_ascii_digit() || self.at(i) == b'_' {
                i += 1;
            }
            i
        };
        let mut i = digits(start + 1);
        let c = self.at(i);
        if c == b'.' {
            i += 1;
            // `1.` is a real, and the exponent can't follow it.
            if !self.at(i).is_ascii_digit() {
                return i;
            }
            i = digits(i);
        } else if c == b'#' || (c == b':' && self.at(i + 1).is_ascii_hexdigit()) {
            let sign = c;
            i += 1;
            while self.at(i).is_ascii_hexdigit() {
                i += 1;
                match self.at(i) {
                    b'_' => {
                        while self.at(i) == b'_' {
                            i += 1;
                        }
                    }
                    b'.' => i += 1,
                    c if c == sign => {
                        i += 1;
                        break;
                    }
                    b'#' | b':' => break,
                    _ => {}
                }
            }
        }
        if matches!(self.at(i), b'e' | b'E') {
            i += 1;
            if matches!(self.at(i), b'+' | b'-') {
                i += 1;
            }
            if self.at(i).is_ascii_digit() {
                i = digits(i);
            }
        }
        i
    }

    /// Color a name, a keyword or a bit string, such as `x"FF"`.
    fn name(&mut self, lex: &mut Lexer<Token>, span: Range<usize>) {
        let slice = &self.text[span.clone()];
        let mark = self.at(span.end);
        if matches!(mark, b'"' | b'%') && is_base(slice) {
            let decimal = slice.eq_ignore_ascii_case("d");
            let end = self.bit_string(span.end, mark, decimal);
            lex.bump(end.unwrap_or_else(|e| e) - span.end);
            self.start(false);
            // GHDL reads a bit string that `%` opens and that doesn't end
            // on its line as the operator `rem`, from its start to the
            // `%`. That's no VHDL, so it gets no color.
            if let Ok(end) = end {
                self.emit(span.start..end, Kind::Number);
            }
            self.prev = Prev::Other;
            return;
        }
        let word = slice.to_ascii_lowercase();
        let keyword = is_keyword(&word);
        let kind = if self.start(true) {
            Kind::Attribute
        } else if word == "null" {
            Kind::Constant
        } else if keyword {
            Kind::Keyword
        } else {
            Kind::Identifier
        };
        self.emit(span, kind);
        self.prev = if keyword { Prev::Other } else { Prev::Name };
    }

    /// Read the digits of a bit string from its opening `mark`, and return
    /// where it ends. It ends after its closing mark, or after the first
    /// `"` or `%` for other bases than `D`. Since VHDL-2008, any graphic
    /// character can be a digit, so one ends early only before a control
    /// character, such as the line feed of a bit string without its
    /// closing mark. `Err` holds where GHDL's `rem` ends instead, when
    /// `%` opens one that ends early.
    fn bit_string(&self, mark_at: usize, mark: u8, decimal: bool) -> Result<usize, usize> {
        let rest = &self.text[mark_at + 1..];
        for (i, c) in rest.char_indices() {
            let end = mark_at + 1 + i + c.len_utf8();
            if c == '"' || (c == '%' && !decimal) {
                return Ok(end);
            }
            if !graphic(c) {
                return if mark == b'%' && !decimal {
                    Err(mark_at + 1)
                } else {
                    Ok(end - c.len_utf8())
                };
            }
        }
        if mark == b'%' && !decimal {
            return Err(mark_at + 1);
        }
        Ok(self.text.len())
    }

    /// Read an extended identifier, such as `\a b\` or `\a\\b\`, from its
    /// first backslash, and return where it ends. One without its closing
    /// backslash ends before a format effector or a control character.
    fn extended(&self, start: usize) -> usize {
        let mut chars = self.text[start + 1..].char_indices().peekable();
        while let Some((i, c)) = chars.next() {
            if c == '\\' {
                // A doubled backslash stands for one.
                if chars.next_if(|&(_, c)| c == '\\').is_none() {
                    return start + 1 + i + 1;
                }
            } else if !graphic(c) {
                return start + 1 + i;
            }
        }
        self.text.len()
    }

    /// Color a string, and the doubled quotes in it, which stand for one.
    /// A string ends with its line, and at a tab. Strings can use `%`
    /// rather than quotes, as before VHDL-2008, and GHDL reads a `%`
    /// whose string doesn't end on its line as the operator `rem`.
    fn string(&mut self, lex: &mut Lexer<Token>, span: Range<usize>) {
        let mark = self.at(span.start);
        let mut i = span.end;
        let mut escapes = vec![];
        loop {
            let c = self.at(i);
            if i >= self.text.len() {
                break;
            }
            if c == mark {
                if self.at(i + 1) != mark {
                    i += 1;
                    break;
                }
                escapes.push(i..i + 2);
                i += 2;
            } else if format_effector(c as char) {
                if mark == b'%' {
                    self.start(false);
                    self.emit(span, Kind::Operator);
                    self.prev = Prev::Other;
                    return;
                }
                break;
            } else {
                i += 1;
            }
        }
        // Stepping over bytes, rather than characters, is fine here, since
        // only ASCII stops a string.
        lex.bump(i - span.end);
        self.start(false);
        let mut from = span.start;
        for e in escapes {
            self.emit(from..e.start, Kind::String);
            self.emit(e.clone(), Kind::Escape);
            from = e.end;
        }
        self.emit(from..i, Kind::String);
        self.prev = Prev::Other;
    }

    /// Color a `'`, which starts a character literal unless it comes after
    /// a name or a character literal, where it's a tick, as in `x'length`.
    /// GHDL also reads `''` as a character literal, which isn't allowed.
    fn tick(&mut self, lex: &mut Lexer<Token>, span: Range<usize>) {
        let next = self.text[span.end..].chars().next();
        let char_end = next.map(|c| span.end + c.len_utf8());
        let len = match char_end {
            Some(e) if self.prev == Prev::Other && self.at(e) == b'\'' => Some(e + 1 - span.end),
            _ if next == Some('\'') => Some(1),
            _ => None,
        };
        if let Some(len) = len {
            lex.bump(len);
            self.start(false);
            self.emit(span.start..span.end + len, Kind::String);
            self.prev = Prev::Char;
            return;
        }
        if self.directive {
            self.emit(span, Kind::Operator);
        } else {
            self.start(false);
            self.tick = Some(Tick {
                span,
                after: vec![],
            });
        }
        self.prev = Prev::Other;
    }

    /// Color a tool directive, such as `` `if A = "x" then ``. Its name
    /// gets the keyword color, and the rest of its line gets the colors
    /// of its tokens, apart from the tokens around it. GHDL only knows
    /// `` `protect ``, and skips the rest of the line after any other
    /// directive.
    fn directive(&mut self, lex: &mut Lexer<Token>, span: Range<usize>) {
        if self.directive {
            self.emit(span, Kind::Operator);
            return;
        }
        let mut name = span.end;
        while matches!(self.at(name), b' ' | b'\t') {
            name += 1;
        }
        let mut name_end = name;
        let rest = &self.text[name..];
        if rest.starts_with(letter) {
            name_end += rest
                .find(|c: char| !(letter(c) || c.is_ascii_digit() || c == '_'))
                .unwrap_or(rest.len());
            self.emit(span.clone(), Kind::Keyword);
            self.emit(name..name_end, Kind::Keyword);
        } else {
            self.emit(span.clone(), Kind::Operator);
        }
        let end = self.line_end(span.end);
        let text = self.text;
        let prev = self.prev;
        self.text = &text[..end];
        self.directive = true;
        let mut line = Token::lexer(self.text);
        line.bump(name_end.max(span.end).min(end));
        while let Some(token) = line.next() {
            let span = line.span();
            self.token(&mut line, token, span);
        }
        self.text = text;
        self.directive = false;
        self.prev = prev;
        lex.bump(end - span.end);
    }

    fn finish(&mut self) {
        self.start(false);
    }
}

pub fn lex(text: &str, out: &mut Tokens) {
    let mut state = State {
        text,
        out,
        prev: Prev::Other,
        tick: None,
        directive: false,
    };
    let mut lex = Token::lexer(text);
    while let Some(token) = lex.next() {
        let span = lex.span();
        state.token(&mut lex, token, span);
    }
    state.finish();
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
    fn lexes_an_entity() {
        use Kind::*;
        let text = "entity e is\n  port (clk : in std_logic; q : out unsigned(7 downto 0));\n\
                    end entity;\narchitecture rtl of e is\nbegin\n  q <= x\"FF\" when \
                    rising_edge(clk) else (others => '0');\nend;";
        assert_eq!(
            tokens(text),
            [
                ("entity", Keyword),
                ("is", Keyword),
                ("port", Keyword),
                ("(", Punctuation),
                (":", Punctuation),
                ("in", Keyword),
                (";", Punctuation),
                (":", Punctuation),
                ("out", Keyword),
                ("(", Punctuation),
                ("7", Number),
                ("downto", Keyword),
                ("0", Number),
                ("));", Punctuation),
                ("end", Keyword),
                ("entity", Keyword),
                (";", Punctuation),
                ("architecture", Keyword),
                ("of", Keyword),
                ("is", Keyword),
                ("begin", Keyword),
                ("<=", Operator),
                ("x\"FF\"", Number),
                ("when", Keyword),
                ("(", Punctuation),
                (")", Punctuation),
                ("else", Keyword),
                ("(", Punctuation),
                ("others", Keyword),
                ("=>", Operator),
                ("'0'", String),
                (");", Punctuation),
                ("end", Keyword),
                (";", Punctuation),
            ]
        );
        assert_eq!(
            identifiers(text),
            [
                "e",
                "clk",
                "std_logic",
                "q",
                "unsigned",
                "rtl",
                "e",
                "q",
                "rising_edge",
                "clk"
            ]
        );
    }

    #[test]
    fn keywords_ignore_case() {
        assert_eq!(
            kinds_of("ENTITY Begin view private vunit nature", Kind::Keyword),
            ["ENTITY", "Begin", "view", "private", "vunit"]
        );
        assert_eq!(kinds_of("null NULL", Kind::Constant), ["null", "NULL"]);
        // AMS's keywords, and PSL's outside its declarations, are names.
        assert_eq!(
            identifiers("nature always true _x é_1 x__"),
            ["nature", "always", "true", "_x", "é_1", "x__"]
        );
    }

    #[test]
    fn comments() {
        assert_eq!(
            tokens("a -- b /* c\n/* d\n -- e */ f /* g /* h */ */ --x\x0Cy"),
            [
                ("-- b /* c", Kind::Comment),
                ("/* d\n -- e */", Kind::Comment),
                ("/* g /* h */", Kind::Comment),
                ("*/", Kind::Operator),
                ("--x", Kind::Comment),
            ]
        );
        assert_eq!(tokens("/* open\n"), [("/* open\n", Kind::Comment)]);
        assert_eq!(tokens("a - b"), [("-", Kind::Operator)]);
    }

    #[test]
    fn strings() {
        assert_eq!(
            tokens(r#""a ""b"" c" "" %a%%b% "#),
            [
                ("\"a ", Kind::String),
                ("\"\"", Kind::Escape),
                ("b", Kind::String),
                ("\"\"", Kind::Escape),
                (" c\"", Kind::String),
                ("\"\"", Kind::String),
                ("%a", Kind::String),
                ("%%", Kind::Escape),
                ("b%", Kind::String),
            ]
        );
        // A string ends with its line, or at a tab.
        assert_eq!(
            tokens("\"open\nx := \"a\tc\""),
            [
                ("\"open", Kind::String),
                (":=", Kind::Operator),
                ("\"a", Kind::String),
                ("\"", Kind::String),
            ]
        );
        assert_eq!(identifiers("\"a\tc\""), ["c"]);
        // A `%` without its string is GHDL's `rem`.
        assert_eq!(tokens("a % b\n"), [("%", Kind::Operator)]);
        assert_eq!(tokens("\"open"), [("\"open", Kind::String)]);
    }

    #[test]
    fn numbers() {
        assert_eq!(
            kinds_of(
                "12 1_000 0.5 1.5e3 2E-2 1e5 1e 1e+ 1__2 16#FF# 2#1.1#e4 16:A_b:E2 8#7 \
                 16#F_",
                Kind::Number
            ),
            [
                "12",
                "1_000",
                "0.5",
                "1.5e3",
                "2E-2",
                "1e5",
                "1e",
                "1e+",
                "1__2",
                "16#FF#",
                "2#1.1#e4",
                "16:A_b:E2",
                "8#7",
                "16#F_"
            ]
        );
        // A period needs a digit after it, and then there's no exponent.
        assert_eq!(tokens("1.e5"), [("1.", Kind::Number)]);
        assert_eq!(identifiers("1.e5"), ["e5"]);
        // Units are names, as are the letters after a number.
        assert_eq!(tokens("10ns"), [("10", Kind::Number)]);
        assert_eq!(identifiers("10ns 1.5 ps 16#F#g"), ["ns", "ps", "g"]);
        // A `:` only starts the digits of a based literal before one.
        assert_eq!(
            tokens("0 to 7:= 3"),
            [
                ("0", Kind::Number),
                ("to", Kind::Keyword),
                ("7", Kind::Number),
                (":=", Kind::Operator),
                ("3", Kind::Number),
            ]
        );
        // A `#` without its base isn't VHDL.
        assert_eq!(tokens("# 1"), [("1", Kind::Number)]);
    }

    #[test]
    fn bit_strings() {
        assert_eq!(
            kinds_of(
                r#"x"FF" B"1010_1010" o"17" 12UX"F" 8sb"1" D"255" X"1-ZU" d%12%" x%F%"#,
                Kind::Number
            ),
            [
                "x\"FF\"",
                "B\"1010_1010\"",
                "o\"17\"",
                "12UX\"F\"",
                "8sb\"1\"",
                "D\"255\"",
                "X\"1-ZU\"",
                "d%12%\"",
                "x%F%"
            ]
        );
        // Other names before a quote are names before a string.
        assert_eq!(
            tokens(r#"ab"1" sd"1""#),
            [("\"1\"", Kind::String), ("\"1\"", Kind::String)]
        );
        // A bit string ends before a control character, and at the first
        // `"` or `%` but for `D`.
        assert_eq!(
            tokens("x\"F\nb\"1%\" "),
            [
                ("x\"F", Kind::Number),
                ("b\"1%", Kind::Number),
                ("\" ", Kind::String)
            ]
        );
        // GHDL reads `x%` as `rem` when its bit string doesn't end.
        assert_eq!(tokens("x%F\n+"), [("+", Kind::Operator)]);
        assert_eq!(identifiers("x%F\n+"), ["F"]);
    }

    #[test]
    fn extended_identifiers() {
        assert_eq!(
            identifiers(r"\a b\ \a\\b\ \x\y \\ \open"),
            [r"\a b\", r"\a\\b\", r"\x\", "y", r"\\", r"\open"]
        );
        assert_eq!(identifiers("\\a\tb\\"), ["\\a", "b", "\\"]);
        assert_eq!(tokens(r"\begin\"), []);
    }

    #[test]
    fn character_literals_and_ticks() {
        use Kind::*;
        assert_eq!(
            tokens("c <= 'a'; x'length t'('a') s'event f(x)'('b') ''' ''"),
            [
                ("<=", Operator),
                ("'a'", String),
                (";", Punctuation),
                ("'length", Attribute),
                ("'", Operator),
                ("(", Punctuation),
                ("'a'", String),
                (")", Punctuation),
                ("'event", Attribute),
                ("(", Punctuation),
                (")", Punctuation),
                ("'('", String),
                ("'", Operator),
                (")", Punctuation),
                ("'''", String),
                ("''", String),
            ]
        );
        // After a name or a character literal, `''` is a character literal
        // all the same, and a tick comes next.
        assert_eq!(
            tokens("x''a' 'a''b"),
            [
                ("''", String),
                ("'", Operator),
                ("'a'", String),
                ("'b", Attribute)
            ]
        );
        // The name of an attribute can be a keyword, or come after a
        // comment.
        assert_eq!(
            tokens("x'range a'subtype b' -- c\n high"),
            [
                ("'range", Attribute),
                ("'subtype", Attribute),
                ("'", Attribute),
                ("-- c", Comment),
                ("high", Attribute),
            ]
        );
        assert_eq!(identifiers("x'high \\y\\'\\z\\"), ["x", "\\y\\"]);
        // Any character can be in a character literal, even a line feed.
        assert_eq!(
            tokens("('\n')"),
            [("(", Punctuation), ("'\n'", String), (")", Punctuation)]
        );
    }

    #[test]
    fn tool_directives() {
        use Kind::*;
        assert_eq!(
            tokens("`if TOOL_NAME = \"ghdl\" then -- c\n` warning \"w\"\n`end\n`\n"),
            [
                ("`if", Keyword),
                ("=", Operator),
                ("\"ghdl\"", String),
                ("then", Keyword),
                ("-- c", Comment),
                ("`", Keyword),
                ("warning", Keyword),
                ("\"w\"", String),
                ("`end", Keyword),
                ("`", Operator),
            ]
        );
        // Nothing in a directive goes on past its line.
        assert_eq!(
            tokens("`protect /* a\nb */"),
            [("`protect", Keyword), ("/* a", Comment), ("*/", Operator),]
        );
        // The line in between doesn't change how a tick reads.
        assert_eq!(
            tokens("x'\n`if a\nlength"),
            [("'", Attribute), ("`if", Keyword), ("length", Attribute)]
        );
    }

    #[test]
    fn operators() {
        assert_eq!(
            tokens("a ?= b ?/= c ?? d ** e /= f <> g << .h >> @i ^ j .. k != l"),
            [
                ("?=", Kind::Operator),
                ("?/=", Kind::Operator),
                ("??", Kind::Operator),
                ("**", Kind::Operator),
                ("/=", Kind::Operator),
                ("<>", Kind::Operator),
                ("<<", Kind::Operator),
                (".", Kind::Punctuation),
                (">>", Kind::Operator),
                ("@", Kind::Operator),
                ("^", Kind::Operator),
                ("..", Kind::Operator),
                ("!=", Kind::Operator),
            ]
        );
    }

    #[test]
    fn conflict_markers() {
        assert_eq!(
            tokens("<<<<<<< a\nx <= y;\n=======\n>>>>>>> b\n <<<< c"),
            [
                ("<=", Kind::Operator),
                (";", Kind::Punctuation),
                ("<<<<", Kind::Operator),
            ]
        );
    }

    #[test]
    fn latin_1_characters() {
        // `é` is a letter, `×` a symbol that isn't VHDL, and `中` is past
        // Latin-1. A no-break space is a space.
        assert_eq!(
            identifiers("café a×b c中d e\u{a0}f"),
            ["café", "a", "b", "c", "d", "e", "f"]
        );
        assert_eq!(
            tokens("'中' \"中\" \\中\\"),
            [("'中'", Kind::String), ("\"中\"", Kind::String)]
        );
    }
}
