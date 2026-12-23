//! A lexer for JavaScript.
//!
//! It follows the ECMAScript standard closely enough to find where
//! comments, strings, template literals and regular expressions start and
//! end, but it doesn't check that they're valid.
//!
//! A `/` can start a regular expression or divide, and only the parser
//! knows which. So we guess from the token before it, and we keep a stack
//! of the brackets we're inside of to make better guesses after `)` and
//! `}` (see `Prev`). Without a parser we also can't know what a name
//! stands for, so every name that isn't a keyword gets a color from its
//! spelling (see `Kind::Identifier`).
//!
//! It also reads HipHop.js, which adds synchronous reactive statements
//! to JavaScript. They come after the word `hiphop`, as in
//! `hiphop module() { in A; out O; every (A.now) { emit O(); } }`, and
//! HipHop's words are only keywords inside them (see `Statement`).
//!
//! And it reads TypeScript, whose tokens are JavaScript's. Its own words,
//! such as `type`, `readonly` and `as`, are keywords only where the
//! TypeScript parser would read them as keywords (see `State::ts_word`),
//! and a few tokens change what a `/` or `{` after them means.

use logos::{Lexer, Logos};

use super::unicode::{ID_CONTINUE, ID_START, rest_of_name, whole_name};
use super::{Kind, Language, Tokens};

#[derive(Logos, Debug, Clone, Copy, PartialEq, Eq)]
// White space and line terminators, as the standard lists them.
#[logos(skip r"[\t\n\x0B\x0C\r \u{A0}\u{FEFF}\u{2028}\u{2029}\p{Zs}]+")]
enum Token {
    #[regex(r"//[^\n\r\u{2028}\u{2029}]*", allow_greedy = true)]
    #[token("/*", block_comment)]
    Comment,

    #[token("'", quoted)]
    #[token("\"", quoted)]
    Str,

    // Only the opening backquote. `lex` reads the rest of the template,
    // because a `${` in it holds code.
    #[token("`")]
    Template,

    #[regex(r"0[xX][0-9a-fA-F_]+n?")]
    #[regex(r"0[oO][0-7_]+n?")]
    #[regex(r"0[bB][01_]+n?")]
    #[regex(r"[0-9][0-9_]*(\.[0-9_]*)?([eE][+-]?[0-9_]+)?n?")]
    #[regex(r"\.[0-9][0-9_]*([eE][+-]?[0-9_]+)?")]
    Number,

    // A word is a keyword or a name depending on where it is, so `lex`
    // sorts them out. `#` starts the name of a private class member. The
    // patterns only match ASCII, and the callbacks go on from there (see
    // `unicode`).
    #[regex(r"#?[A-Za-z$_][A-Za-z0-9$_]*", |lex| rest_of_name(lex, is_part))]
    #[regex(r"#?[^\x00-\x7F]", |lex| whole_name(lex, |c| ID_START.has(c), is_part), priority = 1)]
    Word,

    #[token("++")]
    #[token("--")]
    Step,

    #[regex(r"[-+*/%&|^<>!=]=?")]
    #[regex(r"===|!==|\*\*=?|<<=?|>>>?=?|&&=?|\|\|=?|\?\?=?|=>|\.\.\.|~")]
    Operator,

    // Optional chaining, `?.`, joins the `.` to the `?`, but not in
    // `a?.5:1`, where `.5` is a number.
    #[token("?", optional_chain)]
    Question,

    #[token("(")]
    #[token("[")]
    #[token("{")]
    Open,

    #[token(")")]
    #[token("]")]
    #[token("}")]
    Close,

    #[token(".")]
    Dot,

    #[token(",")]
    #[token(";")]
    #[token(":")]
    Punctuation,

    #[token("@")]
    Decorator,
}

/// Whether `c` can go on with a name.
fn is_part(c: char) -> bool {
    ID_CONTINUE.has(c) || matches!(c, '$' | '\u{200C}' | '\u{200D}')
}

/// Skip to the end of a block comment. Block comments don't nest.
fn block_comment(lex: &mut Lexer<Token>) {
    let rest = lex.remainder();
    lex.bump(rest.find("*/").map_or(rest.len(), |i| i + 2));
}

/// Skip to the closing quote. A string can't go on to the next line
/// unless a backslash comes before the line break, so one without a
/// closing quote ends with its line.
fn quoted(lex: &mut Lexer<Token>) {
    let quote = lex.slice().as_bytes().first().copied();
    let rest = lex.remainder().as_bytes();
    let mut i = 0;
    while i < rest.len() {
        match rest[i] {
            b'\\' if rest[i + 1..].starts_with(b"\r\n") => i += 3,
            b'\\' => i += 2,
            b'\n' | b'\r' => break,
            b if Some(b) == quote => {
                i += 1;
                break;
            }
            _ => i += 1,
        }
    }
    // A backslash at the very end steps one past it.
    lex.bump(i.min(rest.len()));
}

fn optional_chain(lex: &mut Lexer<Token>) {
    let rest = lex.remainder().as_bytes();
    if rest.first() == Some(&b'.') && !rest.get(1).is_some_and(u8::is_ascii_digit) {
        lex.bump(1);
    }
}

/// How a piece of a template literal ends.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TemplateEnd {
    /// With the closing backquote.
    Close,
    /// With `${`, which starts code.
    Code,
    /// At the end of the text, without either.
    Open,
}

/// Find where the piece of a template literal at the start of `rest`
/// ends, just after its closing backquote or `${`.
fn template_piece(rest: &str) -> (usize, TemplateEnd) {
    let b = rest.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            b'`' => return (i + 1, TemplateEnd::Close),
            b'$' if b.get(i + 1) == Some(&b'{') => return (i + 2, TemplateEnd::Code),
            _ => i += 1,
        }
    }
    (b.len(), TemplateEnd::Open)
}

fn is_line_end(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// Find the end of a regular expression whose body starts at the start of
/// `rest`, just after the opening `/`. It ends after its flags. A `/`
/// inside a class such as `[/]` doesn't end it. One without a closing
/// `/` ends with its line.
fn regex_len(rest: &str) -> usize {
    let mut class = false;
    let mut chars = rest.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some((j, c)) if is_line_end(c) => return j,
                None => return rest.len(),
                Some(_) => {}
            },
            c if is_line_end(c) => return i,
            '[' => class = true,
            ']' => class = false,
            '/' if !class => {
                let flags = &rest[i + 1..];
                let n = flags
                    .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
                    .unwrap_or(flags.len());
                return i + 1 + n;
            }
            _ => {}
        }
    }
    rest.len()
}

/// The pieces of a string or template literal. Anything else in one,
/// such as `\x` without two hex digits after it, is plain string.
#[derive(Logos, Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    #[regex(r"\\x[0-9a-fA-F][0-9a-fA-F]")]
    #[regex(r"\\u[0-9a-fA-F][0-9a-fA-F][0-9a-fA-F][0-9a-fA-F]")]
    #[regex(r"\\u\{[0-9a-fA-F]+\}")]
    // Old octal escapes such as `\012`, which still work outside of
    // strict mode, and `\0`.
    #[regex(r"\\[0-3][0-7]?[0-7]?")]
    #[regex(r"\\[4-7][0-7]?")]
    #[regex(r"\\\r\n")]
    // A backslash before any other character stands for that character,
    // or skips it if it ends a line.
    #[regex(r"\\[^xu0-7]")]
    Escape,
    #[regex(r"[^\\]+", allow_greedy = true)]
    Text,
}

