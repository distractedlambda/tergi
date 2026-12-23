//! A lexer for Java.
//!
//! It follows javac's tokenizer, `JavaTokenizer.java`, to find where
//! tokens start and end. Java's contextual keywords, such as `var`,
//! `record` and `yield`, are names to the tokenizer, and the parser
//! decides from the tokens around them whether they're keywords. So the
//! lexer first collects the tokens, and then colors each word with the
//! same lookahead that javac's parser uses, as far as it can without
//! parsing.

use std::ops::Range;

use logos::{Lexer, Logos};

use super::unicode::{
    COMBINING_MARK, CONNECTOR, CURRENCY, DIGIT, FORMAT, LETTER, LETTER_NUMBER, rest_of_name,
    whole_name,
};
use super::{Kind, Tokens};

#[derive(Logos, Debug, Clone, Copy, PartialEq, Eq)]
#[logos(skip r"[ \t\x0C\r\n]+")]
enum Token {
    #[token("//", line_comment)]
    #[token("/*", block_comment)]
    Comment,

    #[token("\"", string)]
    Str,

    #[token("'", char_literal)]
    Char,

    // Only the first digit, or a `.` and a digit. `number` finds the
    // rest, the way javac's `scanNumber` does.
    #[regex(r"\.?[0-9]", number)]
    Number,

    // The patterns only match ASCII, and the callbacks go on from there
    // (see `unicode`).
    #[regex(
        r"[A-Za-z$_][A-Za-z0-9$_\x00-\x08\x0E-\x1B\x7F]*",
        |lex| rest_of_name(lex, is_part)
    )]
    #[regex(r"[^\x00-\x7F]", |lex| whole_name(lex, is_start, is_part))]
    Word,

    // javac's operators, as the longest one that matches. Every prefix
    // of an operator is an operator too, so that's what javac's
    // `scanOperator` finds.
    #[regex(r"[=><!~?+\-*/&|^%]")]
    #[regex(r"==|<=|>=|!=|&&|\|\||\+\+|--|<<=?|>>>?=?|[+\-*/&|^%]=")]
    Operator,

    #[token("->")]
    Arrow,

    #[token(":")]
    Colon,

    #[token(";")]
    Semi,

    #[token(",")]
    Comma,

    #[token(".")]
    Dot,

    #[token("::")]
    #[token("...")]
    Punctuation,

    #[token("(")]
    #[token("[")]
    #[token("{")]
    Open,

    #[token(")")]
    #[token("]")]
    #[token("}")]
    Close,

    #[token("@")]
    At,
}

/// `Character.isJavaIdentifierStart`, which takes in currency symbols such
/// as `$` and connectors such as `_`.
fn is_start(c: char) -> bool {
    (LETTER | LETTER_NUMBER | CURRENCY | CONNECTOR).has(c)
}

/// `Character.isJavaIdentifierPart`, which also takes in the control
/// characters that names ignore.
fn is_part(c: char) -> bool {
    (LETTER | LETTER_NUMBER | CURRENCY | CONNECTOR | DIGIT | COMBINING_MARK | FORMAT).has(c)
        || matches!(c, '\0'..='\x08' | '\x0E'..='\x1B' | '\x7F'..='\u{9F}')
}

/// Skip to the end of the line. A `\r` ends it too.
fn line_comment(lex: &mut Lexer<Token>) {
    let rest = lex.remainder();
    lex.bump(rest.find(['\n', '\r']).unwrap_or(rest.len()));
}

/// Skip to the end of a block comment. Block comments don't nest, and
/// one without its end runs on to the end of the text.
fn block_comment(lex: &mut Lexer<Token>) {
    let rest = lex.remainder();
    lex.bump(rest.find("*/").map_or(rest.len(), |i| i + 2));
}

/// Skip to the end of a string or a text block, after its first quote.
fn string(lex: &mut Lexer<Token>) {
    let rest = lex.remainder().as_bytes();
    let end = match rest.strip_prefix(b"\"\"") {
        Some(after) => text_block(after).map_or(2, |n| n + 2),
        None => quoted_end(rest, b'"'),
    };
    lex.bump(end);
}

/// The length of a text block after its opening `"""`, up to and with
/// its closing `"""`. javac reads `"""` as the start of a text block,
/// which only whitespace and a line break may follow on its line. When
/// something else follows, it reports an error after the spaces, and we
/// give the `"""` and the spaces the string color. Without its closing
/// `"""`, a text block runs on to the end of the text.
fn text_block(rest: &[u8]) -> Option<usize> {
    let mut i = 0;
    while matches!(rest.get(i), Some(b' ' | b'\t' | b'\x0C')) {
        i += 1;
    }
    if !matches!(rest.get(i), Some(b'\n' | b'\r')) {
        return Some(i);
    }
    while i < rest.len() {
        if rest[i..].starts_with(b"\"\"\"") {
            return Some(i + 3);
        }
        // An escape such as `\"` can't end the text block.
        i += if rest[i] == b'\\' { 2 } else { 1 };
    }
    Some(rest.len())
}