/// The pieces of a regular expression, where a backslash escapes any
/// character.
#[derive(Logos, Debug, Clone, Copy, PartialEq, Eq)]
enum RegexPart {
    #[regex(r"\\[^\n\r\u{2028}\u{2029}]")]
    Escape,
    #[regex(r"[^\\]+", allow_greedy = true)]
    Text,
}

/// What the token before the current one says about what comes next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Prev {
    /// A statement starts. That's the case at the start of the text and
    /// after `;`, the braces of a block, the `)` after the condition of
    /// `if`, `while`, `for` or `with`, `=>`, and the keywords `else`,
    /// `do`, `try` and `finally`. In HipHop code, it's also the case
    /// after `hiphop`, the `{` of a block, and the HipHop words that a
    /// block can follow, such as `fork`.
    Statement,
    /// An expression starts, after most operators and keywords.
    Expression,
    /// After `:`, which can end a label or a case, or be part of an
    /// expression or an object literal.
    Colon,
    /// An operand ended, such as a name, a literal, `]`, or the `}` of an
    /// object literal. A `/` after one divides.
    Operand,
    /// After `.` or `?.`, where any word is the name of a property.
    Dot,
    /// After the `{` or a `,` of an object literal, where a word followed
    /// by `:` or `(` is the name of a property.
    Key,
}

/// The keyword that comes before the `(` of a condition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cond {
    /// `if`, `while` or `with`, or a HipHop word such as `every`, or the
    /// name after `emit`, `run` or `module`. A statement or a block comes
    /// after the `)`.
    Plain,
    /// `for`, where `of` is a keyword inside the parentheses.
    For,
    /// HipHop's `async`, whose block after the `)` holds JavaScript.
    Async,
}

/// What a pair of braces holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Brace {
    Object,
    /// A block of JavaScript statements, or a class body.
    Block,
    /// A block of HipHop statements.
    HipHop,
    /// The JavaScript that a HipHop `async` runs, or one of its `kill`,
    /// `suspend` and `resume` handlers. A `suspend` after one is a
    /// handler and not a HipHop statement.
    Async,
}

/// A bracket we're inside of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Frame {
    Paren(Option<Cond>),
    Bracket,
    Brace(Brace),
    /// The `${` of a template literal. The template goes on after the `}`
    /// that closes it.
    Template,
    /// The `${` in HipHop code, which holds a JavaScript expression that
    /// makes HipHop code or names a signal.
    Dollar,
}

/// A HipHop statement, from the word `hiphop` to its end, which we have
/// to guess. It ends at a `;` or `,`, at a bracket that closes around
/// it, or at a `}` that closes one of its blocks, unless a word that
/// goes on with the statement comes next, such as `par` in
/// `fork { ... } par { ... }`.
///
/// Inside its blocks, and in the statement itself, HipHop's words are
/// keywords where its statements can have them. In parentheses and in
/// blocks of JavaScript, such as the one after `pragma`, the code is
/// JavaScript, and only the signal fields such as `.now` stand out.
#[derive(Debug, Clone, Copy)]
struct Statement {
    /// How many brackets we were inside of at `hiphop`.
    depth: usize,
    /// Whether it's a `module` or an `interface`. Those end with their
    /// body, and a `,` before the body is part of the header, as in
    /// `implements A, B`.
    module: bool,
}

/// What the token before the current one says about the HipHop words
/// after it. Every token starts out with none of these.
#[derive(Debug, Default, Clone, Copy)]
struct Cues {
    /// A word names a signal, label or module, as after `emit`, `break`
    /// or `run`, even if HipHop uses it as a keyword elsewhere.
    name: bool,
    /// A `{` here opens this kind of JavaScript block, after `pragma`
    /// or `async`.
    js: Option<Brace>,
    /// A delay comes next, where `immediate` and `count` are keywords.
    delay: bool,
    /// The token before was the `}` that closed this kind of block.
    closed: Option<Brace>,
}

/// The fields that read the status and value of a HipHop signal, as in
/// `S.now`.
const SIGNAL_FIELDS: &[&str] = &["now", "pre", "nowval", "preval", "signame"];

/// The words that can go on with a HipHop statement after the `}` of
/// one of its blocks.
const GOES_ON: &[&str] = &[
    "par", "when", "every", "from", "toggle", "kill", "suspend", "resume", "else",
];

/// The word at the start of `text`, after white space.
fn next_word(text: &str) -> &str {
    let text = text.trim_start();
    let end = text
        .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
        .unwrap_or(text.len());
    &text[..end]
}

/// Words that are always keywords, except as the name of a property.
/// They're the reserved words of the standard, along with `let`,
/// `static`, `async` and `await`, which are only keywords in some places
/// but are rarely anything else.
const KEYWORDS: &[&str] = &[
    "async",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "default",
    "delete",
    "do",
    "else",
    "enum",
    "export",
    "extends",
    "finally",
    "for",
    "function",
    "if",
    "import",
    "in",
    "instanceof",
    "let",
    "new",
    "return",
    "static",
    "super",
    "switch",
    "this",
    "throw",
    "try",
    "typeof",
    "var",
    "void",
    "while",
    "with",
    "yield",
];

/// The reserved words that join two expressions. Being reserved, they
/// can't name what a TypeScript declaration declares, so `type in x`
/// tests whether `type` is in `x`.
const OPERATOR_WORDS: &[&str] = &["in", "instanceof"];

/// The text after the spaces and tabs at the start of `text`, or nothing
/// if a line ends first. TypeScript's own words are only keywords when
/// what they go with comes on the same line, as with `type` in
/// `type A = B`, so that older code that uses them as names still parses
/// the way it does in JavaScript.
fn same_line(text: &str) -> &str {
    let rest = text.trim_start_matches([' ', '\t', '\u{B}', '\u{C}', '\u{A0}', '\u{FEFF}']);
    if rest.starts_with(is_line_end) {
        ""
    } else {
        rest
    }
}

/// `text` without the white space and comments at its start.
fn skip_trivia(mut text: &str) -> &str {
    loop {
        text = text.trim_start();
        if let Some(rest) = text.strip_prefix("//") {
            text = rest.find(is_line_end).map_or("", |i| &rest[i..]);
        } else if let Some(rest) = text.strip_prefix("/*") {
            text = rest.find("*/").map_or("", |i| &rest[i + 2..]);
        } else {
            return text;
        }
    }
}

/// Whether `text` starts with something that can start a TypeScript
/// type, as after `as` in `x as T`. A union or intersection can start
/// with its operator, as in `x as\n  | A\n  | B`.
fn starts_type(text: &str) -> bool {
    text.starts_with(|c: char| {
        c.is_alphabetic() || c.is_ascii_digit() || "_$({['\"`<-|&".contains(c)
    })
}

/// The literals, and the global constants that Sublime Text colors as
/// constants too.
const CONSTANTS: &[&str] = &["true", "false", "null", "undefined", "NaN", "Infinity"];

/// Whether `text`, what follows a `void` on its line, can't follow the
/// `void` operator, so that the `void` is a type, as in `(): void {` or
/// `() => void;`.
fn ends_type(text: &str) -> bool {
    text.is_empty() || text.starts_with(|c: char| ";),|&>={]}".contains(c))
}

/// What the token before a word says about TypeScript's words.
#[derive(Debug, Clone, Copy)]
struct WordFlags {
    /// A declaration can start here (see `State::decl`).
    decl: bool,
    /// The token before was a `>` (see `State::angle`), which can end
    /// an operand in TypeScript, as in `x as Array<T> as U`.
    angle: bool,
    /// The token before was the `}` of a block, which can be the body of
    /// a class expression, as in `class extends A {} as B`.
    closed: bool,
}

/// What comes next in the name after the `@` of a decorator.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DecoratorPath {
    Name,
    Dot,
}

struct State<'a, 'o> {
    text: &'a str,
    out: &'o mut Tokens,
    /// Whether to read HipHop statements.
    hiphop: bool,
    /// Whether to read TypeScript.
    ts: bool,
    /// Whether a line ends between the token before and the current one.
    line_break: bool,
    /// Whether the token before was a `>`, `>>` or `>>>`, which in
    /// TypeScript can close type arguments, as in
    /// `class A extends B<C> { ... }`. A `{` after one opens a block, since
    /// no expression compares something with an object literal.
    angle: bool,
    /// Whether a declaration can start here even though `prev` doesn't
    /// say so: after `export`, `default` or `declare`, or after the `{`
    /// of a block.
    decl: bool,
    /// Whether the next word is the `const` of `as const`.
    as_const: bool,
    prev: Prev,
    stack: Vec<Frame>,
    /// The keyword of a condition whose `(` comes next.
    cond: Option<Cond>,
    /// Whether we're in an `import` or `export` declaration, where `as`
    /// and `from` are keywords. It ends at the module name, or at a `;`,
    /// `=` or `(`, which only come after the part with those words.
    module: bool,
    decorator: Option<DecoratorPath>,
    /// The HipHop statements we're inside of, innermost last.
    statements: Vec<Statement>,
    cues: Cues,
    /// Whether a `from` came before in a HipHop `suspend`, so that `to`
    /// is a keyword.
    from: bool,
}

impl State<'_, '_> {
    /// Color a string literal or a piece of a template.
    fn string(&mut self, start: usize, end: usize) {
        for (part, r) in Part::lexer(&self.text[start..end]).spanned() {
            let kind = match part {
                Ok(Part::Escape) => Kind::Escape,
                _ => Kind::String,
            };
            self.out.push(start + r.start..start + r.end, kind);
        }
    }

    /// Read the rest of a piece of a template literal, starting just after
    /// its backquote or the `}` before it, and color it from `start`.
    fn template(&mut self, lex: &mut Lexer<Token>, start: usize) {
        let (len, end) = template_piece(lex.remainder());
        lex.bump(len);
        let stop = lex.span().end;
        if end == TemplateEnd::Code {
            self.string(start, stop - 2);
            self.out.push(stop - 2..stop, Kind::Punctuation);
            self.stack.push(Frame::Template);
            self.prev = Prev::Expression;
        } else {
            self.string(start, stop);
            self.prev = Prev::Operand;
        }
    }

    /// Whether a `{` here starts an object literal rather than a block.
    fn object_starts(&self) -> bool {
        match self.prev {
            Prev::Statement | Prev::Operand => false,
            Prev::Expression | Prev::Dot | Prev::Key => true,
            // A label or a case comes before a block, but inside an
            // object literal or parentheses, the `:` is part of an
            // expression.
            Prev::Colon => !matches!(
                self.stack.last(),
                None | Some(Frame::Brace(Brace::Block | Brace::HipHop | Brace::Async))
            ),
        }
    }

    /// Pop the innermost bracket that `close` matches, along with any
    /// unclosed brackets inside it. A closing bracket that matches nothing
    /// changes nothing. Only a file with mismatched brackets has either,
    /// and this way the brackets around them still count for the code
    /// after them. Only a `}` can close a template's `${`.
    fn close(&mut self, close: u8) -> Option<Frame> {
        let i = self.stack.iter().rposition(|f| match f {
            Frame::Paren(_) => close == b')',
            Frame::Bracket => close == b']',
            Frame::Brace(_) | Frame::Dollar => close == b'}',
            Frame::Template => true,
        })?;
        let frame = self.stack[i];
        if frame == Frame::Template && close != b'}' {
            return None;
        }
        self.stack.truncate(i);
        while self.statements.last().is_some_and(|s| s.depth > i) {
            self.statements.pop();
        }
        Some(frame)
    }

    /// The HipHop statement whose own level we're at, outside of its
    /// blocks.
    fn statement(&mut self) -> Option<&mut Statement> {
        let depth = self.stack.len();
        self.statements.last_mut().filter(|s| s.depth == depth)
    }

    /// Whether the code here is HipHop statements rather than
    /// JavaScript.
    fn hiphop_code(&mut self) -> bool {
        self.stack.last() == Some(&Frame::Brace(Brace::HipHop)) || self.statement().is_some()
    }

    /// Sort out a word in HipHop code. It's `None` for a word that HipHop
    /// doesn't use there, which JavaScript's rules then color.
    fn hiphop_word(&mut self, word: &str, prev: Prev, cues: Cues) -> Option<Kind> {
        let start = matches!(prev, Prev::Statement | Prev::Colon);
        let after_block = cues.closed == Some(Brace::HipHop);
        let after_async = cues.closed == Some(Brace::Async);
        let header = self.statement().is_some_and(|s| s.module);
        self.prev = match word {
            "kill" | "suspend" | "resume" if after_async => {
                self.cues.js = Some(Brace::Async);
                Prev::Statement
            }
            "pragma" | "host" | "hop" if start => {
                self.cues.js = Some(Brace::Block);
                Prev::Statement
            }
            "async" if start => {
                self.cues.js = Some(Brace::Async);
                self.cond = Some(Cond::Async);
                Prev::Statement
            }
            "fork" | "loop" | "halt" | "abort" | "weakabort" | "suspend" if start => {
                self.cond = Some(Cond::Plain);
                Prev::Statement
            }
            "par" if after_block => Prev::Statement,
            "when" | "every" | "from" | "toggle" if after_block => self.delay(word),
            "await" | "every" if start => self.delay(word),
            "to" if self.from && prev == Prev::Statement => self.delay(word),
            "immediate" | "count" if cues.delay => self.delay(word),
            "emit" | "sustain" | "run" | "break" | "signal" | "in" | "out" | "inout" | "module"
            | "interface"
                if start =>
            {
                if matches!(word, "module" | "interface")
                    && let Some(s) = self.statement()
                {
                    s.module = true;
                }
                self.cues.name = true;
                self.cond = Some(Cond::Plain);
                Prev::Expression
            }
            // `combine` and `transient` come after a signal or its value,
            // and `as`, `from` and `to` rename signals in `run`.
            "combine" | "transient" | "as" | "from" | "to" if prev == Prev::Operand => {
                Prev::Expression
            }
            "implements" | "extends" | "mirror" if header => Prev::Expression,
            _ => return None,
        };
        Some(Kind::Keyword)
    }

    /// Take note of a HipHop word that a delay comes after, such as
    /// `await`, or one that's part of a delay, such as `count`.
    fn delay(&mut self, word: &str) -> Prev {
        match word {
            "from" => self.from = true,
            "to" => self.from = false,
            _ => {}
        }
        self.cues.delay = true;
        self.cond = Some(Cond::Plain);
        Prev::Expression
    }

    /// End the HipHop statement at this level after the `}` of one of its
    /// blocks, unless the text after it goes on with the statement.
    fn block_closed(&mut self, after: &str) {
        let Some(s) = self.statement() else {
            return;
        };
        if s.module || !GOES_ON.contains(&next_word(after)) {
            self.statements.pop();
        }
    }