/// Where a string or character literal ends, after its opening quote. A
/// line break can't be in one, so one without its closing quote ends with
/// its line, and so does a backslash at the end of a line.
fn quoted_end(rest: &[u8], quote: u8) -> usize {
    let mut i = 0;
    while i < rest.len() {
        match rest[i] {
            b'\n' | b'\r' => return i,
            b'\\' if !matches!(rest.get(i + 1), Some(b'\n' | b'\r')) => i += 2,
            c if c == quote => return i + 1,
            _ => i += 1,
        }
    }
    rest.len()
}

/// Skip to the end of a character literal. javac reads `''` as an empty
/// one. It reads one character, or one escape, before the closing quote,
/// but we read up to the quote as in a string, so that `'ab'` is one
/// token. That only happens in code with errors.
fn char_literal(lex: &mut Lexer<Token>) {
    let end = quoted_end(lex.remainder().as_bytes(), b'\'');
    lex.bump(end);
}

/// Find the end of a number, after the digit or the `.` and digit that
/// Logos matched.
fn number(lex: &mut Lexer<Token>) {
    let start = lex.span().start;
    let s = lex.source().as_bytes();
    let end = number_end(s, start);
    lex.bump(end - lex.span().end);
}

/// Whether `b` is a digit in `radix`, which is 2, 8, 10 or 16. javac
/// also takes digits from other scripts, with an error, but we don't.
fn is_digit(b: Option<&u8>, radix: u32) -> bool {
    b.is_some_and(|&b| (b as char).is_digit(radix))
}

/// The numbers follow javac's `scanNumber` and the functions it calls.
/// They read whatever a number could go on with and leave the errors for
/// later, so `0b123` and `1e` are each one number, and so is `1.f` in
/// `1.foo`. Digits can have underscores between them.
fn number_end(s: &[u8], start: usize) -> usize {
    let mut i = start;
    if s[i] == b'.' {
        return fraction_and_suffix(s, i + 1);
    }
    if s[i] == b'0' {
        i += 1;
        match s.get(i) {
            Some(b'x' | b'X') => return scan_number(s, skip_underscores(s, i + 1), 16),
            Some(b'b' | b'B') => return scan_number(s, skip_underscores(s, i + 1), 2),
            _ => return scan_number(s, skip_underscores(s, i), 8),
        }
    }
    scan_number(s, i, 10)
}

fn skip_underscores(s: &[u8], mut i: usize) -> usize {
    while s.get(i) == Some(&b'_') {
        i += 1;
    }
    i
}

/// Digits and underscores, from a digit. Binary and octal numbers take
/// in any decimal digit, which javac reports as an error.
fn scan_digits(s: &[u8], mut i: usize, radix: u32) -> usize {
    i += 1;
    while is_digit(s.get(i), radix) || s.get(i) == Some(&b'_') {
        i += 1;
    }
    i
}

fn scan_number(s: &[u8], mut i: usize, radix: u32) -> usize {
    let digit_radix = radix.max(10);
    let seen = is_digit(s.get(i), digit_radix);
    if seen {
        i = scan_digits(s, i, digit_radix);
    }
    let decimal = radix == 8 || radix == 10;
    match s.get(i) {
        Some(b'.') if radix == 16 => hex_fraction(s, i + 1, seen),
        Some(b'p' | b'P') if radix == 16 && seen => hex_exponent_and_suffix(s, i),
        Some(b'.') if decimal => fraction_and_suffix(s, i + 1),
        Some(b'e' | b'E' | b'f' | b'F' | b'd' | b'D') if decimal => fraction_and_suffix(s, i),
        Some(b'l' | b'L') => i + 1,
        _ => i,
    }
}

/// The digits after a decimal point, and an exponent.
fn fraction(s: &[u8], mut i: usize) -> usize {
    i = skip_underscores(s, i);
    if is_digit(s.get(i), 10) {
        i = scan_digits(s, i, 10);
    }
    if matches!(s.get(i), Some(b'e' | b'E')) {
        i = skip_underscores(s, i + 1);
        if matches!(s.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        i = skip_underscores(s, i);
        if is_digit(s.get(i), 10) {
            i = scan_digits(s, i, 10);
        }
    }
    i
}

fn fraction_and_suffix(s: &[u8], i: usize) -> usize {
    let i = fraction(s, i);
    match s.get(i) {
        Some(b'f' | b'F' | b'd' | b'D') => i + 1,
        _ => i,
    }
}

/// The digits after the point of a hexadecimal number, and the exponent
/// that it needs. Without a digit on either side of the point, javac
/// stops after it.
fn hex_fraction(s: &[u8], mut i: usize, mut seen: bool) -> usize {
    i = skip_underscores(s, i);
    if is_digit(s.get(i), 16) {
        seen = true;
        i = scan_digits(s, i, 16);
    }
    if seen {
        hex_exponent_and_suffix(s, i)
    } else {
        i
    }
}

fn hex_exponent_and_suffix(s: &[u8], mut i: usize) -> usize {
    if matches!(s.get(i), Some(b'p' | b'P')) {
        i = skip_underscores(s, i + 1);
        if matches!(s.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        i = skip_underscores(s, i);
        if is_digit(s.get(i), 10) {
            i = scan_digits(s, i, 10);
        }
    }
    match s.get(i) {
        Some(b'f' | b'F' | b'd' | b'D') => i + 1,
        _ => i,
    }
}

/// The pieces of a string, a text block or a character literal. A
/// backslash before anything else is plain string.
#[derive(Logos, Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    // The last ones are line breaks, which only text blocks can escape,
    // and Unicode escapes, which javac reads before anything else.
    #[regex(r#"\\([btnfrs"'\\]|[0-3][0-7]?[0-7]?|[4-7][0-7]?|\r\n|\r|\n|u+[0-9a-fA-F]{4})"#)]
    Escape,
    #[regex(r"[^\\]+", allow_greedy = true)]
    Text,
}

/// The reserved words, including `_`, and the literals.
const KEYWORDS: &[&str] = &[
    "_",
    "abstract",
    "assert",
    "boolean",
    "break",
    "byte",
    "case",
    "catch",
    "char",
    "class",
    "const",
    "continue",
    "default",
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
    "instanceof",
    "int",
    "interface",
    "long",
    "native",
    "new",
    "package",
    "private",
    "protected",
    "public",
    "return",
    "short",
    "static",
    "strictfp",
    "super",
    "switch",
    "synchronized",
    "this",
    "throw",
    "throws",
    "transient",
    "try",
    "void",
    "volatile",
    "while",
];

const LITERALS: &[&str] = &["true", "false", "null"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum T {
    Word,
    Str,
    Number,
    Operator,
    Arrow,
    Colon,
    Semi,
    Comma,
    Dot,
    Punctuation,
    Open(u8),
    Close(u8),
    At,
}

struct Tok {
    r: Range<usize>,
    t: T,
}

/// A bracket we're inside of.
struct Frame {
    open: u8,
    /// The parentheses after `if`, `while` or `for`, which a statement
    /// follows.
    cond: bool,
    /// The braces around the body of a module declaration.
    module: bool,
}

/// The directive of a module declaration that we're in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Directive {
    None,
    /// `requires`, and whether its name hasn't started yet, so that
    /// `transitive` can still be a modifier.
    Requires {
        modifiers: bool,
    },
    /// `exports` and `opens`, whose `to` comes after the package's name,
    /// and `provides`, whose `with` comes after the service's name.
    /// `named` says whether that name has started, and `done` whether
    /// the word came already.
    Names {
        word: &'static str,
        named: bool,
        done: bool,
    },
}

/// What comes next in the name of an annotation, as in `@a.b.C`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Annotation {
    Name,
    Dot,
}

struct State<'a> {
    text: &'a str,
    toks: &'a [Tok],
    out: Vec<(Range<usize>, Kind)>,
    stack: Vec<Frame>,
    /// Whether the token we're at starts a statement.
    statement: bool,
    /// The depth of the brackets that a `case` label is at, until its
    /// `:` or `->`.
    case: Option<usize>,
    /// Whether the word before a `:` started a statement, so that the
    /// `:` ends a label.
    label: bool,
    /// Whether the next `(` holds the condition of `if`, `while` or
    /// `for`.
    cond: bool,
    /// Whether the next `{` opens the body of a module declaration.
    module: bool,
    directive: Directive,
    annotation: Option<Annotation>,
}