    /// Sort out a word that only TypeScript has as a keyword. It's `None`
    /// for one that's a name here, or that JavaScript's rules color.
    /// Without a parser, we look at what comes before and after it:
    ///
    /// - `type`, `interface`, `namespace`, `module` and `global` start
    ///   declarations, so they're keywords where one can start (`decl`),
    ///   and only before what they declare, as in `type A = B`. In
    ///   `const type = 1` or `(type as T)`, `type` is a name.
    /// - Modifiers such as `readonly` and `private` are keywords before
    ///   a property name or a type, as in `private readonly x` or
    ///   `readonly string[]`, and names before anything else, as in
    ///   `{ readonly: true }`.
    /// - `as`, `satisfies` and the `is` of `x is string` come after an
    ///   operand on its line, and before a type.
    ///
    /// What follows the other words has to be on their line, as the
    /// TypeScript parser wants (see `same_line`).
    fn ts_word(&mut self, word: &str, prev: Prev, next: &str, flags: WordFlags) -> Option<Kind> {
        let after = same_line(next);
        let word_next = after.starts_with(|c: char| c.is_alphabetic() || c == '_' || c == '$');
        let name = word_next && !OPERATOR_WORDS.contains(&next_word(after));
        // A `(` right after the word calls it, or starts the parameters
        // of a method, as in `get is()` and `keyof(): T`. One after a
        // space starts a type, as in `readonly (A | B)[]`.
        let paren = after.starts_with('(') && !next.starts_with('(');
        // A new statement can also start on the line after an operand,
        // where JavaScript would insert a `;`.
        let operand = prev == Prev::Operand || flags.angle;
        let decl = flags.decl || prev == Prev::Statement || (operand && self.line_break);
        let keyword = match word {
            // The type can go on to the next line, after a comment. In
            // `import { a as b }` and the like, `as` renames, and the
            // name after it can be a reserved word.
            "as" | "satisfies" | "is" => {
                let after = skip_trivia(next);
                (operand || (flags.closed && word != "is"))
                    && (self.module || starts_type(after))
                    && !next.starts_with('(')
                    // `as` can only start a line where it renames keys in
                    // a mapped type, as in `[K in keyof T\n as U<K>]`.
                    && (!self.line_break
                        || (word == "as" && self.stack.last() == Some(&Frame::Bracket)))
            }
            // Modifiers can come before any property name, as in
            // `private #x`, `readonly in?: T` and `public "a"`.
            // `readonly` can also come before a type, as in
            // `readonly string[]` or `readonly { a: T }[]`.
            "abstract" | "accessor" | "declare" | "override" | "private" | "protected"
            | "public" | "readonly" => {
                word_next
                    || (word == "readonly" && (paren || after.starts_with('{')))
                    || after.starts_with(|c: char| "#[*'\"".contains(c) || c.is_ascii_digit())
            }
            // As in `import type { A }` and `export type * from "b"`.
            // `import type from "a"` imports the default export as `type`.
            "type" if self.module => {
                (name && next_word(after) != "from") || after.starts_with(['{', '*'])
            }
            "type" | "interface" | "namespace" => decl && name,
            // As in `declare module "a" { ... }`.
            "module" => decl && (name || after.starts_with(['\'', '"'])),
            // As in `declare global { ... }`.
            "global" => decl && after.starts_with('{'),
            // These go in types, and never in the names that `import`
            // and `export` list, as in `import { infer as i }`.
            "asserts" | "implements" | "infer" if !self.module => name,
            "keyof" if !self.module => name || paren || after.starts_with(['[', '{']),
            "unique" if !self.module => next_word(after) == "symbol",
            _ => false,
        };
        if !keyword {
            return None;
        }
        match word {
            // A declaration can come after `declare`, as in
            // `declare const x: T`.
            "declare" => self.decl = true,
            // `export type A<K extends keyof T> = ...` declares a type,
            // where `keyof` is a keyword and `as` and `from` aren't.
            "type" if decl && name => self.module = false,
            // `const` in `as const` ends an operand.
            "as" if next_word(next) == "const" => self.as_const = true,
            // `interface A` and the like start declarations, so the
            // `export` before them doesn't make `as` a keyword.
            "abstract" | "interface" | "namespace" | "module" => self.module = false,
            _ => {}
        }
        self.prev = match word {
            "global" => Prev::Statement,
            "as" if self.module => Prev::Dot,
            _ => Prev::Expression,
        };
        Some(Kind::Keyword)
    }

    fn word(&mut self, word: &str, next: &str, cues: Cues, flags: WordFlags) -> Kind {
        let prev = self.prev;
        self.prev = Prev::Operand;
        let cond = self.cond.take();
        // A signal's fields are never called, unlike `Date.now()`.
        if prev == Prev::Dot
            && !self.statements.is_empty()
            && SIGNAL_FIELDS.contains(&word)
            && !next.trim_start().starts_with('(')
        {
            return Kind::Keyword;
        }
        let property =
            prev == Prev::Dot || (prev == Prev::Key && next.trim_start().starts_with([':', '(']));
        if property || word.starts_with('#') {
            return Kind::Identifier;
        }
        if self.ts
            && let Some(kind) = self.ts_word(word, prev, next, flags)
        {
            return kind;
        }
        if self.hiphop_code() {
            if cues.name {
                // The `(` after `emit S` is like the one after `if`.
                self.cond = cond;
                return Kind::Identifier;
            }
            if let Some(kind) = self.hiphop_word(word, prev, cues) {
                return kind;
            }
        } else if self.hiphop
            && word == "hiphop"
            && !self.module
            && next
                .trim_start()
                .starts_with(|c: char| c.is_alphabetic() || matches!(c, '_' | '$' | '{'))
        {
            self.statements.push(Statement {
                depth: self.stack.len(),
                module: false,
            });
            self.prev = Prev::Statement;
            return Kind::Keyword;
        }
        if CONSTANTS.contains(&word) {
            return Kind::Constant;
        }
        let keyword = KEYWORDS.contains(&word)
            || (self.module && matches!(word, "as" | "from"))
            || (word == "of"
                && prev == Prev::Operand
                && self.stack.last() == Some(&Frame::Paren(Some(Cond::For))));
        if !keyword {
            return Kind::Identifier;
        }
        let as_const = std::mem::take(&mut self.as_const);
        self.prev = match word {
            "this" | "super" => Prev::Operand,
            "const" if as_const => Prev::Operand,
            // In `import { a as b }` and the like, the word after `as`
            // is a name, even a reserved one, as in `as default`.
            "as" => Prev::Dot,
            // `void` before something that can't follow the operator is
            // a type, as in `(): void {`, which ends an operand.
            "void" if self.ts && ends_type(same_line(next)) => Prev::Operand,
            "else" | "do" | "try" | "finally" => Prev::Statement,
            _ => Prev::Expression,
        };
        match word {
            "if" | "while" | "with" => self.cond = Some(Cond::Plain),
            "for" => self.cond = Some(Cond::For),
            "await" if cond == Some(Cond::For) => self.cond = cond,
            "import" => self.module = true,
            "export" => {
                self.module = true;
                self.decl = true;
            }
            "default" => self.decl = true,
            // These start a declaration, which has no `as` or `from`
            // in it, so `from` in `export const from = 1` is a name.
            "const" | "let" | "var" | "function" | "class" | "enum" => self.module = false,
            _ => {}
        }
        Kind::Keyword
    }
}

/// Lex JavaScript, or HipHop.js or TypeScript if `lang` is
/// `Language::HipHop` or `Language::TypeScript`.
pub fn lex(text: &str, lang: Language, out: &mut Tokens) {
    let mut lex = Token::lexer(text);
    // A `#!` line at the very start is a comment, for scripts run as
    // commands.
    if text.starts_with("#!") {
        let end = text.find(is_line_end).unwrap_or(text.len());
        out.push(0..end, Kind::Comment);
        lex.bump(end);
    }
    let mut state = State {
        text,
        out,
        hiphop: lang == Language::HipHop,
        ts: lang == Language::TypeScript,
        line_break: false,
        angle: false,
        decl: false,
        as_const: false,
        prev: Prev::Statement,
        stack: Vec::new(),
        cond: None,
        module: false,
        decorator: None,
        statements: Vec::new(),
        cues: Cues::default(),
        from: false,
    };
    // Where the last token that isn't a comment ended, after any text
    // that reading it took in, such as the rest of a template.
    let mut last_end = 0;
    let mut comment = false;
    loop {
        if !comment {
            last_end = lex.span().end;
        }
        let Some(token) = lex.next() else {
            break;
        };
        let span = lex.span();
        let slice = lex.slice();
        comment = token == Ok(Token::Comment);
        if comment {
            state.out.push(span, Kind::Comment);
            continue;
        }
        state.line_break = text[last_end..span.start].contains(is_line_end);
        let decorator = state.decorator.take();
        let cues = std::mem::take(&mut state.cues);
        let angle = std::mem::take(&mut state.angle);
        let decl = std::mem::take(&mut state.decl);
        if token != Ok(Token::Word) && token != Ok(Token::Open) {
            state.cond = None;
        }
        let kind = match token {
            Ok(Token::Word) if decorator == Some(DecoratorPath::Name) => {
                state.decorator = Some(DecoratorPath::Dot);
                state.prev = Prev::Operand;
                Kind::Attribute
            }
            Ok(Token::Dot) if decorator == Some(DecoratorPath::Dot) => {
                state.decorator = Some(DecoratorPath::Name);
                Kind::Attribute
            }
            Ok(Token::Decorator) => {
                state.decorator = Some(DecoratorPath::Name);
                state.prev = Prev::Expression;
                Kind::Attribute
            }
            // `${` in a HipHop statement. Elsewhere, `$` is a name.
            Ok(Token::Word)
                if slice == "$"
                    && text[span.end..].starts_with('{')
                    && !state.statements.is_empty() =>
            {
                lex.bump(1);
                state.out.push(span.start..span.end + 1, Kind::Punctuation);
                state.stack.push(Frame::Dollar);
                state.prev = Prev::Expression;
                continue;
            }
            Ok(Token::Word) => {
                let flags = WordFlags {
                    decl,
                    angle,
                    closed: cues.closed.is_some(),
                };
                state.word(slice, &text[span.end..], cues, flags)
            }
            Ok(Token::Str) => {
                state.string(span.start, span.end);
                state.prev = Prev::Operand;
                state.module = false;
                continue;
            }
            Ok(Token::Template) => {
                state.template(&mut lex, span.start);
                continue;
            }
            Ok(Token::Number) => {
                state.prev = Prev::Operand;
                Kind::Number
            }
            Ok(Token::Operator) if slice.starts_with('/') && state.prev != Prev::Operand => {
                let end = span.start + 1 + regex_len(&text[span.start + 1..]);
                lex.bump(end.saturating_sub(span.end));
                for (part, r) in RegexPart::lexer(&text[span.start..end]).spanned() {
                    let kind = match part {
                        Ok(RegexPart::Escape) => Kind::Escape,
                        _ => Kind::String,
                    };
                    state
                        .out
                        .push(span.start + r.start..span.start + r.end, kind);
                }
                state.prev = Prev::Operand;
                continue;
            }
            // The `!` that asserts that an operand isn't null or
            // undefined, as in `x!.y` or `x! / 2`, in TypeScript. In
            // JavaScript, a `!` can't come after an operand on its line.
            Ok(Token::Operator)
                if slice == "!" && state.ts && state.prev == Prev::Operand && !state.line_break =>
            {
                Kind::Operator
            }
            Ok(Token::Operator) => {
                state.prev = if slice == "=>" {
                    Prev::Statement
                } else {
                    Prev::Expression
                };
                state.angle = state.ts && slice.bytes().all(|b| b == b'>');
                if slice == "=" {
                    state.module = false;
                }
                Kind::Operator
            }
            // `++` and `--` come after an operand or before one, so they
            // don't change what a `/` after them means.
            Ok(Token::Step) => Kind::Operator,
            Ok(Token::Question) => {
                state.prev = if slice == "?." {
                    Prev::Dot
                } else {
                    Prev::Expression
                };
                Kind::Operator
            }
            Ok(Token::Open) => {
                let cond = state.cond.take();
                let frame = match slice {
                    "(" => {
                        state.module = false;
                        Frame::Paren(cond)
                    }
                    "[" => Frame::Bracket,
                    _ => {
                        state.from = false;
                        Frame::Brace(if let Some(js) = cues.js {
                            js
                        } else if angle {
                            Brace::Block
                        } else if state.object_starts() {
                            Brace::Object
                        } else if state.hiphop_code() {
                            Brace::HipHop
                        } else {
                            Brace::Block
                        })
                    }
                };
                state.prev = match frame {
                    Frame::Brace(Brace::Object) => Prev::Key,
                    Frame::Brace(Brace::HipHop) => Prev::Statement,
                    _ => Prev::Expression,
                };
                state.decl = matches!(
                    frame,
                    Frame::Brace(Brace::Block | Brace::HipHop | Brace::Async)
                );
                state.stack.push(frame);
                Kind::Punctuation
            }
            Ok(Token::Close) => {
                let frame = state.close(slice.as_bytes()[0]);
                if frame == Some(Frame::Template) {
                    state.out.push(span.clone(), Kind::Punctuation);
                    state.template(&mut lex, span.end);
                    continue;
                }
                state.prev = match (slice, frame) {
                    (")", Some(Frame::Paren(Some(_)))) => Prev::Statement,
                    (
                        "}",
                        Some(Frame::Brace(Brace::Block | Brace::HipHop | Brace::Async)) | None,
                    ) => Prev::Statement,
                    _ => Prev::Operand,
                };
                match frame {
                    Some(Frame::Paren(Some(Cond::Async))) => state.cues.js = Some(Brace::Async),
                    Some(Frame::Brace(b)) if b != Brace::Object => {
                        state.cues.closed = Some(b);
                        state.from = false;
                        state.block_closed(&text[span.end..]);
                    }
                    _ => {}
                }
                Kind::Punctuation
            }
            Ok(Token::Dot) => {
                state.prev = Prev::Dot;
                Kind::Punctuation
            }
            Ok(Token::Punctuation) => {
                if let Some(s) = state.statement()
                    && (slice == ";" || (slice == "," && !s.module))
                {
                    state.statements.pop();
                }
                state.prev = match slice {
                    ";" => {
                        state.module = false;
                        state.from = false;
                        Prev::Statement
                    }
                    ":" => Prev::Colon,
                    _ if state.stack.last() == Some(&Frame::Brace(Brace::Object)) => Prev::Key,
                    _ => Prev::Expression,
                };
                Kind::Punctuation
            }
            Ok(Token::Comment) | Err(()) => continue,
        };
        state.out.push(span, kind);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each token but the identifiers, as its text and kind. Tokens of
    /// the same kind with nothing between them come out as one.
    fn tokens(text: &str) -> Vec<(&str, Kind)> {
        let mut out = Tokens::default();
        lex(text, Language::JavaScript, &mut out);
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
        lex(text, Language::JavaScript, &mut out);
        out.identifiers(text)
    }

    /// The tokens of `kind` in HipHop.js.
    fn hiphop(text: &str, kind: Kind) -> Vec<&str> {
        let mut out = Tokens::default();
        lex(text, Language::HipHop, &mut out);
        out.colored(text)
            .into_iter()
            .filter(|&(_, k)| k == kind)
            .map(|(t, _)| t)
            .collect()
    }

    fn hiphop_identifiers(text: &str) -> Vec<&str> {
        let mut out = Tokens::default();
        lex(text, Language::HipHop, &mut out);
        out.identifiers(text)
    }

    /// The tokens of `kind` in TypeScript.
    fn ts(text: &str, kind: Kind) -> Vec<&str> {
        let mut out = Tokens::default();
        lex(text, Language::TypeScript, &mut out);
        out.colored(text)
            .into_iter()
            .filter(|&(_, k)| k == kind)
            .map(|(t, _)| t)
            .collect()
    }

    fn ts_identifiers(text: &str) -> Vec<&str> {
        let mut out = Tokens::default();
        lex(text, Language::TypeScript, &mut out);
        out.identifiers(text)
    }

    #[test]
    fn lexes_a_function() {
        use Kind::*;
        assert_eq!(
            tokens("export async function f(x = 1) { return await g?.(x, null); }"),
            [
                ("export", Keyword),
                ("async", Keyword),
                ("function", Keyword),
                ("(", Punctuation),
                ("=", Operator),
                ("1", Number),
                (")", Punctuation),
                ("{", Punctuation),
                ("return", Keyword),
                ("await", Keyword),
                ("?.", Operator),
                ("(", Punctuation),
                (",", Punctuation),
                ("null", Constant),
                (");", Punctuation),
                ("}", Punctuation),
            ]
        );
    }

    #[test]
    fn comments() {
        assert_eq!(
            tokens("/* a /* b */ c; /* d"),
            [
                ("/* a /* b */", Kind::Comment),
                (";", Kind::Punctuation),
                ("/* d", Kind::Comment),
            ]
        );
        assert_eq!(
            tokens("x // y \"z\n/** doc */ w"),
            [("// y \"z", Kind::Comment), ("/** doc */", Kind::Comment)]
        );
        // A carriage return ends a line too.
        assert_eq!(
            tokens("// a\r'b'"),
            [("// a", Kind::Comment), ("'b'", Kind::String)]
        );
        assert_eq!(
            tokens("#!/usr/bin/env node\nx"),
            [("#!/usr/bin/env node", Kind::Comment)]
        );
        assert_eq!(kinds_of("x\n#!y", Kind::Comment), [] as [&str; 0]);
    }

    #[test]
    fn strings_and_escapes() {
        assert_eq!(
            tokens(r#"'a\n\'b' "\x7f\u00e9\u{1F600}\q" '\012\8' '\xz'"#),
            [
                ("'a", Kind::String),
                ("\\n\\'", Kind::Escape),
                ("b'", Kind::String),
                ("\"", Kind::String),
                ("\\x7f\\u00e9\\u{1F600}\\q", Kind::Escape),
                ("\"", Kind::String),
                ("'", Kind::String),
                ("\\012\\8", Kind::Escape),
                ("'", Kind::String),
                ("'\\xz'", Kind::String),
            ]
        );
        // A string ends with its line, unless a backslash comes before
        // the line break.
        assert_eq!(
            tokens("'open\nx 'a\\\r\nb' \"c\\\nd"),
            [
                ("'open", Kind::String),
                ("'a", Kind::String),
                ("\\\r\n", Kind::Escape),
                ("b'", Kind::String),
                ("\"c", Kind::String),
                ("\\\n", Kind::Escape),
                ("d", Kind::String),
            ]
        );
        assert_eq!(tokens("'\\"), [("'\\", Kind::String)]);
        assert_eq!(tokens("'\\é"), [("'", Kind::String), ("\\é", Kind::Escape)]);
    }

    #[test]
    fn templates() {
        use Kind::*;
        assert_eq!(
            tokens("`a\\n${x + `b${{c: 1}}`}d\\${e}` / 2"),
            [
                ("`a", String),
                ("\\n", Escape),
                ("${", Punctuation),
                ("+", Operator),
                ("`b", String),
                ("${{", Punctuation),
                (":", Punctuation),
                ("1", Number),
                ("}}", Punctuation),
                ("`", String),
                ("}", Punctuation),
                ("d", String),
                ("\\$", Escape),
                ("{e}`", String),
                ("/", Operator),
                ("2", Number),
            ]
        );
        assert_eq!(
            tokens("`multi\nline` x `open"),
            [("`multi\nline`", String), ("`open", String)]
        );
        // A `)` or `]` doesn't close the code in a template.
        assert_eq!(
            tokens("`${a)]}b`"),
            [
                ("`", String),
                ("${", Punctuation),
                (")]}", Punctuation),
                ("b`", String)
            ]
        );
        // A `}` that matches nothing isn't the end of the code in a
        // template, so the backquote after it starts a new one.
        assert_eq!(tokens("a}`b`"), [("}", Punctuation), ("`b`", String)]);
    }

    #[test]
    fn regular_expressions() {
        assert_eq!(
            tokens(r"x = /a\/[/\]]+/gi.test(y)"),
            [
                ("=", Kind::Operator),
                ("/a", Kind::String),
                (r"\/", Kind::Escape),
                ("[/", Kind::String),
                (r"\]", Kind::Escape),
                ("]+/gi", Kind::String),
                (".", Kind::Punctuation),
                ("(", Kind::Punctuation),
                (")", Kind::Punctuation),
            ]
        );
        // One without its closing `/` ends with its line.
        assert_eq!(
            tokens("f(/a\n/ 2)"),
            [
                ("(", Kind::Punctuation),
                ("/a", Kind::String),
                ("/", Kind::Operator),
                ("2", Kind::Number),
                (")", Kind::Punctuation),
            ]
        );
        assert_eq!(kinds_of("/=a/", Kind::String), ["/=a/"]);
    }

    /// Whether a `/` divides or starts a regular expression.
    #[test]
    fn slashes() {
        let regex = |text| {
            kinds_of(text, Kind::String)
                .iter()
                .any(|s| s.starts_with('/'))
        };
        for text in [
            "/a/",
            "x = /a/",
            "f(/a/)",
            "[/a/]",
            "return /a/",
            "typeof /a/",
            "x => /a/",
            "if (x) /a/.test(y)",
            "while (x) /a/",
            "for (;;) /a/",
            "a ? /b/ : /c/",
            "{} /a/",
            "if (x) {} /a/",
            "function f() {} /a/",
            "x;\n/a/",
            "!/a/",
            "case /a/:",
            "`${/a/}`",
            "x = ++/a/.lastIndex",
        ] {
            assert!(regex(text), "{text}");
        }
        for text in [
            "a / b /",
            "a /= b /",
            "1 / 2 /",
            "f(x) / 2 /",
            "a[0] / 2 /",
            "this / 2 /",
            "x.return / 2 /",
            "x.if / 2 /",
            "`a` / 2 /",
            "`${a}` / 2 /",
            "x = {} / 2 /",
            "x = {a: {}} / 2 /",
            "f({}) / 2 /",
            "i++ / 2 /",
            "true / 2 /",
            "#x / 2 /",
            "x = class {} / 2 /",
        ] {
            assert!(!regex(text), "{text}");
        }
        assert_eq!(kinds_of("/a/ / 2 /", Kind::String), ["/a/"]);
    }

    #[test]
    fn numbers() {
        assert_eq!(
            kinds_of(
                "0x1F 0o17 0B1010 1_000 1.5 .5 2e10 3.0E-5 10n 0xffn 017 08.5 1..toString() a?.5:1",
                Kind::Number
            ),
            [
                "0x1F", "0o17", "0B1010", "1_000", "1.5", ".5", "2e10", "3.0E-5", "10n", "0xffn",
                "017", "08.5", "1.", ".5", "1"
            ]
        );
        assert_eq!(kinds_of("a?.b", Kind::Operator), ["?."]);
        assert_eq!(kinds_of("[...a]", Kind::Operator), ["..."]);
    }

    #[test]
    fn keywords_and_names() {
        assert_eq!(
            tokens("this super true undefined NaN let yield foo $ _x"),
            [
                ("this", Kind::Keyword),
                ("super", Kind::Keyword),
                ("true", Kind::Constant),
                ("undefined", Kind::Constant),
                ("NaN", Kind::Constant),
                ("let", Kind::Keyword),
                ("yield", Kind::Keyword),
            ]
        );
        assert_eq!(
            identifiers("x.default; p?.delete(); a.if.new #b c.#d $e é_ifé"),
            [
                "x", "default", "p", "delete", "a", "if", "new", "#b", "c", "#d", "$e", "é_ifé"
            ]
        );
        // Keywords can be the names of properties in an object literal,
        // but not values.
        assert_eq!(
            identifiers("x = {default: a, if: b ? true : c, new() {}}"),
            ["x", "default", "a", "if", "b", "c", "new"]
        );
        assert_eq!(kinds_of("x = {a: this}", Kind::Keyword), ["this"]);
        assert_eq!(kinds_of("({ default: x })", Kind::Keyword), [] as [&str; 0]);
        assert_eq!(
            kinds_of("switch (x) { default: x }", Kind::Keyword),
            ["switch", "default"]
        );
    }

    #[test]
    fn contextual_keywords() {
        assert_eq!(
            kinds_of(
                "import x, * as y from 'z'; export { a as b } from \"c\"; as(from)",
                Kind::Keyword
            ),
            ["import", "as", "from", "export", "as", "from"]
        );
        assert_eq!(
            kinds_of("import('a').then(from)", Kind::Keyword),
            ["import"]
        );
        assert_eq!(
            kinds_of("for (const x of of(xs)) of(x)", Kind::Keyword),
            ["for", "const", "of"]
        );
        assert_eq!(
            kinds_of("for await (x of y) {}", Kind::Keyword),
            ["for", "await", "of"]
        );
    }

    #[test]
    fn decorators() {
        assert_eq!(
            kinds_of("@a.b(c) @d class E { @f.#g x; @h y; }", Kind::Attribute),
            ["@a.b", "@d", "@f.#g", "@h"]
        );
    }

    /// Every name that isn't a keyword is an identifier, one token each.
    #[test]
    fn marks_plain_identifiers() {
        assert_eq!(
            identifiers(
                "class A extends B { #x = 1; get y() { return this.#x + Math.max(z, w); } }"
            ),
            ["A", "B", "#x", "get", "y", "#x", "Math", "max", "z", "w"]
        );
    }

    #[test]
    fn typescript_declarations() {
        let text = "interface A<T> extends B { readonly x?: T; f(): void }
            type C = keyof A<string> | unique symbol;
            declare module \"m\" { export type { D } from \"d\"; }
            declare global { namespace N { let x: infer U; } }
            abstract class E<T> implements A<T> {
                private constructor(public readonly y: number) { super(); }
                protected abstract g(): this is E<T>;
                declare #z: string;
            }";
        assert_eq!(
            ts(text, Kind::Keyword),
            [
                "interface",
                "extends",
                "readonly",
                "void",
                "type",
                "keyof",
                "unique",
                "declare",
                "module",
                "export",
                "type",
                "from",
                "declare",
                "global",
                "namespace",
                "let",
                "infer",
                "abstract",
                "class",
                "implements",
                "private",
                "public",
                "readonly",
                "super",
                "protected",
                "abstract",
                "this",
                "is",
                "declare"
            ]
        );
        assert_eq!(
            ts_identifiers(text),
            [
                "A",
                "T",
                "B",
                "x",
                "T",
                "f",
                "C",
                "A",
                "string",
                "symbol",
                "D",
                "N",
                "x",
                "U",
                "E",
                "T",
                "A",
                "T",
                "constructor",
                "y",
                "number",
                "g",
                "E",
                "T",
                "#z",
                "string"
            ]
        );
        // JavaScript has none of TypeScript's words.
        assert_eq!(
            kinds_of("type C = keyof A; declare module \"m\" {}", Kind::Keyword),
            [] as [&str; 0]
        );
    }

    /// TypeScript's own words are names unless what they go with comes
    /// after them on the same line.
    #[test]
    fn typescript_words_as_names() {
        assert_eq!(
            ts(
                "node.type; let type = 1; f(type); type in x; ({ readonly: true, type });
                module.exports = declare(global); keyof; x
                as(y); type
                A = 1; declare
                const z = 1; private\nx; import type from 'a'; is(x)",
                Kind::Keyword
            ),
            ["let", "in", "const", "import", "from"]
        );
        assert_eq!(
            ts(
                "import type { A } from 'a'; import { type B, type } from 'b'; \
                 export type * from 'c'; x as const; f() satisfies T; (x): x is T => 1; \
                 let y: readonly (A | B)[]; let z: keyof (A | B)",
                Kind::Keyword
            ),
            [
                "import",
                "type",
                "from",
                "import",
                "type",
                "from",
                "export",
                "type",
                "from",
                "as",
                "const",
                "satisfies",
                "is",
                "let",
                "readonly",
                "let",
                "keyof"
            ]
        );
        // Methods and properties can have their names.
        assert_eq!(
            ts(
                "class A { get is() {} keyof(): T; readonly is?: T; as = 1; f(x) { x.as(); } }",
                Kind::Keyword
            ),
            ["class", "readonly"]
        );
        // So can declarations that `export` comes before.
        assert_eq!(
            ts("export const as = 1, from = 2", Kind::Keyword),
            ["export", "const"]
        );
        assert_eq!(
            kinds_of("export let from; export { a as b }", Kind::Keyword),
            ["export", "let", "export", "as"]
        );
        // The word after `as` in an `import` or `export` is a name, even a
        // reserved one.
        assert_eq!(
            ts_identifiers("export { a as instanceof, b as default, c as type }"),
            ["a", "instanceof", "b", "default", "c", "type"]
        );
    }

    /// `type`, `interface`, `namespace`, `module` and `global` are
    /// keywords only where a declaration can start.
    #[test]
    fn typescript_declarations_start_statements() {
        assert_eq!(
            ts(
                "for (const type of xs) f(type as T); const namespace = 1; if (global) {}",
                Kind::Keyword
            ),
            ["for", "const", "of", "as", "const", "if"]
        );
        // A declaration can start on the line after an operand, a `>` or
        // a `void`, where JavaScript inserts a `;`, after `export`,
        // `declare` and `default`, and at the start of a block.
        assert_eq!(
            ts(
                "type A = B<C>\ntype D = () => void\ninterface E {}\nx\ntype F = 1
                export default interface G {} declare namespace H { type I = 1 }",
                Kind::Keyword
            ),
            [
                "type",
                "type",
                "void",
                "interface",
                "type",
                "export",
                "default",
                "interface",
                "declare",
                "namespace",
                "type"
            ]
        );
    }

    /// `as`, `satisfies` and `is` come after an operand on its line, and
    /// before a type.
    #[test]
    fn typescript_as() {
        assert_eq!(
            ts(
                "x as\n  | A\n  | B; y as // c\n  T; z = {} as const satisfies T; \
                 a = class extends B {} as C; d = e as <F>() => F",
                Kind::Keyword
            ),
            [
                "as",
                "as",
                "as",
                "const",
                "satisfies",
                "class",
                "extends",
                "as",
                "as"
            ]
        );
        // `as` can start a line in a mapped type, but nowhere else.
        assert_eq!(
            ts(
                "type A = { [K in keyof T\n  as U<K>]: 1 }; f(x\n  as(y))",
                Kind::Keyword
            ),
            ["type", "in", "keyof", "as"]
        );
    }

    /// TypeScript's tokens that change what a `/` or `{` after them means.
    #[test]
    fn typescript_slashes_and_braces() {
        let regex = |text| ts(text, Kind::String).iter().any(|s| s.starts_with('/'));
        // `!` after an operand asserts that it's not null.
        assert!(!regex("x! / 2 /"));
        assert!(!regex("a[0]! / 2 /"));
        assert!(regex("x\n!/a/.test(y)"));
        assert!(regex("!/a/.test(y)"));
        // A `{` after the `>` of type arguments opens a block, so a `/`
        // after its `}` starts a regular expression.
        assert!(regex("function f(): Promise<void> {}\n/a/.test(y)"));
        assert!(regex("class A extends B<C<D>> {}\n/a/.test(y)"));
        // So does one after `void` as a type.
        assert!(regex("function f(): void {}\n/a/.test(y)"));
        assert!(regex("void /a/.test(y)"));
        assert!(!regex("x = {} / 2 /"));
    }

    #[test]
    fn lexes_a_hiphop_module() {
        let text = "const prg = hiphop module() {
            in A; in B; in R; out O = 0;
            do {
                fork { await (A.now); } par { await immediate(B.now); }
                emit O(O.preval + 1);
            } every (R.now)
        }";
        assert_eq!(
            hiphop(text, Kind::Keyword),
            [
                "const",
                "hiphop",
                "module",
                "in",
                "in",
                "in",
                "out",
                "do",
                "fork",
                "await",
                "now",
                "par",
                "await",
                "immediate",
                "now",
                "emit",
                "preval",
                "every",
                "now"
            ]
        );
        assert_eq!(
            hiphop_identifiers(text),
            ["prg", "A", "B", "R", "O", "A", "B", "O", "O", "R"]
        );
        // Plain JavaScript has none of HipHop's keywords.
        assert_eq!(
            kinds_of(text, Kind::Keyword),
            ["const", "in", "in", "in", "do", "await", "await"]
        );
    }

    /// HipHop's words are keywords only in HipHop statements, and only
    /// where the statements can have them.
    #[test]
    fn hiphop_words_in_javascript() {
        assert_eq!(
            hiphop(
                "loop(); emit(x); const m = hiphop module() { loop { yield; } }\nrun(m); fork {}",
                Kind::Keyword
            ),
            ["const", "hiphop", "module", "loop", "yield"]
        );
        // `hiphop` starts a statement only before a word or a `{`.
        assert_eq!(
            hiphop(
                "hiphop.x; hiphop(loop); import hiphop from 'h'",
                Kind::Keyword
            ),
            ["import", "from"]
        );
        // Words after `emit`, `break` and the like name signals and
        // labels.
        assert_eq!(
            hiphop_identifiers(
                "hiphop module() { in suspend; out loop; emit loop(); L: fork { break L; } }"
            ),
            ["suspend", "loop", "loop", "L", "L"]
        );
        // In expressions, words are JavaScript.
        assert_eq!(
            hiphop_identifiers("hiphop { await (suspend.now); let count = every; }"),
            ["suspend", "count", "every"]
        );
    }

    #[test]
    fn hiphop_javascript_blocks() {
        let text = "hiphop module() {
            pragma { loop(); }
            async (S) { emit(1); } kill { fork(); } suspend { par(); } resume { x(); }
            yield;
            suspend { emit A(); } when (A.now)
        }";
        assert_eq!(
            hiphop(text, Kind::Keyword),
            [
                "hiphop", "module", "pragma", "async", "kill", "suspend", "resume", "yield",
                "suspend", "emit", "when", "now"
            ]
        );
        assert_eq!(
            hiphop_identifiers(text),
            ["loop", "S", "emit", "fork", "par", "x", "A", "A"]
        );
    }

    #[test]
    fn hiphop_signal_fields() {
        // A signal's fields are keywords anywhere in a HipHop statement,
        // but a call such as `Date.now()` is JavaScript.
        assert_eq!(
            hiphop(
                "x.now; hiphop { emit O(S.nowval + Date.now()); pragma { f(this[s].pre); } }",
                Kind::Keyword
            ),
            ["hiphop", "emit", "nowval", "pragma", "this", "pre"]
        );
    }

    #[test]
    fn hiphop_delays() {
        assert_eq!(
            hiphop(
                "hiphop { await count(3, I.now); every immediate count(2, I.now) {} \
                 abort { halt; } when immediate(S.now); \
                 suspend {} from immediate(S.now) to (T.now) emit U(); count(1); }",
                Kind::Keyword
            ),
            [
                "hiphop",
                "await",
                "count",
                "now",
                "every",
                "immediate",
                "count",
                "now",
                "abort",
                "halt",
                "when",
                "immediate",
                "now",
                "suspend",
                "from",
                "immediate",
                "now",
                "to",
                "now",
                "emit"
            ]
        );
    }

    #[test]
    fn hiphop_declarations() {
        let text = "hiphop module M(a, b = 1) implements I, mirror J {
            out O combine (x, y) => x + y, P = 0 transient;
            run N(a) { a as b, c from d, * };
        }
        implements, mirror, combine";
        assert_eq!(
            hiphop(text, Kind::Keyword),
            [
                "hiphop",
                "module",
                "implements",
                "mirror",
                "out",
                "combine",
                "transient",
                "run",
                "as",
                "from"
            ]
        );
        assert_eq!(
            hiphop(
                "hiphop interface I extends J, K { inout S; }",
                Kind::Keyword
            ),
            ["hiphop", "interface", "extends", "inout"]
        );
    }

    #[test]
    fn hiphop_dollar() {
        use Kind::*;
        assert_eq!(
            hiphop(
                "hiphop { fork ${bs.map(b => hiphop { emit ${b}(); })} emit O(${5}); } x = ${a}",
                Punctuation
            ),
            [
                "{", "${", ".", "(", "{", "${", "}();", "})}", "(${", "});", "}", "{", "}"
            ]
        );
        assert_eq!(
            hiphop(
                "hiphop { fork ${bs.map(b => hiphop { emit ${b}(); })} }",
                Keyword
            ),
            ["hiphop", "fork", "hiphop", "emit"]
        );
    }

    /// Where a HipHop statement ends.
    #[test]
    fn hiphop_statements_end() {
        for text in [
            "x = hiphop emit A(), loop",
            "hiphop emit A(); loop",
            "f(hiphop emit A()) loop",
            "hiphop do {} every (R.now); loop",
            "const m = hiphop module() {}\nloop",
            "hiphop fork {} par {}\nloop",
            "hiphop async () {} kill {}\nloop",
            "x ? hiphop { emit A(); } : hiphop {}; loop",
        ] {
            assert_eq!(hiphop_identifiers(text).last(), Some(&"loop"), "{text}");
        }
        assert_eq!(
            hiphop("hiphop fork {} par {} par { loop {} }", Kind::Keyword),
            ["hiphop", "fork", "par", "par", "loop"]
        );
    }
}