impl<'a> State<'a> {
    fn slice(&self, i: usize) -> &'a str {
        let text: &'a str = self.text;
        self.toks.get(i).map_or("", |t| &text[t.r.clone()])
    }

    fn kind(&self, i: usize) -> Option<T> {
        self.toks.get(i).map(|t| t.t)
    }

    fn is_word(&self, i: usize, w: &str) -> bool {
        self.kind(i) == Some(T::Word) && self.slice(i) == w
    }

    fn is_op(&self, i: usize, op: &str) -> bool {
        self.kind(i) == Some(T::Operator) && self.slice(i) == op
    }

    /// Whether the token at `i` is what javac calls an identifier: a
    /// word that isn't reserved. Contextual keywords count.
    fn is_ident(&self, i: usize) -> bool {
        let w = self.slice(i);
        self.kind(i) == Some(T::Word) && !KEYWORDS.contains(&w) && !LITERALS.contains(&w)
    }

    fn run(&mut self) {
        let mut i = 0;
        while i < self.toks.len() {
            let r = self.toks[i].r.clone();
            let t = self.toks[i].t;
            let statement = std::mem::replace(&mut self.statement, false);
            let label = std::mem::replace(&mut self.label, false);
            let cond = std::mem::replace(&mut self.cond, false);
            let annotation = self.annotation.take();
            let kind = match t {
                T::Word => {
                    let (kind, n) = self.word(i, statement, annotation);
                    let end = self.toks[i + n].r.end;
                    self.out.push((r.start..end, kind));
                    i += n + 1;
                    continue;
                }
                T::Str => {
                    self.string(r);
                    i += 1;
                    continue;
                }
                T::Number => Kind::Number,
                T::Operator | T::Arrow => {
                    if t == T::Arrow && self.case == Some(self.stack.len()) {
                        self.case = None;
                    }
                    Kind::Operator
                }
                T::Colon => {
                    if self.case == Some(self.stack.len()) {
                        self.case = None;
                        self.statement = true;
                    } else if label || i > 0 && self.is_word(i - 1, "default") {
                        self.statement = true;
                    }
                    Kind::Punctuation
                }
                T::Semi => {
                    self.statement = true;
                    self.case = None;
                    self.directive = Directive::None;
                    Kind::Punctuation
                }
                T::Dot if annotation == Some(Annotation::Dot) && self.is_ident(i + 1) => {
                    self.annotation = Some(Annotation::Name);
                    Kind::Attribute
                }
                T::Comma | T::Dot | T::Punctuation => Kind::Punctuation,
                T::Open(b) => {
                    let module = b == b'{' && self.module && self.stack.is_empty();
                    if b == b'{' {
                        self.module = false;
                        self.statement = true;
                    }
                    self.stack.push(Frame {
                        open: b,
                        cond: cond && b == b'(',
                        module,
                    });
                    Kind::Punctuation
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
                        let frame = &self.stack[at];
                        self.statement = b == b'}' || frame.cond;
                        self.stack.truncate(at);
                        if self.case.is_some_and(|d| d > at) {
                            self.case = None;
                        }
                    }
                    Kind::Punctuation
                }
                T::At => {
                    if self.is_word(i + 1, "interface") {
                        Kind::Keyword
                    } else {
                        self.annotation = Some(Annotation::Name);
                        Kind::Attribute
                    }
                }
            };
            self.out.push((r, kind));
            i += 1;
        }
    }

    /// The color of the word at `i`, and how many tokens after it are
    /// part of it. Only `non-sealed` has any.
    fn word(&mut self, i: usize, statement: bool, annotation: Option<Annotation>) -> (Kind, usize) {
        let w = self.slice(i);
        if LITERALS.contains(&w) {
            return (Kind::Constant, 0);
        }
        if KEYWORDS.contains(&w) {
            match w {
                "if" | "while" | "for" => self.cond = true,
                "else" | "do" => self.statement = true,
                "case" => self.case = Some(self.stack.len()),
                _ => {}
            }
            return (Kind::Keyword, 0);
        }
        if annotation == Some(Annotation::Name) {
            self.annotation = Some(Annotation::Dot);
            return (Kind::Attribute, 0);
        }
        self.label = statement;
        // A word after a `.` is a name, whatever it is.
        if i > 0 && self.kind(i - 1) == Some(T::Dot) {
            return (Kind::Identifier, 0);
        }
        if self.module_body()
            && let Some(kind) = self.directive(i, statement)
        {
            return (kind, 0);
        }
        let keyword = match w {
            // A local variable's type, or a lambda's parameter's.
            "var" => self.is_ident(i + 1) || self.is_word(i + 1, "_"),
            "record" | "permits" => self.is_ident(i + 1),
            "yield" => statement && self.yield_statement(i),
            "sealed" => self.sealed_before(i + 1, false),
            "non" if self.non_sealed(i) && self.sealed_before(i + 3, true) => {
                return (Kind::Keyword, 2);
            }
            "when" => self.guard(i),
            "module" if i > 0 && self.is_word(i - 1, "import") => self.is_ident(i + 1),
            "module" if self.module_declaration(i + 1) => {
                self.module = true;
                true
            }
            "open" => self.is_word(i + 1, "module") && self.module_declaration(i + 2),
            _ => false,
        };
        let kind = if keyword {
            Kind::Keyword
        } else {
            Kind::Identifier
        };
        (kind, 0)
    }

    fn module_body(&self) -> bool {
        self.stack.len() == 1 && self.stack[0].module
    }

    /// The color of a word in the body of a module declaration, if it's
    /// one of the words of its directives.
    fn directive(&mut self, i: usize, statement: bool) -> Option<Kind> {
        let w = self.slice(i);
        if statement {
            self.directive = match w {
                "requires" => Directive::Requires { modifiers: true },
                "exports" | "opens" => Directive::Names {
                    word: "to",
                    named: false,
                    done: false,
                },
                "provides" => Directive::Names {
                    word: "with",
                    named: false,
                    done: false,
                },
                "uses" => Directive::None,
                _ => return None,
            };
            return Some(Kind::Keyword);
        }
        let next = self.kind(i + 1);
        match &mut self.directive {
            // `requires transitive;` requires a module called
            // `transitive`.
            Directive::Requires { modifiers } => {
                if *modifiers && w == "transitive" && !matches!(next, Some(T::Semi | T::Dot)) {
                    return Some(Kind::Keyword);
                }
                *modifiers = false;
            }
            Directive::Names { word, named, done } => {
                if *named && !*done && w == *word {
                    *done = true;
                    return Some(Kind::Keyword);
                }
                *named = true;
            }
            Directive::None => {}
        }
        None
    }

    /// Whether the `yield` at `i`, at the start of a statement, starts a
    /// `yield` statement. javac decides from the token after it, in
    /// `blockStatement`.
    fn yield_statement(&self, i: usize) -> bool {
        let n = i + 1;
        match self.kind(n) {
            Some(T::Word) => {
                let w = self.slice(n);
                self.is_ident(n)
                    || LITERALS.contains(&w)
                    || matches!(
                        w,
                        "_" | "new"
                            | "switch"
                            | "this"
                            | "super"
                            | "byte"
                            | "char"
                            | "short"
                            | "int"
                            | "long"
                            | "float"
                            | "double"
                            | "void"
                            | "boolean"
                    )
            }
            Some(T::Str | T::Number | T::Semi) => true,
            Some(T::Operator) => match self.slice(n) {
                "+" | "-" | "!" | "~" => true,
                "++" | "--" => self.kind(n + 1) != Some(T::Semi),
                _ => false,
            },
            Some(T::Open(b'(')) => {
                // A call has commas between its arguments, except in type
                // arguments, while a parenthesized expression has none.
                // `yield()` is a call too. A lambda's parameters are
                // followed by `->`.
                let mut j = n + 1;
                let mut depth = 1;
                let mut comma = false;
                let mut types = false;
                while j < self.toks.len() && depth != 0 {
                    match self.toks[j].t {
                        T::Open(b'(') => depth += 1,
                        T::Close(b')') => depth -= 1,
                        T::Comma if depth == 1 && !types => comma = true,
                        T::Operator if self.slice(j) == "<" => types = true,
                        T::Operator if self.slice(j) == ">" => types = false,
                        _ => {}
                    }
                    j += 1;
                }
                (!comma && j != n + 2) || self.kind(j) == Some(T::Arrow)
            }
            _ => false,
        }
    }

    /// Whether `non-sealed` starts at `i`, with nothing between its
    /// parts.
    fn non_sealed(&self, i: usize) -> bool {
        self.is_word(i, "non")
            && self.is_op(i + 1, "-")
            && self.is_word(i + 2, "sealed")
            && self.toks[i].r.end == self.toks[i + 1].r.start
            && self.toks[i + 1].r.end == self.toks[i + 2].r.start
    }

    /// Whether the token at `i` can follow `sealed` or `non-sealed` as a
    /// modifier: another modifier, or what starts a class or an
    /// interface. javac's `allowedAfterSealedOrNonSealed`.
    fn sealed_before(&self, i: usize, non_sealed: bool) -> bool {
        match self.kind(i) {
            Some(T::At) => non_sealed || !self.is_word(i + 1, "interface"),
            Some(T::Word) => {
                matches!(
                    self.slice(i),
                    "public"
                        | "protected"
                        | "private"
                        | "abstract"
                        | "static"
                        | "final"
                        | "strictfp"
                        | "class"
                        | "interface"
                        | "enum"
                        | "sealed"
                ) || self.non_sealed(i)
            }
            _ => false,
        }
    }

    /// Whether the `when` at `i` starts the guard of a pattern in a
    /// `case` label, as in `case Point(var x, var y) when x > 0 ->`. It
    /// comes after the name that the pattern binds, or after the `)` of
    /// a record pattern. A `when` before `->` or `:` is the name itself.
    fn guard(&self, i: usize) -> bool {
        if self.case != Some(self.stack.len()) || i == 0 {
            return false;
        }
        let after_pattern = self.is_ident(i - 1)
            || self.is_word(i - 1, "_")
            || self.kind(i - 1) == Some(T::Close(b')'));
        let before_expression = !matches!(
            self.kind(i + 1),
            None | Some(T::Arrow | T::Colon | T::Comma | T::Semi | T::Close(_))
        );
        after_pattern && before_expression
    }

    /// Whether a module's name and its `{` start at `i`, at the top
    /// level, after `module` or `open module`.
    fn module_declaration(&self, mut i: usize) -> bool {
        if !self.stack.is_empty() || !self.is_ident(i) {
            return false;
        }
        i += 1;
        while self.kind(i) == Some(T::Dot) && self.is_ident(i + 1) {
            i += 2;
        }
        self.kind(i) == Some(T::Open(b'{'))
    }

    /// Color a string, a text block or a character literal, and the
    /// escapes in it.
    fn string(&mut self, r: Range<usize>) {
        for (part, p) in Part::lexer(&self.text[r.clone()]).spanned() {
            let kind = match part {
                Ok(Part::Escape) => Kind::Escape,
                _ => Kind::String,
            };
            self.out.push((r.start + p.start..r.start + p.end, kind));
        }
    }
}

pub fn lex(text: &str, out: &mut Tokens) {
    let mut colored = Vec::new();
    let mut toks = Vec::new();
    // A script that the `java` launcher runs can start with a `#!` line,
    // which the launcher leaves out.
    let start = if text.starts_with("#!") {
        let end = text.find(['\n', '\r']).unwrap_or(text.len());
        colored.push((0..end, Kind::Comment));
        end
    } else {
        0
    };
    let mut lex = Token::lexer(&text[start..]);
    while let Some(token) = lex.next() {
        let span = lex.span();
        let r = start + span.start..start + span.end;
        let t = match token {
            Ok(Token::Comment) => {
                colored.push((r, Kind::Comment));
                continue;
            }
            Ok(Token::Str | Token::Char) => T::Str,
            Ok(Token::Number) => T::Number,
            Ok(Token::Word) => T::Word,
            Ok(Token::Operator) => T::Operator,
            Ok(Token::Arrow) => T::Arrow,
            Ok(Token::Colon) => T::Colon,
            Ok(Token::Semi) => T::Semi,
            Ok(Token::Comma) => T::Comma,
            Ok(Token::Dot) => T::Dot,
            Ok(Token::Punctuation) => T::Punctuation,
            Ok(Token::Open) => T::Open(text.as_bytes()[r.start]),
            Ok(Token::Close) => T::Close(text.as_bytes()[r.start]),
            Ok(Token::At) => T::At,
            Err(()) => continue,
        };
        toks.push(Tok { r, t });
    }
    let mut state = State {
        text,
        toks: &toks,
        out: colored,
        stack: Vec::new(),
        statement: true,
        case: None,
        label: false,
        cond: false,
        module: false,
        directive: Directive::None,
        annotation: None,
    };
    state.run();
    out.push_sorted(state.out);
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
            tokens("public class A<T> extends B { int x = 0x1F; String s() { return null; } }"),
            [
                ("public", Keyword),
                ("class", Keyword),
                ("<", Operator),
                (">", Operator),
                ("extends", Keyword),
                ("{", Punctuation),
                ("int", Keyword),
                ("=", Operator),
                ("0x1F", Number),
                (";", Punctuation),
                ("()", Punctuation),
                ("{", Punctuation),
                ("return", Keyword),
                ("null", Constant),
                (";", Punctuation),
                ("}", Punctuation),
                ("}", Punctuation),
            ]
        );
        assert_eq!(
            identifiers("public class A<T> extends B { int x; String s() {} }"),
            ["A", "T", "B", "x", "String", "s"]
        );
    }

    #[test]
    fn keywords_and_literals() {
        assert_eq!(
            kinds_of(
                "goto const _ this super true false null instanceof strictfp String $x _y",
                Kind::Keyword
            ),
            [
                "goto",
                "const",
                "_",
                "this",
                "super",
                "instanceof",
                "strictfp"
            ]
        );
        assert_eq!(
            kinds_of("true false null", Kind::Constant),
            ["true", "false", "null"]
        );
        // Reserved words stay keywords after a dot.
        assert_eq!(
            kinds_of("A.class a.this o.new I() a.super.m()", Kind::Keyword),
            ["class", "this", "new", "super"]
        );
        assert_eq!(
            identifiers("$x _y café a\u{200B}b x$1"),
            ["$x", "_y", "café", "a\u{200B}b", "x$1"]
        );
    }

    #[test]
    fn comments() {
        use Kind::*;
        assert_eq!(
            tokens("/* a /* b */ c */ // d\r\n/** e */ /// f\nx /*"),
            [
                ("/* a /* b */", Comment),
                ("*/", Operator),
                ("// d", Comment),
                ("/** e */", Comment),
                ("/// f", Comment),
                ("/*", Comment),
            ]
        );
        assert_eq!(tokens("/**/x"), [("/**/", Comment)]);
        assert_eq!(
            tokens("#!/usr/bin/env java --source 25\nclass"),
            [
                ("#!/usr/bin/env java --source 25", Comment),
                ("class", Keyword)
            ]
        );
    }

    #[test]
    fn strings_and_escapes() {
        use Kind::*;
        assert_eq!(
            tokens(r#""a\n\t\"\\\0\12\377\400\s\u00e9\uuu0041\q\u12""#),
            [
                ("\"a", String),
                // `\400` is `\40` and `0`.
                (r#"\n\t\"\\\0\12\377\40"#, Escape),
                ("0", String),
                ("\\s\\u00e9\\uuu0041", Escape),
                ("\\q\\u12\"", String),
            ]
        );
        assert_eq!(
            tokens(r"'a' '\'' '\\' '\u0000' ''"),
            [
                ("'a'", String),
                ("'", String),
                ("\\'", Escape),
                ("'", String),
                ("'", String),
                ("\\\\", Escape),
                ("'", String),
                ("'", String),
                ("\\u0000", Escape),
                ("'", String),
                ("''", String),
            ]
        );
        // A string or a character literal ends with its line, even after
        // a backslash.
        assert_eq!(
            tokens("\"open\nint '\\\nx \"a\\\r\n"),
            [
                ("\"open", String),
                ("int", Keyword),
                ("'\\", String),
                ("\"a\\", String),
            ]
        );
    }

    #[test]
    fn text_blocks() {
        use Kind::*;
        assert_eq!(
            tokens("\"\"\"  \n  a \"\" \\\"\"\" b\\\n  \\n\"\"\"; int"),
            [
                ("\"\"\"  \n  a \"\" ", String),
                ("\\\"", Escape),
                ("\"\" b", String),
                ("\\\n", Escape),
                ("  ", String),
                ("\\n", Escape),
                ("\"\"\"", String),
                (";", Punctuation),
                ("int", Keyword),
            ]
        );
        // Only whitespace and a line break can follow the opening quotes.
        assert_eq!(
            tokens("\"\"\" a\"\"\" int"),
            [("\"\"\" ", String), ("\"\"\" ", String), ("int", Keyword)]
        );
        assert_eq!(tokens("\"\"\"\nopen"), [("\"\"\"\nopen", String)]);
        // `""` is an empty string.
        assert_eq!(
            tokens("\"\" + \"\""),
            [("\"\"", String), ("+", Operator), ("\"\"", String)]
        );
    }

    #[test]
    fn numbers() {
        assert_eq!(
            kinds_of(
                "0 0L 0x1F 0XffL 0b1010 0b12 017 09.5 1_000_000 1.5e+10f .5 1. 1e5 1f 2d \
                 0x1.8p-3 0x.8p1 0x1p3f 1e 0x",
                Kind::Number
            ),
            [
                "0",
                "0L",
                "0x1F",
                "0XffL",
                "0b1010",
                "0b12",
                "017",
                "09.5",
                "1_000_000",
                "1.5e+10f",
                ".5",
                "1.",
                "1e5",
                "1f",
                "2d",
                "0x1.8p-3",
                "0x.8p1",
                "0x1p3f",
                "1e",
                "0x",
            ]
        );
        // `1.` and `.2`.
        assert_eq!(identifiers("1..2"), [] as [&str; 0]);
        assert_eq!(tokens("1..2"), [("1..2", Kind::Number)]);
        // A suffix ends a number, and a name can follow it.
        assert_eq!(
            kinds_of("1.foo 10Lx 1abc", Kind::Number),
            ["1.f", "10L", "1"]
        );
        assert_eq!(identifiers("1.foo 10Lx 1abc"), ["oo", "x", "abc"]);
    }

    #[test]
    fn operators_and_punctuation() {
        use Kind::*;
        assert_eq!(
            kinds_of(
                "a >>>= b >>> c >> d -> e :: f ... g ? h : i != j ++ -- && ^=",
                Operator
            ),
            [">>>=", ">>>", ">>", "->", "?", "!=", "++", "--", "&&", "^="]
        );
        assert_eq!(
            kinds_of("a :: b ( c ... ) [ d ] { e ; f , g . h : i }", Punctuation),
            [
                "::", "(", "...", ")", "[", "]", "{", ";", ",", ".", ":", "}"
            ]
        );
    }

    #[test]
    fn annotations() {
        use Kind::*;
        assert_eq!(
            tokens("@Override @a.b.C(x = 1) @ /* c */ D public @interface E {}"),
            [
                ("@Override", Attribute),
                ("@a.b.C", Attribute),
                ("(", Punctuation),
                ("=", Operator),
                ("1", Number),
                (")", Punctuation),
                ("@", Attribute),
                ("/* c */", Comment),
                ("D", Attribute),
                ("public", Keyword),
                ("@interface", Keyword),
                ("{}", Punctuation),
            ]
        );
        // A keyword ends the name, and so does a dot that a name doesn't
        // follow.
        assert_eq!(
            tokens("java.lang.@NonNull String @A.class"),
            [
                (".", Punctuation),
                (".", Punctuation),
                ("@NonNull", Attribute),
                ("@A", Attribute),
                (".", Punctuation),
                ("class", Keyword),
            ]
        );
    }

    #[test]
    fn var_record_and_permits() {
        use Kind::*;
        assert_eq!(
            kinds_of(
                "var x = 1; for (var e : es) {} (var a, var _) -> a; var.f(var); int var = 2;",
                Keyword
            ),
            ["var", "for", "var", "var", "var", "_", "int"]
        );
        assert_eq!(
            kinds_of(
                "record P(int x) {} record Q<T>() {} Record record = r; record.x(); x.record y",
                Keyword
            ),
            ["record", "int", "record"]
        );
        assert_eq!(
            kinds_of(
                "sealed interface S permits A, B {} permits = 1; class C<T> permits D {}",
                Keyword
            ),
            ["sealed", "interface", "permits", "class", "permits"]
        );
    }

    #[test]
    fn sealed_and_non_sealed() {
        use Kind::*;
        assert_eq!(
            kinds_of(
                "public sealed abstract class A {} non-sealed class B {} \
                 sealed non-sealed @A interface C {} non-sealed @interface D {}",
                Keyword
            ),
            [
                "public",
                "sealed",
                "abstract",
                "class",
                "non-sealed",
                "class",
                "sealed",
                "non-sealed",
                "interface",
                "non-sealed",
                "@interface",
            ]
        );
        // `sealed @interface` isn't allowed, so there `sealed` is a name.
        // So it is before anything else, and in `non - sealed`.
        assert_eq!(
            kinds_of(
                "sealed @interface A {} x = sealed; y = non-sealed; z = non - sealed;",
                Keyword
            ),
            ["@interface"]
        );
        assert_eq!(
            identifiers("x = non-sealed; y = non - sealed;"),
            ["x", "non", "sealed", "y", "non", "sealed"]
        );
    }

    #[test]
    fn yield_statements() {
        use Kind::*;
        let yields = |text| {
            kinds_of(text, Keyword)
                .into_iter()
                .filter(|w| *w == "yield")
                .count()
        };
        for text in [
            "case 1: yield 2;",
            "default: yield -1;",
            "case 1 -> { yield x; }",
            "{ yield (x); }",
            "{ yield (a, b) -> a; }",
            "{ yield ++x; }",
            "{ yield !x; }",
            "{ yield new A(); }",
            "{ yield \"s\"; }",
            "{ yield switch (x) { default -> 1; }; }",
            "if (a) yield 1; else yield 2;",
            "while (f(x)) yield 1;",
            "l: yield 1;",
        ] {
            assert!(yields(text) >= 1, "{text}");
        }
        for text in [
            "Thread.yield();",
            "{ yield(a, b); }",
            "{ yield(); }",
            "{ yield = 1; }",
            "{ yield++; }",
            "{ yield.f(); }",
            "{ yield[0] = 1; }",
            "x = yield + 1;",
            "int yield;",
            "f(yield)",
            "case 1 -> yield + 1;",
            "a ? b : yield;",
        ] {
            assert_eq!(yields(text), 0, "{text}");
        }
        assert_eq!(yields("if (a) yield 1; else yield 2;"), 2);
    }

    #[test]
    fn guards() {
        use Kind::*;
        let whens = |text| {
            kinds_of(text, Keyword)
                .into_iter()
                .filter(|w| *w == "when")
                .count()
        };
        assert_eq!(whens("case Point p when p.x() > 0 -> 1;"), 1);
        assert_eq!(whens("case Point(var x, var y) when x > y:"), 1);
        assert_eq!(whens("case A _ when b -> 1; case B b when (c) -> 2;"), 2);
        // A `when` right before `->` or `:` is the name of the binding.
        assert_eq!(whens("case A when -> 1; case A when:"), 0);
        // Outside a `case` label, `when` is a name.
        assert_eq!(whens("case A a -> when(x); x when y;"), 0);
        assert_eq!(whens("case A a when b -> { case B c when d -> 1; }"), 2);
        assert_eq!(identifiers("case X when"), ["X", "when"]);
        assert_eq!(tokens("case A a when f(when) -> 1;")[1], ("when", Keyword));
    }

    #[test]
    fn modules() {
        use Kind::*;
        let text = "import java.util.*;\n\
                    @Deprecated open module a.b {\n\
                    requires transitive static c.d;\n\
                    requires transitive;\n\
                    requires static transitive.e;\n\
                    exports to to to;\n\
                    opens f.g to h, i;\n\
                    uses j.K;\n\
                    provides l.M with n.O, P;\n\
                    }";
        assert_eq!(
            kinds_of(text, Keyword),
            [
                "import",
                "open",
                "module",
                "requires",
                "transitive",
                "static",
                "requires",
                "requires",
                "static",
                "exports",
                "to",
                "opens",
                "to",
                "uses",
                "provides",
                "with",
            ]
        );
        assert_eq!(
            identifiers(text),
            [
                "java",
                "util",
                "a",
                "b",
                "c",
                "d",
                "transitive",
                "transitive",
                "e",
                "to",
                "to",
                "f",
                "g",
                "h",
                "i",
                "j",
                "K",
                "l",
                "M",
                "n",
                "O",
                "P",
            ]
        );
        // Outside a module declaration, these are names, and `module` is
        // only a keyword before a name and a `{`.
        assert_eq!(
            kinds_of(
                "class A { requires x; module m { } void f() { open module y {} } }",
                Keyword
            ),
            ["class", "void"]
        );
        assert_eq!(
            kinds_of("import module java.base; import module.a;", Keyword),
            ["import", "module", "import"]
        );
    }
}
