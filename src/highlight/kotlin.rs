//! A lexer for Kotlin.
//!
//! It follows the Kotlin compiler's lexer, `Kotlin.flex`, to find where
//! comments, strings, numbers and the other tokens start and end. That
//! lexer keeps a stack of states for strings and the templates in them,
//! so `"a ${f("b${c}")} d"` nests, and so does `Lexer` here.
//!
//! Most of Kotlin's keywords are soft: words such as `data`, `get`, `by`
//! and `constructor` are names to the lexer, and the parser turns them
//! into keywords where it reads them as such. It does that as it goes,
//! and the change stays even when the parser backs up and tries another
//! way, until some later step turns the word back into a name. That is
//! hard to guess from the tokens around a word, so `Parser` follows the
//! compiler's parser, `KotlinParsing` and `KotlinExpressionParsing`,
//! step by step, without building a tree. It records which words end up
//! as keywords, and which names belong to annotations and labels.
//! `dev/reference/kotlin` checks both against the compiler.

use logos::Logos;

use super::{Kind, Tokens};

// ---------------------------------------------------------------------
// Tokens
// ---------------------------------------------------------------------

/// The words that the lexer always reads as keywords.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kw {
    As,
    Break,
    Class,
    Continue,
    Do,
    Else,
    False,
    For,
    Fun,
    If,
    In,
    Interface,
    Is,
    Null,
    Object,
    Package,
    Return,
    Super,
    This,
    Throw,
    True,
    Try,
    Typealias,
    Typeof,
    Val,
    Var,
    When,
    While,
}

fn hard_keyword(w: &str) -> Option<Kw> {
    Some(match w {
        "as" => Kw::As,
        "break" => Kw::Break,
        "class" => Kw::Class,
        "continue" => Kw::Continue,
        "do" => Kw::Do,
        "else" => Kw::Else,
        "false" => Kw::False,
        "for" => Kw::For,
        "fun" => Kw::Fun,
        "if" => Kw::If,
        "in" => Kw::In,
        "interface" => Kw::Interface,
        "is" => Kw::Is,
        "null" => Kw::Null,
        "object" => Kw::Object,
        "package" => Kw::Package,
        "return" => Kw::Return,
        "super" => Kw::Super,
        "this" => Kw::This,
        "throw" => Kw::Throw,
        "true" => Kw::True,
        "try" => Kw::Try,
        "typealias" => Kw::Typealias,
        "typeof" => Kw::Typeof,
        "val" => Kw::Val,
        "var" => Kw::Var,
        "when" => Kw::When,
        "while" => Kw::While,
        _ => return None,
    })
}

/// The hard keyword whose `KtToken` has the name `w`.
fn keyword_text(w: &str) -> Option<Ty> {
    match w {
        "AS_SAFE" => Some(Ty::AsSafe),
        "NOT_IN" => Some(Ty::NotIn),
        "NOT_IS" => Some(Ty::NotIs),
        _ => hard_keyword(w).map(Ty::Kw),
    }
}

/// The soft keywords, `KtTokens.SOFT_KEYWORDS`. The lexer reads them as
/// names, and the parser turns them into keywords.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Soft {
    Abstract,
    Actual,
    All,
    Annotation,
    By,
    Catch,
    Companion,
    Const,
    Constructor,
    Context,
    Contract,
    Crossinline,
    Data,
    Delegate,
    Dynamic,
    Enum,
    Expect,
    External,
    Field,
    File,
    Final,
    Finally,
    Get,
    Import,
    Infix,
    Init,
    Inline,
    Inner,
    Internal,
    Lateinit,
    Noinline,
    Open,
    Operator,
    Out,
    Override,
    Param,
    Private,
    Property,
    Protected,
    Public,
    Receiver,
    Reified,
    Sealed,
    Set,
    Setparam,
    Suspend,
    Tailrec,
    Value,
    Vararg,
    Where,
}

fn soft_keyword(w: &str) -> Option<Soft> {
    use Soft::*;
    Some(match w {
        "abstract" => Abstract,
        "actual" => Actual,
        "all" => All,
        "annotation" => Annotation,
        "by" => By,
        "catch" => Catch,
        "companion" => Companion,
        "const" => Const,
        "constructor" => Constructor,
        "context" => Context,
        "contract" => Contract,
        "crossinline" => Crossinline,
        "data" => Data,
        "delegate" => Delegate,
        "dynamic" => Dynamic,
        "enum" => Enum,
        "expect" => Expect,
        "external" => External,
        "field" => Field,
        "file" => File,
        "final" => Final,
        "finally" => Finally,
        "get" => Get,
        "import" => Import,
        "infix" => Infix,
        "init" => Init,
        "inline" => Inline,
        "inner" => Inner,
        "internal" => Internal,
        "lateinit" => Lateinit,
        "noinline" => Noinline,
        "open" => Open,
        "operator" => Operator,
        "out" => Out,
        "override" => Override,
        "param" => Param,
        "private" => Private,
        "property" => Property,
        "protected" => Protected,
        "public" => Public,
        "receiver" => Receiver,
        "reified" => Reified,
        "sealed" => Sealed,
        "set" => Set,
        "setparam" => Setparam,
        "suspend" => Suspend,
        "tailrec" => Tailrec,
        "value" => Value,
        "vararg" => Vararg,
        "where" => Where,
        _ => return None,
    })
}

/// A token's type, as `KtTokens` names them. The parser changes the type
/// of a name to `Soft` where it reads it as a keyword, and back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ty {
    /// White space, which `newline_before` looks into.
    Space,
    /// A comment of any kind, including the `#!` line.
    Comment,
    Ident,
    /// `$` and a name, which old versions of Kotlin used for backing
    /// fields.
    FieldIdent,
    Kw(Kw),
    Soft(Soft),
    Int,
    Float,
    Char,
    /// The `$`s before a string, as in `$$"..."`.
    InterpPrefix,
    OpenQuote,
    ClosingQuote,
    StrPart,
    Escape,
    /// The `$` that starts a name in a string.
    ShortStart,
    /// The `${` that starts an expression in a string.
    LongStart,
    /// The `}` that ends it.
    LongEnd,
    /// The end of a line that ends a string, as an empty token.
    Dangling,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    LPar,
    RPar,
    Dot,
    PlusPlus,
    MinusMinus,
    Mul,
    Plus,
    Minus,
    Excl,
    Div,
    Perc,
    Lt,
    Gt,
    LtEq,
    GtEq,
    EqEqEq,
    Arrow,
    DoubleArrow,
    ExclEqEqEq,
    EqEq,
    ExclEq,
    AndAnd,
    And,
    OrOr,
    Quest,
    ColonColon,
    Colon,
    Semi,
    DoubleSemi,
    Range,
    RangeUntil,
    Eq,
    MultEq,
    DivEq,
    PercEq,
    PlusEq,
    MinusEq,
    NotIn,
    NotIs,
    AsSafe,
    Hash,
    At,
    Comma,
    /// `...`.
    Reserved,
    /// `?.`, `?:` and `!!`, which the parser joins from two tokens.
    SafeAccess,
    Elvis,
    ExclExcl,
    /// A character that no token takes.
    Bad,
    /// No token, past the end.
    Eof,
}

#[derive(Debug, Clone, Copy)]
struct Tok {
    start: usize,
    end: usize,
    ty: Ty,
}

#[derive(Logos)]
enum Ident {
    // `[:letter:]` and `[:digit:]` of JFlex are the Unicode categories L
    // and Nd.
    #[regex(r"[\p{L}_][\p{L}_\p{Nd}]*")]
    Word,
    #[regex(r"\p{Nd}")]
    Digit,
}

/// The length of the name at the start of `s`, or 0.
fn word_len(s: &str) -> usize {
    let mut lex = Ident::lexer(s);
    match lex.next() {
        Some(Ok(Ident::Word)) => lex.span().end,
        _ => 0,
    }
}

/// Whether `s` starts with a character that can go on with a name.
fn ident_part_at(s: &str) -> bool {
    let mut lex = Ident::lexer(s);
    lex.next().is_some_and(|t| t.is_ok())
}

/// What the lexer is inside of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Code. `template` is set inside `${`, with the number of `{`s in
    /// it that are still open.
    Code { template: bool, braces: usize },
    /// The text of a string. `req` is the number of `$`s that start a
    /// template in it, which is more than one after `$$"`.
    Str { raw: bool, req: usize },
    /// After the `$` of a name in a string.
    Short,
}

struct Lexer<'a> {
    text: &'a str,
    b: &'a [u8],
    toks: Vec<Tok>,
    stack: Vec<Mode>,
}

impl<'a> Lexer<'a> {
    fn push(&mut self, start: usize, end: usize, ty: Ty) {
        self.toks.push(Tok { start, end, ty });
    }

    fn at(&self, i: usize) -> Option<u8> {
        self.b.get(i).copied()
    }

    fn starts(&self, i: usize, s: &str) -> bool {
        self.b.get(i..).is_some_and(|r| r.starts_with(s.as_bytes()))
    }

    fn char_len(&self, i: usize) -> usize {
        self.text[i..].chars().next().map_or(1, char::len_utf8)
    }

    fn run(mut self) -> Vec<Tok> {
        let mut i = 0;
        while i < self.b.len() {
            let mode = self.stack.last().copied().unwrap_or(Mode::Code {
                template: false,
                braces: 0,
            });
            i = match mode {
                Mode::Code { template, braces } => self.code(i, template, braces),
                Mode::Str { raw, req } => self.string(i, raw, req),
                Mode::Short => self.short(i),
            };
        }
        self.toks
    }

    fn set_top(&mut self, mode: Mode) {
        if let Some(top) = self.stack.last_mut() {
            *top = mode;
        }
    }

    /// The length of the name at `i`, either plain or in backquotes,
    /// which can't hold a line break.
    fn ident_len(&self, i: usize) -> usize {
        if self.at(i) == Some(b'`') {
            let mut j = i + 1;
            while let Some(c) = self.at(j) {
                match c {
                    b'`' if j > i + 1 => return j + 1 - i,
                    b'`' | b'\n' | b'\r' => return 0,
                    _ => j += 1,
                }
            }
            return 0;
        }
        word_len(&self.text[i..])
    }

    /// Lex one token of code at `i`, and return where the next one
    /// starts.
    fn code(&mut self, i: usize, template: bool, braces: usize) -> usize {
        let b = self.b;
        let c = b[i];
        let next = self.at(i + 1);
        let one = |l: &mut Self, ty| {
            l.push(i, i + 1, ty);
            i + 1
        };
        let two = |l: &mut Self, ty| {
            l.push(i, i + 2, ty);
            i + 2
        };
        let three = |l: &mut Self, ty| {
            l.push(i, i + 3, ty);
            i + 3
        };
        match c {
            b' ' | b'\t' | b'\n' | b'\r' | 0x0C => {
                let mut j = i + 1;
                while matches!(self.at(j), Some(b' ' | b'\t' | b'\n' | b'\r' | 0x0C)) {
                    j += 1;
                }
                self.push(i, j, Ty::Space);
                j
            }
            b'/' if next == Some(b'/') => {
                let rest = &b[i..];
                let end = i + rest
                    .iter()
                    .position(|&c| c == b'\n' || c == b'\r')
                    .unwrap_or(rest.len());
                self.push(i, end, Ty::Comment);
                end
            }
            b'/' if next == Some(b'*') => {
                let end = self.block_comment(i);
                self.push(i, end, Ty::Comment);
                end
            }
            // A `#!` line at the very start is a comment. The lexer checks
            // that it starts there with `zzCurrentPos`, which JFlex moves
            // to the end of the text when the line runs on to it, so a
            // `#!` line without a line break after it is `#` and more.
            b'#' if i == 0 && next == Some(b'!') && b.iter().any(|&c| c == b'\n' || c == b'\r') => {
                let end = b
                    .iter()
                    .position(|&c| c == b'\n' || c == b'\r')
                    .unwrap_or(b.len());
                self.push(i, end, Ty::Comment);
                end
            }
            b'"' | b'$'
                if self.at(i + b[i..].iter().take_while(|&&c| c == b'$').count()) == Some(b'"') =>
            {
                let n = b[i..].iter().take_while(|&&c| c == b'$').count();
                let q = i + n;
                if n > 0 {
                    self.push(i, q, Ty::InterpPrefix);
                }
                let req = n.max(1);
                if self.starts(q, "\"\"\"") {
                    self.push(q, q + 3, Ty::OpenQuote);
                    self.stack.push(Mode::Str { raw: true, req });
                    q + 3
                } else {
                    self.push(q, q + 1, Ty::OpenQuote);
                    self.stack.push(Mode::Str { raw: false, req });
                    q + 1
                }
            }
            b'$' => {
                let n = self.ident_len(i + 1);
                if n > 0 {
                    self.push(i, i + 1 + n, Ty::FieldIdent);
                    i + 1 + n
                } else {
                    one(self, Ty::Bad)
                }
            }
            b'0'..=b'9' => self.number(i),
            b'.' if next.is_some_and(|c| c.is_ascii_digit()) => self.number(i),
            b'.' if self.starts(i, "...") => three(self, Ty::Reserved),
            b'.' if self.starts(i, "..<") => three(self, Ty::RangeUntil),
            b'.' if next == Some(b'.') => two(self, Ty::Range),
            b'.' => one(self, Ty::Dot),
            b'\'' => {
                let end = self.char_literal(i);
                self.push(i, end, Ty::Char);
                end
            }
            b'`' => {
                let n = self.ident_len(i);
                if n > 0 {
                    self.push(i, i + n, Ty::Ident);
                    i + n
                } else {
                    // A backquote without its pair. The lexer goes into a
                    // state of its own, which reads code like the
                    // initial state and never ends, so a `}` after it
                    // doesn't end a template any more.
                    self.stack.push(Mode::Code {
                        template: false,
                        braces: 0,
                    });
                    one(self, Ty::Bad)
                }
            }
            b'{' => {
                if template {
                    self.set_top(Mode::Code {
                        template,
                        braces: braces + 1,
                    });
                }
                one(self, Ty::LBrace)
            }
            b'}' if template && braces == 0 => {
                self.stack.pop();
                one(self, Ty::LongEnd)
            }
            b'}' => {
                if template {
                    self.set_top(Mode::Code {
                        template,
                        braces: braces - 1,
                    });
                }
                one(self, Ty::RBrace)
            }
            b'!' => {
                if self.starts(i, "!in") || self.starts(i, "!is") {
                    if ident_part_at(&self.text[i + 3..]) {
                        return one(self, Ty::Excl);
                    }
                    let ty = if b[i + 2] == b'n' {
                        Ty::NotIn
                    } else {
                        Ty::NotIs
                    };
                    return three(self, ty);
                }
                if self.starts(i, "!==") {
                    three(self, Ty::ExclEqEqEq)
                } else if next == Some(b'=') {
                    two(self, Ty::ExclEq)
                } else {
                    one(self, Ty::Excl)
                }
            }
            b'=' => {
                if self.starts(i, "===") {
                    three(self, Ty::EqEqEq)
                } else if next == Some(b'=') {
                    two(self, Ty::EqEq)
                } else if next == Some(b'>') {
                    two(self, Ty::DoubleArrow)
                } else {
                    one(self, Ty::Eq)
                }
            }
            b'+' => match next {
                Some(b'+') => two(self, Ty::PlusPlus),
                Some(b'=') => two(self, Ty::PlusEq),
                _ => one(self, Ty::Plus),
            },
            b'-' => match next {
                Some(b'-') => two(self, Ty::MinusMinus),
                Some(b'=') => two(self, Ty::MinusEq),
                Some(b'>') => two(self, Ty::Arrow),
                _ => one(self, Ty::Minus),
            },
            b'*' if next == Some(b'=') => two(self, Ty::MultEq),
            b'*' => one(self, Ty::Mul),
            b'/' if next == Some(b'=') => two(self, Ty::DivEq),
            b'/' => one(self, Ty::Div),
            b'%' if next == Some(b'=') => two(self, Ty::PercEq),
            b'%' => one(self, Ty::Perc),
            b'<' if next == Some(b'=') => two(self, Ty::LtEq),
            b'<' => one(self, Ty::Lt),
            b'>' if next == Some(b'=') => two(self, Ty::GtEq),
            b'>' => one(self, Ty::Gt),
            b'&' if next == Some(b'&') => two(self, Ty::AndAnd),
            b'&' => one(self, Ty::And),
            b'|' if next == Some(b'|') => two(self, Ty::OrOr),
            b':' if next == Some(b':') => two(self, Ty::ColonColon),
            b':' => one(self, Ty::Colon),
            b';' if next == Some(b';') => two(self, Ty::DoubleSemi),
            b';' => one(self, Ty::Semi),
            b'[' => one(self, Ty::LBracket),
            b']' => one(self, Ty::RBracket),
            b'(' => one(self, Ty::LPar),
            b')' => one(self, Ty::RPar),
            b'?' => one(self, Ty::Quest),
            b',' => one(self, Ty::Comma),
            b'#' => one(self, Ty::Hash),
            b'@' => one(self, Ty::At),
            _ => {
                let n = word_len(&self.text[i..]);
                if n == 0 {
                    let n = self.char_len(i);
                    self.push(i, i + n, Ty::Bad);
                    return i + n;
                }
                let w = &self.text[i..i + n];
                if w == "as" && self.at(i + 2) == Some(b'?') {
                    return three(self, Ty::AsSafe);
                }
                let ty = hard_keyword(w).map_or(Ty::Ident, Ty::Kw);
                self.push(i, i + n, ty);
                i + n
            }
        }
    }

    /// Where a block comment that starts at `i` ends. Block comments
    /// nest, and one without its end runs on to the end of the text.
    fn block_comment(&self, i: usize) -> usize {
        if self.starts(i, "/**/") {
            return i + 4;
        }
        let mut depth = 0;
        let mut j = i + 2;
        while j < self.b.len() {
            if self.starts(j, "/*") {
                depth += 1;
                j += 2;
            } else if self.starts(j, "*/") {
                if depth == 0 {
                    return j + 2;
                }
                depth -= 1;
                j += 2;
            } else {
                j += 1;
            }
        }
        self.b.len()
    }

    /// Where a character literal that starts at `i` ends. The lexer reads
    /// any number of characters and escapes up to a `'`, and stops at the
    /// end of the line, or after a backslash there.
    fn char_literal(&self, i: usize) -> usize {
        let mut j = i + 1;
        while let Some(c) = self.at(j) {
            match c {
                b'\'' => return j + 1,
                b'\n' | b'\r' => return j,
                b'\\' => match self.at(j + 1) {
                    None | Some(b'\n' | b'\r') => return j + 1,
                    Some(_) => j += 1 + self.char_len(j + 1),
                },
                _ => j += self.char_len(j),
            }
        }
        j
    }

    /// Lex a number at `i`, as the longest of `INTEGER_LITERAL` and
    /// `DOUBLE_LITERAL` in `Kotlin.flex`.
    fn number(&mut self, i: usize) -> usize {
        let b = self.b;
        let digits = |mut j: usize, f: fn(u8) -> bool| {
            while self.at(j).is_some_and(|c| f(c) || c == b'_') {
                j += 1;
            }
            j
        };
        let suffix = |mut j: usize| {
            if matches!(self.at(j), Some(b'u' | b'U')) {
                j += 1;
            }
            if matches!(self.at(j), Some(b'l' | b'L')) {
                j += 1;
            }
            j
        };
        let exponent = |mut j: usize| {
            // `[Ee][+-]?[_0-9]*`, so `1e` is a number.
            if matches!(self.at(j), Some(b'e' | b'E')) {
                j += 1;
                if matches!(self.at(j), Some(b'+' | b'-')) {
                    j += 1;
                }
                Some(digits(j, |c| c.is_ascii_digit()))
            } else {
                None
            }
        };
        let float_f = |j: usize| {
            if matches!(self.at(j), Some(b'f' | b'F')) {
                j + 1
            } else {
                j
            }
        };
        let mut int = 0;
        let mut float = 0;
        if b[i].is_ascii_digit() {
            let dec = digits(i + 1, |c| c.is_ascii_digit());
            int = suffix(dec);
            if b[i] == b'0' {
                match self.at(i + 1) {
                    Some(b'x' | b'X') => int = suffix(digits(i + 2, |c| c.is_ascii_hexdigit())),
                    Some(b'b' | b'B') => int = suffix(digits(i + 2, |c| c.is_ascii_digit())),
                    _ => {}
                }
            }
            // `DIGITS (EXPONENT [Ff]? | [Ff])`.
            if let Some(e) = exponent(dec) {
                float = float_f(e);
            } else if matches!(self.at(dec), Some(b'f' | b'F')) {
                float = dec + 1;
            }
            // `DIGITS "." DIGITS EXPONENT? [Ff]?`.
            if self.at(dec) == Some(b'.') && self.at(dec + 1).is_some_and(|c| c.is_ascii_digit()) {
                let frac = digits(dec + 2, |c| c.is_ascii_digit());
                float = float.max(float_f(exponent(frac).unwrap_or(frac)));
            }
        } else {
            // `"." DIGITS EXPONENT? [Ff]?`.
            let frac = digits(i + 2, |c| c.is_ascii_digit());
            float = float_f(exponent(frac).unwrap_or(frac));
        }
        let (end, ty) = if float > int {
            (float, Ty::Float)
        } else {
            (int, Ty::Int)
        };
        self.push(i, end, ty);
        end
    }

    /// Lex one piece of the text of a string at `i`.
    fn string(&mut self, i: usize, raw: bool, req: usize) -> usize {
        let b = self.b;
        let c = b[i];
        if raw {
            if self.starts(i, "\"\"\"") {
                let n = b[i..].iter().take_while(|&&c| c == b'"').count();
                // Quotes before the last three are part of the text.
                if n == 3 {
                    self.stack.pop();
                    self.push(i, i + 3, Ty::ClosingQuote);
                    return i + 3;
                }
                self.push(i, i + n - 3, Ty::StrPart);
                return i + n - 3;
            }
            if matches!(c, b'"' | b'\n' | b'\\') {
                self.push(i, i + 1, Ty::StrPart);
                return i + 1;
            }
        } else {
            match c {
                b'\n' | b'\r' => {
                    self.stack.pop();
                    self.push(i, i, Ty::Dangling);
                    return i;
                }
                b'"' => {
                    self.stack.pop();
                    self.push(i, i + 1, Ty::ClosingQuote);
                    return i + 1;
                }
                b'\\' => {
                    return match self.at(i + 1) {
                        None | Some(b'\n' | b'\r') => {
                            self.push(i, i + 1, Ty::Bad);
                            i + 1
                        }
                        Some(b'u')
                            if b.len() >= i + 6
                                && b[i + 2..i + 6].iter().all(u8::is_ascii_hexdigit) =>
                        {
                            self.push(i, i + 6, Ty::Escape);
                            i + 6
                        }
                        Some(_) => {
                            let end = i + 1 + self.char_len(i + 1);
                            self.push(i, end, Ty::Escape);
                            end
                        }
                    };
                }
                _ => {}
            }
        }
        if c == b'$' {
            let n = b[i..].iter().take_while(|&&c| c == b'$').count();
            let j = i + n;
            let ident = self.ident_len(j) > 0;
            let brace = self.at(j) == Some(b'{');
            if ident || brace {
                if n == req {
                    if ident {
                        self.push(i, j, Ty::ShortStart);
                        self.stack.push(Mode::Short);
                        return j;
                    }
                    self.push(i, j + 1, Ty::LongStart);
                    self.stack.push(Mode::Code {
                        template: true,
                        braces: 0,
                    });
                    return j + 1;
                }
                let end = if n < req { j } else { i + n - req };
                self.push(i, end, Ty::StrPart);
                return end;
            }
            self.push(i, j, Ty::StrPart);
            return j;
        }
        let stop: &[u8] = if raw { b"\\\"\n$" } else { b"\\\"\n\r$" };
        let mut j = i + 1;
        while j < b.len() && !stop.contains(&b[j]) {
            j += 1;
        }
        self.push(i, j, Ty::StrPart);
        j
    }

    /// Lex the name after the `$` of a template.
    fn short(&mut self, i: usize) -> usize {
        self.stack.pop();
        let n = self.ident_len(i);
        if n == 0 {
            return i;
        }
        let ty = if &self.text[i..i + n] == "this" {
            Ty::Kw(Kw::This)
        } else {
            Ty::Ident
        };
        self.push(i, i + n, ty);
        i + n
    }
}

fn lex_tokens(text: &str) -> Vec<Tok> {
    Lexer {
        text,
        b: text.as_bytes(),
        toks: Vec::new(),
        stack: Vec::new(),
    }
    .run()
}

// ---------------------------------------------------------------------
// Token sets
// ---------------------------------------------------------------------

/// A `TokenSet`, which may hold `EOL_OR_SEMICOLON`.
#[derive(Clone, Copy)]
struct Set {
    has: fn(Ty) -> bool,
    eol: bool,
}

const fn set(has: fn(Ty) -> bool) -> Set {
    Set { has, eol: false }
}

const fn set_eol(has: fn(Ty) -> bool) -> Set {
    Set { has, eol: true }
}

use Kw as K;
use Soft as S;

fn is_modifier(t: Ty) -> bool {
    matches!(
        t,
        Ty::Kw(K::Fun | K::In)
            | Ty::Soft(
                S::Public
                    | S::Protected
                    | S::Private
                    | S::Internal
                    | S::Expect
                    | S::Actual
                    | S::Final
                    | S::Open
                    | S::Abstract
                    | S::Sealed
                    | S::Const
                    | S::External
                    | S::Override
                    | S::Lateinit
                    | S::Tailrec
                    | S::Vararg
                    | S::Suspend
                    | S::Inner
                    | S::Enum
                    | S::Annotation
                    | S::Companion
                    | S::Inline
                    | S::Value
                    | S::Infix
                    | S::Operator
                    | S::Data
                    | S::Out
                    | S::Reified
                    | S::Noinline
                    | S::Crossinline
            )
    )
}

fn is_top_level_decl_first(t: Ty) -> bool {
    matches!(
        t,
        Ty::Kw(
            K::Typealias
                | K::Interface
                | K::Class
                | K::Object
                | K::Fun
                | K::Val
                | K::Var
                | K::Package
        )
    )
}

fn is_decl_first(t: Ty) -> bool {
    is_top_level_decl_first(t) || matches!(t, Ty::Soft(S::Init | S::Get | S::Set | S::Constructor))
}

fn is_expression_first(t: Ty) -> bool {
    matches!(
        t,
        Ty::Minus
            | Ty::Plus
            | Ty::MinusMinus
            | Ty::PlusPlus
            | Ty::Excl
            | Ty::ExclExcl
            | Ty::ColonColon
            | Ty::LPar
            | Ty::Kw(
                K::True
                    | K::False
                    | K::Null
                    | K::Fun
                    | K::This
                    | K::Super
                    | K::If
                    | K::When
                    | K::Try
                    | K::Object
                    | K::Throw
                    | K::Return
                    | K::Continue
                    | K::Break
                    | K::For
                    | K::While
                    | K::Do
            )
            | Ty::InterpPrefix
            | Ty::OpenQuote
            | Ty::Int
            | Ty::Char
            | Ty::Float
            | Ty::LBrace
            | Ty::Ident
            | Ty::At
            | Ty::LBracket
    )
}

fn is_expression_follow(t: Ty) -> bool {
    matches!(
        t,
        Ty::Arrow | Ty::Comma | Ty::RBrace | Ty::RPar | Ty::RBracket
    )
}

fn is_type_ref_first(t: Ty) -> bool {
    matches!(
        t,
        Ty::LBracket | Ty::Ident | Ty::LPar | Ty::Hash | Ty::Soft(S::Dynamic)
    )
}

fn is_property_name_follow(t: Ty) -> bool {
    matches!(
        t,
        Ty::Colon
            | Ty::Eq
            | Ty::LBrace
            | Ty::RBrace
            | Ty::Semi
            | Ty::Kw(K::Val | K::Var | K::Fun | K::Class)
    )
}

fn is_parameter_name_recovery(t: Ty) -> bool {
    matches!(
        t,
        Ty::Colon | Ty::Eq | Ty::Comma | Ty::RPar | Ty::Kw(K::Val | K::Var)
    )
}

fn is_statement_first(t: Ty) -> bool {
    is_expression_first(t)
        || matches!(
            t,
            Ty::Kw(K::Fun | K::Val | K::Var | K::Interface | K::Class | K::Typealias)
        )
        || is_modifier(t)
}

const EMPTY: Set = set(|_| false);
const MODIFIER_KEYWORDS: Set = set(is_modifier);
const TYPE_MODIFIER_KEYWORDS: Set = set(|t| t == Ty::Soft(S::Suspend));
const TYPE_ARGUMENT_MODIFIER_KEYWORDS: Set = set(|t| matches!(t, Ty::Kw(K::In) | Ty::Soft(S::Out)));
const RESERVED_VALUE_PARAMETER_MODIFIER_KEYWORDS: Set =
    set(|t| matches!(t, Ty::Soft(S::Out | S::Vararg)));
const NO_MODIFIER_BEFORE_FOR_VALUE_PARAMETER: Set =
    set(|t| matches!(t, Ty::Comma | Ty::Colon | Ty::Eq | Ty::RPar));
const GT_COMMA_COLON_SET: Set = set(|t| matches!(t, Ty::Gt | Ty::Comma | Ty::Colon));
const COMMA_COLON_GT_SET: Set = GT_COMMA_COLON_SET;
const COMMA_SEMICOLON_RBRACE_SET: Set = set(|t| matches!(t, Ty::Comma | Ty::Semi | Ty::RBrace));
const COMMA_RPAR_RBRACKET_COLON_EQ_SET: Set =
    set(|t| matches!(t, Ty::Comma | Ty::RPar | Ty::RBracket | Ty::Colon | Ty::Eq));
const COMMA_COLON_RPAR_SET: Set = set(|t| matches!(t, Ty::Comma | Ty::Colon | Ty::RPar));
const IN_KEYWORD_R_PAR_COLON_SET: Set = set(|t| matches!(t, Ty::Kw(K::In) | Ty::RPar | Ty::Colon));
const EQ_RPAR_SET: Set = set(|t| matches!(t, Ty::Eq | Ty::RPar));
const ANNOTATION_TARGETS: Set = set(|t| {
    matches!(
        t,
        Ty::Soft(
            S::All
                | S::File
                | S::Field
                | S::Get
                | S::Set
                | S::Property
                | S::Receiver
                | S::Param
                | S::Setparam
                | S::Delegate
        )
    )
});
const IDENTIFIER_RBRACKET_LBRACKET_SET: Set =
    set(|t| matches!(t, Ty::Ident | Ty::RBracket | Ty::LBracket));
const RECEIVER_TYPE_TERMINATORS: Set = set(|t| matches!(t, Ty::Dot | Ty::SafeAccess));
const DEFINITELY_OUT_OF_RECEIVER: Set = set(|t| {
    matches!(
        t,
        Ty::Eq | Ty::Colon | Ty::LBrace | Ty::RBrace | Ty::Soft(S::By)
    ) || is_top_level_decl_first(t)
});
const LPAR_LBRACE_COLON_CONSTRUCTOR_KEYWORD_SET: Set = set(|t| {
    matches!(
        t,
        Ty::LPar | Ty::LBrace | Ty::Colon | Ty::Soft(S::Constructor)
    )
});
const SOFT_KEYWORDS_AT_MEMBER_START: Set = set(|t| matches!(t, Ty::Soft(S::Constructor | S::Init)));
const CLASS_NAME_RECOVERY_SET: Set =
    set(|t| matches!(t, Ty::Lt | Ty::LPar | Ty::Colon | Ty::LBrace) || is_top_level_decl_first(t));
const TYPE_PARAMETER_GT_RECOVERY_SET: Set = set(|t| {
    matches!(
        t,
        Ty::Soft(S::Where) | Ty::LPar | Ty::Colon | Ty::LBrace | Ty::Gt
    )
});
const PARAMETER_NAME_RECOVERY_SET: Set = set(is_parameter_name_recovery);
const PACKAGE_NAME_RECOVERY_SET: Set = set_eol(|t| t == Ty::Dot);
const IMPORT_RECOVERY_SET: Set = set_eol(|t| matches!(t, Ty::Kw(K::As) | Ty::Dot));
const SEMICOLON_SET: Set = set(|t| t == Ty::Semi);
const LBRACE_RBRACE_SET: Set = set(|t| matches!(t, Ty::LBrace | Ty::RBrace));
const LBRACE_RBRACE_TYPE_REF_FIRST_SET: Set =
    set(|t| matches!(t, Ty::LBrace | Ty::RBrace) || is_type_ref_first(t));
const COLON_COMMA_LBRACE_RBRACE_TYPE_REF_FIRST_SET: Set =
    set(|t| matches!(t, Ty::Colon | Ty::Comma | Ty::LBrace | Ty::RBrace) || is_type_ref_first(t));
const VALUE_ARGS_RECOVERY_SET: Set =
    set_eol(|t| matches!(t, Ty::LBrace | Ty::Semi | Ty::RPar | Ty::RBrace));
const VALUE_ARGS_RECOVERY_COLON_SET: Set =
    set_eol(|t| matches!(t, Ty::LBrace | Ty::Semi | Ty::RPar | Ty::RBrace | Ty::Colon));
const PROPERTY_NAME_FOLLOW_SET: Set = set(is_property_name_follow);
const DESTRUCTURING_PROPERTY_NAME_FOLLOW_SET: Set =
    set(|t| is_property_name_follow(t) && !matches!(t, Ty::Kw(K::Val | K::Var)));
const PROPERTY_NAME_FOLLOW_MULTI_DECLARATION_RECOVERY_SET: Set =
    set(|t| is_property_name_follow(t) || is_parameter_name_recovery(t));
const PROPERTY_NAME_FOLLOW_FUNCTION_OR_PROPERTY_RECOVERY_SET: Set = set(|t| {
    is_property_name_follow(t) || matches!(t, Ty::LBrace | Ty::RBrace) || is_top_level_decl_first(t)
});
const IDENTIFIER_EQ_COLON_SEMICOLON_SET: Set =
    set(|t| matches!(t, Ty::Ident | Ty::Eq | Ty::Colon | Ty::Semi));
const ACCESSOR_FIRST_OR_PROPERTY_END: Set = set_eol(|t| {
    is_modifier(t)
        || matches!(
            t,
            Ty::At | Ty::Soft(S::Get | S::Set | S::Field) | Ty::RBrace
        )
});
const ACCESSOR_BODY_RECOVERY: Set = set_eol(|t| {
    is_modifier(t)
        || matches!(
            t,
            Ty::At
                | Ty::Soft(S::Get | S::Set | S::Field)
                | Ty::RBrace
                | Ty::LBrace
                | Ty::LPar
                | Ty::Eq
        )
});
const RPAR_IDENTIFIER_COLON_LBRACE_EQ_SET: Set =
    set(|t| matches!(t, Ty::RPar | Ty::Ident | Ty::Colon | Ty::LBrace | Ty::Eq));
const RPAR_COLON_LBRACE_EQ_SET: Set =
    set(|t| matches!(t, Ty::RPar | Ty::Colon | Ty::LBrace | Ty::Eq));
const SETTER_RPAR_RECOVERY: Set =
    set_eol(|t| matches!(t, Ty::RPar | Ty::Colon | Ty::LBrace | Ty::RBrace | Ty::Eq));
const LBRACKET_LBRACE_RBRACE_LPAR_SET: Set =
    set(|t| matches!(t, Ty::LBracket | Ty::LBrace | Ty::RBrace | Ty::LPar));
const FUNCTION_NAME_FOLLOW_SET: Set =
    set(|t| matches!(t, Ty::Lt | Ty::LPar | Ty::RPar | Ty::Colon | Ty::Eq));
const FUNCTION_NAME_RECOVERY_SET: Set = set(|t| {
    matches!(
        t,
        Ty::Lt | Ty::LPar | Ty::RPar | Ty::Colon | Ty::Eq | Ty::LBrace | Ty::RBrace
    ) || is_top_level_decl_first(t)
});
const VALUE_PARAMETERS_FOLLOW_SET: Set =
    set(|t| matches!(t, Ty::Eq | Ty::LBrace | Ty::RBrace | Ty::Semi | Ty::RPar));
const LPAR_VALUE_PARAMETERS_FOLLOW_SET: Set = set(|t| {
    matches!(
        t,
        Ty::LPar | Ty::Eq | Ty::LBrace | Ty::RBrace | Ty::Semi | Ty::RPar
    )
});
const CONTEXT_PARAMETERS_FOLLOW_SET: Set =
    set(|t| matches!(t, Ty::Kw(K::Class | K::Object | K::Fun | K::Val | K::Var)));
const VALUE_PARAMETER_FIRST: Set = set(|t| {
    matches!(t, Ty::Ident | Ty::LBracket | Ty::Kw(K::Val | K::Var))
        || (is_modifier(t) && t != Ty::Kw(K::Fun))
});
const LAMBDA_VALUE_PARAMETER_FIRST: Set =
    set(|t| matches!(t, Ty::Ident | Ty::LBracket) || (is_modifier(t) && t != Ty::Kw(K::Fun)));
const TOP_LEVEL_DECLARATION_FIRST_SEMICOLON_SET: Set =
    set(|t| is_top_level_decl_first(t) || t == Ty::Semi);
const LT_EQ_SEMICOLON_TOP_LEVEL_DECLARATION_FIRST_SET: Set =
    set(|t| matches!(t, Ty::Lt | Ty::Eq | Ty::Semi) || is_top_level_decl_first(t));
const TYPE_RECOVERY: Set = set(|t| {
    is_top_level_decl_first(t)
        || matches!(
            t,
            Ty::Eq
                | Ty::Comma
                | Ty::Gt
                | Ty::RBracket
                | Ty::Dot
                | Ty::RPar
                | Ty::RBrace
                | Ty::LBrace
                | Ty::Semi
        )
});
const USER_TYPE_NAME_RECOVERY_SET: Set =
    set_eol(|t| is_expression_first(t) || is_expression_follow(t) || is_decl_first(t));
const PROPERTY_END_RECOVERY: Set =
    set_eol(|t| is_decl_first(t) || matches!(t, Ty::LBrace | Ty::RBrace));
const EOL_OR_SEMICOLON_RBRACE_SET: Set = set_eol(|t| t == Ty::RBrace);
const EOL_OR_SEMICOLON: Set = set_eol(|_| false);
const EXPRESSION_FIRST: Set = set(is_expression_first);
const EXPRESSION_FOLLOW: Set = set_eol(is_expression_follow);
const EXPRESSION_FOLLOW_TEMPLATE: Set = set_eol(|t| is_expression_follow(t) || t == Ty::LongEnd);
const STATEMENT_FIRST: Set = set(is_statement_first);
const STATEMENT_NEW_LINE_QUICK_RECOVERY_SET: Set =
    set_eol(|t| is_statement_first(t) && matches!(t, Ty::Kw(k) if k != K::In));
const STATEMENT_ERROR_UNTIL: Set = set_eol(|t| matches!(t, Ty::LBrace | Ty::RBrace));
const WHEN_CONDITION_RECOVERY_SET: Set = set(|t| {
    matches!(
        t,
        Ty::RBrace | Ty::Kw(K::In | K::Is | K::Else) | Ty::NotIn | Ty::NotIs
    )
});
const WHEN_CONDITION_RECOVERY_SET_WITH_ARROW: Set = set(|t| {
    matches!(
        t,
        Ty::RBrace | Ty::Kw(K::In | K::Is | K::Else) | Ty::NotIn | Ty::NotIs | Ty::Arrow | Ty::Dot
    )
});
const WHEN_ARROW_RECOVERY: Set = set_eol(|t| matches!(t, Ty::Arrow | Ty::LBrace | Ty::RBrace));
const ELSE_GUARD_RECOVERY: Set = set(|t| matches!(t, Ty::LBrace | Ty::RBrace | Ty::Arrow));
const TRY_CATCH_RECOVERY_TOKEN_SET: Set =
    set(|t| matches!(t, Ty::LBrace | Ty::RBrace | Ty::Soft(S::Finally | S::Catch)));
const ARROW_SET: Set = set(|t| t == Ty::Arrow);
const ARROW_COMMA_SET: Set = set(|t| matches!(t, Ty::Arrow | Ty::Comma));
const LAMBDA_DESTRUCTURING_FOLLOW: Set = set(|t| matches!(t, Ty::Arrow | Ty::Comma | Ty::Colon));
const LAMBDA_DESTRUCTURING_RECOVERY: Set =
    set(|t| matches!(t, Ty::Arrow | Ty::Comma | Ty::Colon) || is_parameter_name_recovery(t));
const IN_KEYWORD_L_BRACE_SET: Set = set(|t| matches!(t, Ty::Kw(K::In) | Ty::LBrace));
const IN_KEYWORD_L_BRACE_RECOVERY_SET: Set =
    set(|t| matches!(t, Ty::Kw(K::In) | Ty::LBrace) || is_parameter_name_recovery(t));
const COLON_IN_KEYWORD_SET: Set = set(|t| matches!(t, Ty::Colon | Ty::Kw(K::In)));
const L_PAR_L_BRACE_R_PAR_SET: Set = set(|t| matches!(t, Ty::LPar | Ty::LBrace | Ty::RPar));
const IN_KEYWORD_SET: Set = set(|t| t == Ty::Kw(K::In));
const TYPE_ARGUMENT_LIST_STOPPERS: Set = set(|t| {
    matches!(
        t,
        Ty::Int
            | Ty::Float
            | Ty::Char
            | Ty::InterpPrefix
            | Ty::OpenQuote
            | Ty::Kw(
                K::Package
                    | K::As
                    | K::Typealias
                    | K::Interface
                    | K::Class
                    | K::This
                    | K::Val
                    | K::Var
                    | K::Fun
                    | K::For
                    | K::Null
                    | K::True
                    | K::False
                    | K::Is
                    | K::Throw
                    | K::Return
                    | K::Break
                    | K::Continue
                    | K::Object
                    | K::If
                    | K::Try
                    | K::Else
                    | K::While
                    | K::Do
                    | K::When
            )
            | Ty::RBracket
            | Ty::RBrace
            | Ty::RPar
            | Ty::PlusPlus
            | Ty::MinusMinus
            | Ty::ExclExcl
            | Ty::Plus
            | Ty::Minus
            | Ty::Excl
            | Ty::Div
            | Ty::Perc
            | Ty::LtEq
            | Ty::EqEqEq
            | Ty::ExclEqEqEq
            | Ty::EqEq
            | Ty::ExclEq
            | Ty::AndAnd
            | Ty::OrOr
            | Ty::SafeAccess
            | Ty::Elvis
            | Ty::Semi
            | Ty::Range
            | Ty::RangeUntil
            | Ty::Eq
            | Ty::MultEq
            | Ty::DivEq
            | Ty::PercEq
            | Ty::PlusEq
            | Ty::MinusEq
            | Ty::NotIn
            | Ty::NotIs
            | Ty::ColonColon
            | Ty::Colon
    )
});

/// The precedence of binary operators, from the tightest, as in
/// `BinaryOperationPrecedence`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Prec {
    As,
    Multiplicative,
    Additive,
    Range,
    Infix,
    Elvis,
    InOrIs,
    Comparison,
    Equality,
    Conjunction,
    Disjunction,
    Assignment,
}

impl Prec {
    fn of(t: Ty) -> Option<Prec> {
        Some(match t {
            Ty::Kw(K::As) | Ty::AsSafe => Prec::As,
            Ty::Mul | Ty::Div | Ty::Perc => Prec::Multiplicative,
            Ty::Plus | Ty::Minus => Prec::Additive,
            Ty::Range | Ty::RangeUntil => Prec::Range,
            Ty::Ident | Ty::Soft(_) => Prec::Infix,
            Ty::Elvis => Prec::Elvis,
            Ty::Kw(K::In | K::Is) | Ty::NotIn | Ty::NotIs => Prec::InOrIs,
            Ty::Lt | Ty::Gt | Ty::LtEq | Ty::GtEq => Prec::Comparison,
            Ty::EqEq | Ty::ExclEq | Ty::EqEqEq | Ty::ExclEqEqEq => Prec::Equality,
            Ty::AndAnd => Prec::Conjunction,
            Ty::OrOr => Prec::Disjunction,
            Ty::Eq | Ty::PlusEq | Ty::MinusEq | Ty::MultEq | Ty::DivEq | Ty::PercEq => {
                Prec::Assignment
            }
            _ => return None,
        })
    }

    fn higher(self) -> Prec {
        use Prec::*;
        match self {
            As | Multiplicative => As,
            Additive => Multiplicative,
            Range => Additive,
            Infix => Range,
            Elvis => Infix,
            InOrIs => Elvis,
            Comparison => InOrIs,
            Equality => Comparison,
            Conjunction => Equality,
            Disjunction => Conjunction,
            Assignment => Disjunction,
        }
    }
}

/// How annotations are read, as in `AnnotationParsingMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ann {
    Default,
    FileBeforePackage,
    FileWhenPackageOmitted,
    TypeContext,
    Significant,
    SignificantNoContext,
    None,
}

impl Ann {
    fn is_file(self) -> bool {
        matches!(self, Ann::FileBeforePackage | Ann::FileWhenPackageOmitted)
    }

    fn allow_annotations(self) -> bool {
        self != Ann::None
    }

    fn allow_context(self) -> bool {
        matches!(self, Ann::Default | Ann::Significant)
    }

    fn type_context(self) -> bool {
        matches!(
            self,
            Ann::TypeContext | Ann::Significant | Ann::SignificantNoContext
        )
    }

    fn significant_whitespace(self) -> bool {
        matches!(self, Ann::Significant | Ann::SignificantNoContext)
    }
}

/// What a declaration may be, as in `DeclarationParsingMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeclMode {
    Member,
    Local,
    ScriptTopLevel,
}

impl DeclMode {
    fn accessors(self) -> bool {
        self != DeclMode::Local
    }

    fn enum_soft_keyword(self) -> bool {
        self == DeclMode::Member
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NameMode {
    Required,
    Allowed,
    Prohibited,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MultiMode {
    Short,
    Full,
    FullValOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EnumEntry {
    Failed,
    NoDelimiter,
    Comma,
    Semicolon,
}

/// Which accessors a property has, as in `PropertyComponentKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Component {
    Get,
    Set,
    Field,
}

/// What the parser found out about a token, besides its type. Marks are
/// dropped when the parser backs up past them, as `PsiBuilder` drops the
/// tree it built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Note {
    /// Part of the head of an annotation: its `@`, its target and its
    /// name.
    Attribute(usize),
    /// Part of a label, as in `loop@` or `return@forEach`.
    Label(usize),
    /// The first of two tokens that the parser joined, such as `?.`.
    Joined(usize),
}

#[derive(Debug, Clone, Copy)]
struct Mark {
    pos: usize,
    notes: usize,
}

/// Whether a modifier list belongs to a local declaration, which gives up
/// on a context parameter list that the parser couldn't read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Local {
    No,
    Yes,
    /// At the top level of a script. The compiler reads that as local
    /// too, and so gives up on context receivers, such as `context(A)`,
    /// which the parser reads as types rather than parameters and
    /// reports as failures, though declarations in a file may have them.
    /// We only give up on a list that doesn't end at its `)`, so that
    /// `.kt` files keep their context receivers.
    ScriptTopLevel,
}

/// `ModifierDetector`.
#[derive(Default)]
struct Detector {
    is_enum: bool,
    companion: bool,
}

// ---------------------------------------------------------------------
// The parser
// ---------------------------------------------------------------------

/// How deep the parser may go before it gives up, so that deeply nested
/// code can't run out of stack.
const MAX_DEPTH: usize = 1000;

struct Parser<'a> {
    text: &'a str,
    toks: &'a [Tok],
    ty: Vec<Ty>,
    pos: usize,
    notes: Vec<Note>,
    newlines: Vec<bool>,
    join: Vec<bool>,
    /// The index of the token where a truncated builder ends, as for the
    /// receiver type of a function.
    limit: usize,
    /// Whether lookahead goes through `TruncatedSemanticWhitespaceAwarePsiBuilder`,
    /// which doesn't join tokens.
    truncated: bool,
    /// Inside the expression of a `by` clause in a class header, the
    /// number of newline states pushed since it started.
    by_clause: Option<usize>,
    depth: usize,
    /// Steps left before the parser gives up, so that it stays fast on
    /// any text.
    fuel: usize,
    /// Set when the parser gave up. Everything after reads as the end.
    stopped: bool,
}

impl<'a> Parser<'a> {
    fn new(text: &'a str, toks: &'a [Tok]) -> Self {
        let mut p = Parser {
            text,
            toks,
            ty: toks.iter().map(|t| t.ty).collect(),
            pos: 0,
            notes: Vec::new(),
            newlines: vec![true],
            join: vec![true],
            limit: usize::MAX,
            truncated: false,
            by_clause: None,
            depth: 0,
            fuel: 64 * toks.len() + 10_000,
            stopped: false,
        };
        p.skip_trivia();
        p
    }

    fn skip_trivia(&mut self) {
        while self.pos < self.toks.len() && matches!(self.ty[self.pos], Ty::Space | Ty::Comment) {
            self.pos += 1;
        }
    }

    fn is_trivia(t: Ty) -> bool {
        matches!(t, Ty::Space | Ty::Comment)
    }

    fn real_eof(&self) -> bool {
        self.stopped || self.pos >= self.toks.len()
    }

    fn eof(&self) -> bool {
        self.real_eof() || self.pos >= self.limit
    }

    /// The type of the raw token `k` away from the current one, white
    /// space and comments included.
    fn raw(&self, k: isize) -> Ty {
        let i = self.pos as isize + k;
        if self.stopped || i < 0 {
            return Ty::Eof;
        }
        self.ty.get(i as usize).copied().unwrap_or(Ty::Eof)
    }

    fn joining(&self) -> bool {
        self.join.last().copied().unwrap_or(true)
    }

    fn joined(&self, t: Ty, raw: isize) -> Ty {
        match (t, self.raw(raw)) {
            (Ty::Quest, Ty::Dot) => Ty::SafeAccess,
            (Ty::Quest, Ty::Colon) => Ty::Elvis,
            (Ty::Excl, Ty::Excl) => Ty::ExclExcl,
            _ => t,
        }
    }

    fn tt(&self) -> Ty {
        if self.eof() {
            return Ty::Eof;
        }
        let t = self.ty[self.pos];
        if self.joining() { self.joined(t, 1) } else { t }
    }

    fn text_at(&self, i: usize) -> &'a str {
        let text: &'a str = self.text;
        self.toks.get(i).map_or("", |t| &text[t.start..t.end])
    }

    fn token_text(&self) -> &'a str {
        if self.eof() {
            return "";
        }
        self.text_at(self.pos)
    }

    fn step(&mut self) {
        if self.fuel == 0 {
            self.stopped = true;
            return;
        }
        self.fuel -= 1;
        if self.pos < self.toks.len() {
            self.pos += 1;
        }
        self.skip_trivia();
    }

    fn advance(&mut self) {
        if self.eof() {
            return;
        }
        if self.joining() && matches!(self.tt(), Ty::SafeAccess | Ty::Elvis | Ty::ExclExcl) {
            self.notes.push(Note::Joined(self.pos));
            self.step();
            self.step();
        } else {
            self.step();
        }
    }

    fn advance_n(&mut self, n: usize) {
        for _ in 0..n {
            self.advance();
        }
    }

    /// The type of the `k`th token after the current one, skipping white
    /// space and comments, as `PsiBuilderImpl.lookAhead` finds it.
    fn base_lookahead(&self, k: usize) -> (Ty, usize) {
        if self.real_eof() {
            return (Ty::Eof, self.toks.len());
        }
        let mut cur = self.pos;
        for _ in 0..k {
            cur += 1;
            while cur < self.toks.len() && Self::is_trivia(self.ty[cur]) {
                cur += 1;
            }
        }
        (self.ty.get(cur).copied().unwrap_or(Ty::Eof), cur)
    }

    fn lookahead(&self, k: usize) -> Ty {
        if self.truncated {
            if self.eof() {
                return Ty::Eof;
            }
            let (t, i) = self.base_lookahead(k);
            return if i >= self.limit { Ty::Eof } else { t };
        }
        if !self.joining() {
            return self.base_lookahead(k).0;
        }
        if matches!(self.tt(), Ty::SafeAccess | Ty::Elvis | Ty::ExclExcl) {
            return self.base_lookahead(k + 1).0;
        }
        self.joined(self.base_lookahead(k).0, 2)
    }

    fn newline_before(&self) -> bool {
        if !self.newlines.last().copied().unwrap_or(true) {
            return false;
        }
        if self.real_eof() {
            return true;
        }
        for i in (0..self.pos).rev() {
            match self.ty[i] {
                Ty::Comment => continue,
                Ty::Space => {
                    let t = &self.toks[i];
                    if self.text.as_bytes()[t.start..t.end]
                        .iter()
                        .any(|&c| c == b'\n' || c == b'\r')
                    {
                        return true;
                    }
                }
                _ => return false,
            }
        }
        false
    }

    fn disable_newlines(&mut self) {
        self.newlines.push(false);
        if let Some(n) = &mut self.by_clause {
            *n += 1;
        }
    }

    fn enable_newlines(&mut self) {
        self.newlines.push(true);
        if let Some(n) = &mut self.by_clause {
            *n += 1;
        }
    }

    fn restore_newlines(&mut self) {
        if self.newlines.len() > 1 {
            self.newlines.pop();
        }
        if let Some(n) = &mut self.by_clause {
            *n = n.saturating_sub(1);
        }
    }

    fn disable_joining(&mut self) {
        self.join.push(false);
    }

    fn restore_joining(&mut self) {
        if self.join.len() > 1 {
            self.join.pop();
        }
    }

    /// The index of the token before the current one, white space and
    /// comments aside.
    fn prev_index(&self) -> Option<usize> {
        (0..self.pos.min(self.toks.len()))
            .rev()
            .find(|&i| !Self::is_trivia(self.ty[i]))
    }

    /// The index of the `)` that closes the `(` at `open`, if any.
    fn matching_paren(&self, open: usize) -> Option<usize> {
        let mut depth = 0usize;
        for (i, &t) in self.ty.iter().enumerate().skip(open) {
            match t {
                Ty::LPar => depth += 1,
                Ty::RPar => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return Some(i);
                    }
                }
                _ => {}
            }
        }
        None
    }

    fn last_token(&self) -> Ty {
        let mut i = self.pos;
        while i > 0 {
            i -= 1;
            if !Self::is_trivia(self.ty[i]) {
                return self.ty[i];
            }
        }
        Ty::Eof
    }

    fn mark(&self) -> Mark {
        Mark {
            pos: self.pos,
            notes: self.notes.len(),
        }
    }

    fn rollback(&mut self, m: Mark) {
        self.pos = m.pos;
        self.notes.truncate(m.notes);
    }

    fn remap(&mut self, t: Ty) {
        if !self.eof() {
            self.ty[self.pos] = t;
        }
    }

    fn note(&mut self, n: Note) {
        self.notes.push(n);
    }

    /// Count a level of nesting, and give up when it goes too deep.
    fn enter(&mut self) -> bool {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            self.stopped = true;
        }
        !self.stopped
    }

    fn leave(&mut self) {
        self.depth -= 1;
    }

    // `AbstractKotlinParsing`

    fn at_exact(&self, t: Ty) -> bool {
        self.tt() == t
    }

    fn at_eol(&self) -> bool {
        self.eof() || self.tt() == Ty::Semi || self.newline_before()
    }

    fn at(&mut self, t: Ty) -> bool {
        let cur = self.tt();
        if cur == t {
            return true;
        }
        if let Ty::Soft(k) = t
            && cur == Ty::Ident
            && soft_keyword(self.token_text()) == Some(k)
        {
            self.remap(t);
            return true;
        }
        if t == Ty::Ident && matches!(cur, Ty::Soft(_)) {
            self.remap(Ty::Ident);
            return true;
        }
        false
    }

    fn at_set_exact(&self, s: Set) -> bool {
        (s.has)(self.tt()) || (s.eol && self.at_eol())
    }

    fn at_set(&mut self, s: Set) -> bool {
        if self.at_set_exact(s) {
            return true;
        }
        let cur = self.tt();
        if cur == Ty::Ident {
            if let Some(k) = soft_keyword(self.token_text())
                && (s.has)(Ty::Soft(k))
            {
                self.remap(Ty::Soft(k));
                return true;
            }
        } else if (s.has)(Ty::Ident) && matches!(cur, Ty::Soft(_)) {
            self.remap(Ty::Ident);
            return true;
        }
        false
    }

    fn expect(&mut self, t: Ty) -> bool {
        if self.at(t) {
            self.advance();
            return true;
        }
        if t == Ty::Ident && self.token_text() == "`" {
            self.advance();
        }
        false
    }

    fn expect_or(&mut self, t: Ty, recovery: Option<Set>) -> bool {
        if self.expect(t) {
            return true;
        }
        self.error_with_recovery(recovery);
        false
    }

    /// Whether `errorWithRecovery` stops at the current token rather
    /// than skipping it.
    fn recovers_at(&self, s: Set) -> bool {
        let t = self.tt();
        (s.has)(t)
            || t == Ty::LBrace
            || t == Ty::RBrace
            || (s.eol && (self.eof() || t == Ty::Semi || self.newline_before()))
    }

    fn error_with_recovery(&mut self, recovery: Option<Set>) {
        if let Some(s) = recovery
            && !self.recovers_at(s)
        {
            self.advance();
        }
    }

    /// `errorWithRecovery` with the union of two sets.
    fn error_with_recovery_either(&mut self, a: Set, b: Option<Set>) {
        if !self.recovers_at(a) && !b.is_some_and(|b| self.recovers_at(b)) {
            self.advance();
        }
    }

    fn consume_if(&mut self, t: Ty) -> bool {
        if self.at(t) {
            self.advance();
            return true;
        }
        false
    }

    fn skip_until(&mut self, s: Set) {
        while !self.eof() && !(s.has)(self.tt()) && !(s.eol && self.at_eol()) {
            self.advance();
        }
    }

    fn error_until(&mut self, s: Set) {
        self.skip_until(s);
    }

    // `KotlinParsing`

    fn parse_script(&mut self) {
        self.parse_preamble();
        // The compiler gives up on a script after a `}` that closes
        // nothing, and reads the rest as errors. We go on after it, so
        // that one stray `}` doesn't take the colors of a file that is
        // being edited.
        loop {
            self.parse_statements(true);
            if self.eof() {
                break;
            }
            self.advance();
        }
    }

    fn parse_preamble(&mut self) {
        let first = self.mark();
        self.parse_annotations(Ann::FileBeforePackage);
        self.parse_modifier_list(EMPTY);
        if self.at(Ty::Kw(K::Package)) {
            self.advance();
            self.parse_package_name();
            self.consume_if(Ty::Semi);
        } else {
            self.rollback(first);
            self.parse_annotations(Ann::FileWhenPackageOmitted);
        }
        self.parse_import_directives();
    }

    fn parse_package_name(&mut self) {
        let mut simple = true;
        loop {
            if self.newline_before() {
                self.error_with_recovery(Some(PACKAGE_NAME_RECOVERY_SET));
                break;
            }
            if self.at(Ty::Dot) {
                self.advance();
                continue;
            }
            let found = self.expect_or(Ty::Ident, Some(PACKAGE_NAME_RECOVERY_SET));
            if self.at(Ty::Dot) {
                self.advance();
                if !(simple && !found) {
                    simple = false;
                }
            } else {
                break;
            }
        }
    }

    fn parse_import_directives(&mut self) {
        while self.at(Ty::Soft(S::Import)) {
            self.parse_import_directive();
        }
    }

    fn parse_import_directive(&mut self) {
        self.advance();
        if self.newline_before() {
            return;
        }
        if !self.at(Ty::Ident) {
            self.skip_until(EOL_OR_SEMICOLON);
            self.consume_if(Ty::Semi);
            return;
        }
        self.advance();
        while self.at(Ty::Dot) && self.lookahead(1) != Ty::Mul {
            self.advance();
            if self.newline_before() {
                return;
            }
            self.expect_or(Ty::Ident, Some(IMPORT_RECOVERY_SET));
        }
        if self.at(Ty::Dot) {
            self.advance();
            self.advance();
            if self.at(Ty::Kw(K::As)) {
                self.advance();
                if self.newline_before() {
                    return;
                }
                self.consume_if(Ty::Ident);
            }
        }
        if self.at(Ty::Kw(K::As)) {
            self.advance();
            if self.newline_before() {
                return;
            }
            self.expect_or(Ty::Ident, Some(SEMICOLON_SET));
        }
        self.consume_if(Ty::Semi);
    }

    fn parse_common_declaration(
        &mut self,
        detector: &Detector,
        name_mode: NameMode,
        decl_mode: DeclMode,
    ) -> bool {
        match self.tt() {
            Ty::Kw(K::Class | K::Interface) => {
                self.parse_class(detector.is_enum, true);
                true
            }
            Ty::Kw(K::Fun) => {
                self.parse_function(false);
                true
            }
            Ty::Kw(K::Val | K::Var) => {
                self.parse_property(decl_mode);
                true
            }
            Ty::LPar | Ty::LBracket => {
                if matches!(self.lookahead(1), Ty::Kw(K::Val | K::Var)) {
                    self.parse_property(decl_mode);
                    true
                } else {
                    false
                }
            }
            Ty::Kw(K::Typealias) => {
                self.parse_type_alias();
                true
            }
            Ty::Kw(K::Object) => {
                self.parse_object(name_mode);
                true
            }
            Ty::Ident if detector.is_enum && decl_mode.enum_soft_keyword() => {
                self.parse_class(true, false);
                true
            }
            _ => false,
        }
    }

    fn parse_modifier_list(&mut self, no_modifiers_before: Set) -> bool {
        self.do_parse_modifier_list(
            None,
            MODIFIER_KEYWORDS,
            Ann::Default,
            no_modifiers_before,
            Local::No,
        )
    }

    fn parse_modifier_list_detect(&mut self, detector: &mut Detector, local: Local) -> bool {
        self.do_parse_modifier_list(
            Some(detector),
            MODIFIER_KEYWORDS,
            Ann::Default,
            EMPTY,
            local,
        )
    }

    fn parse_annotations_list(&mut self, no_modifiers_before: Set) {
        self.do_parse_modifier_list(None, EMPTY, Ann::Default, no_modifiers_before, Local::No);
    }

    fn parse_function_type_value_parameter_modifier_list(&mut self) {
        self.do_parse_modifier_list(
            None,
            RESERVED_VALUE_PARAMETER_MODIFIER_KEYWORDS,
            Ann::None,
            NO_MODIFIER_BEFORE_FOR_VALUE_PARAMETER,
            Local::No,
        );
    }

    fn parse_type_modifier_list(&mut self) {
        self.do_parse_modifier_list(
            None,
            TYPE_MODIFIER_KEYWORDS,
            Ann::TypeContext,
            EMPTY,
            Local::No,
        );
    }

    fn parse_type_argument_modifier_list(&mut self) {
        self.do_parse_modifier_list(
            None,
            TYPE_ARGUMENT_MODIFIER_KEYWORDS,
            Ann::None,
            COMMA_COLON_GT_SET,
            Local::No,
        );
    }

    fn do_parse_modifier_list(
        &mut self,
        mut detector: Option<&mut Detector>,
        keywords: Set,
        mode: Ann,
        no_modifiers_before: Set,
        local: Local,
    ) -> bool {
        !self.do_parse_modifier_list_body(&mut detector, keywords, mode, no_modifiers_before, local)
    }

    fn do_parse_modifier_list_body(
        &mut self,
        detector: &mut Option<&mut Detector>,
        keywords: Set,
        mode: Ann,
        no_modifiers_before: Set,
        local: Local,
    ) -> bool {
        let mut empty = true;
        while !self.eof() {
            if self.at(Ty::At) && mode.allow_annotations() {
                let before = self.mark();
                let parsed = self.parse_annotation_or_list(mode);
                if !parsed && !mode.significant_whitespace() {
                    self.rollback(before);
                    let new_mode = if mode.allow_context() {
                        Ann::Significant
                    } else {
                        Ann::SignificantNoContext
                    };
                    self.do_parse_modifier_list_body(
                        detector,
                        keywords,
                        new_mode,
                        no_modifiers_before,
                        local,
                    );
                    empty = false;
                    break;
                }
            } else if self.at(Ty::Soft(S::Context))
                && mode.allow_context()
                && self.lookahead(1) == Ty::LPar
            {
                let m = self.mark();
                let close = self.matching_paren(self.base_lookahead(1).1);
                let ok = self.parse_context_parameter_or_receiver_list(false);
                let give_up = match local {
                    Local::No => false,
                    Local::Yes => !ok,
                    Local::ScriptTopLevel => !ok && self.prev_index() != close,
                };
                if give_up {
                    self.rollback(m);
                    break;
                }
            } else if self.try_parse_modifier(detector, no_modifiers_before, keywords) {
            } else {
                break;
            }
            empty = false;
        }
        empty
    }

    fn try_parse_modifier(
        &mut self,
        detector: &mut Option<&mut Detector>,
        no_modifiers_before: Set,
        keywords: Set,
    ) -> bool {
        let m = self.mark();
        if self.at_set(keywords) {
            let la = self.lookahead(1);
            if self.at(Ty::Kw(K::Fun)) && la != Ty::Kw(K::Interface) {
                self.rollback(m);
                return false;
            }
            if la != Ty::Eof && !(no_modifiers_before.has)(la) {
                let t = self.tt();
                if let Some(d) = detector {
                    match t {
                        Ty::Soft(S::Enum) => d.is_enum = true,
                        Ty::Soft(S::Companion) => d.companion = true,
                        _ => {}
                    }
                }
                self.advance();
                return true;
            }
        }
        self.rollback(m);
        false
    }

    fn parse_context_parameter_or_receiver_list(&mut self, in_function_type: bool) -> bool {
        self.advance();
        if self.lookahead(1) == Ty::RPar {
            self.advance();
            self.advance();
            return false;
        }
        self.value_parameter_loop(in_function_type, CONTEXT_PARAMETERS_FOLLOW_SET, |p| {
            p.parse_value_parameter_or_type_ref(in_function_type)
        })
    }

    fn parse_value_parameter_or_type_ref(&mut self, in_function_type: bool) -> bool {
        if self.parse_value_parameter_impl(true, true) {
            return true;
        }
        if !in_function_type && self.is_at_label_definition_or_missing_identifier() {
            self.parse_label_definition();
        }
        self.parse_type_ref();
        in_function_type
    }

    fn parse_annotations(&mut self, mode: Ann) -> bool {
        if !self.parse_annotation_or_list(mode) {
            return false;
        }
        while self.parse_annotation_or_list(mode) {}
        true
    }

    fn parse_annotation_or_list(&mut self, mode: Ann) -> bool {
        if !self.at(Ty::At) {
            return false;
        }
        let next_raw = self.raw(1);
        let mut token = next_raw;
        let mut targeted = false;
        if (next_raw == Ty::Ident || (ANNOTATION_TARGETS.has)(next_raw))
            && self.lookahead(2) == Ty::Colon
        {
            token = self.lookahead(3);
            targeted = true;
        } else if self.lookahead(1) == Ty::Colon {
            targeted = true;
            token = self.lookahead(2);
        }
        if token == Ty::Ident {
            return self.parse_annotation(mode);
        }
        if token == Ty::LBracket {
            return self.parse_annotation_list(mode);
        }
        if targeted {
            if self.lookahead(1) == Ty::Colon {
                self.advance_n(2);
            } else {
                self.advance_n(3);
            }
        } else {
            self.advance();
        }
        true
    }

    fn parse_annotation_list(&mut self, mode: Ann) -> bool {
        let m = self.mark();
        self.disable_newlines();
        self.note(Note::Attribute(self.pos));
        self.advance();
        if !self.parse_annotation_target_if_needed(mode) {
            self.rollback(m);
            self.restore_newlines();
            return false;
        }
        self.advance();
        if self.at(Ty::Ident) || self.at(Ty::At) {
            while self.at(Ty::Ident) || self.at(Ty::At) {
                if self.at(Ty::At) {
                    self.advance();
                    continue;
                }
                self.parse_annotation(Ann::Default);
                while self.at(Ty::Comma) {
                    self.advance();
                }
            }
        }
        self.expect(Ty::RBracket);
        self.restore_newlines();
        true
    }

    fn parse_annotation_target_if_needed(&mut self, mode: Ann) -> bool {
        if self.at(Ty::Colon) {
            self.advance();
            return true;
        }
        let target = if self.at_set(ANNOTATION_TARGETS) {
            Some(self.tt())
        } else {
            None
        };
        if mode == Ann::FileWhenPackageOmitted
            && !(target == Some(Ty::Soft(S::File)) && self.lookahead(1) == Ty::Colon)
        {
            return false;
        }
        if self.lookahead(1) == Ty::Colon && target.is_none() && self.at(Ty::Ident) {
            self.advance();
            self.advance();
            return true;
        }
        match target {
            None if mode.is_file() => self.parse_annotation_target(Ty::Soft(S::File)),
            Some(t) => self.parse_annotation_target(t),
            None => {}
        }
        true
    }

    fn parse_annotation_target(&mut self, keyword: Ty) {
        if self.at(keyword) {
            self.note(Note::Attribute(self.pos));
            self.advance();
        }
        if self.at(Ty::Colon) {
            self.note(Note::Attribute(self.pos));
            self.advance();
        } else {
            self.error_with_recovery(Some(IDENTIFIER_RBRACKET_LBRACKET_SET));
        }
    }

    fn parse_annotation(&mut self, mode: Ann) -> bool {
        let m = self.mark();
        let at_at = self.at(Ty::At);
        if at_at {
            self.note(Note::Attribute(self.pos));
            self.advance();
        }
        if at_at && !self.parse_annotation_target_if_needed(mode) {
            self.rollback(m);
            return false;
        }
        self.parse_user_type(true);
        self.parse_type_argument_list();
        if self.at(Ty::LPar)
            && !matches!(self.lookahead(1), Ty::Kw(K::Val | K::Var))
            && !(Self::is_trivia(self.raw(-1)) && mode.significant_whitespace())
        {
            self.parse_value_argument_list();
            if mode.type_context() && (self.last_token() != Ty::RPar || self.at(Ty::Arrow)) {
                return false;
            }
        }
        true
    }

    /// `parseClassOrObject`, without what only changes the errors.
    fn parse_class_or_object(
        &mut self,
        name_mode: NameMode,
        enum_class: bool,
        expect_kind_keyword: bool,
    ) {
        if expect_kind_keyword {
            self.advance();
        }
        if name_mode == NameMode::Required {
            self.expect_or(Ty::Ident, Some(CLASS_NAME_RECOVERY_SET));
        } else if self.at(Ty::Ident) {
            self.advance();
        }
        self.parse_type_parameter_list(TYPE_PARAMETER_GT_RECOVERY_SET);
        let before_modifiers = self.mark();
        let has_modifiers = self.parse_modifier_list(EMPTY);
        if has_modifiers && !self.at_set(LPAR_LBRACE_COLON_CONSTRUCTOR_KEYWORD_SET) {
            self.rollback(before_modifiers);
            return;
        }
        if self.at(Ty::Soft(S::Constructor)) {
            self.advance();
        }
        if self.at(Ty::LPar) {
            self.parse_value_parameter_list(false, true, LBRACE_RBRACE_SET);
        }
        if self.at(Ty::Colon) {
            self.advance();
            self.parse_delegation_specifier_list();
        }
        self.parse_type_constraints_guarded();
        if self.at(Ty::LBrace) {
            if enum_class {
                self.parse_enum_class_body();
            } else {
                self.parse_class_body();
            }
        }
    }

    fn parse_class(&mut self, enum_class: bool, expect_kind_keyword: bool) {
        self.parse_class_or_object(NameMode::Required, enum_class, expect_kind_keyword);
    }

    fn parse_object(&mut self, name_mode: NameMode) {
        self.parse_class_or_object(name_mode, false, true);
    }

    fn parse_enum_class_body(&mut self) {
        if !self.at(Ty::LBrace) {
            return;
        }
        if !self.enter() {
            self.leave();
            return;
        }
        self.enable_newlines();
        self.advance();
        self.parse_enum_entries();
        self.parse_members();
        self.expect(Ty::RBrace);
        self.restore_newlines();
        self.leave();
    }

    fn parse_enum_entries(&mut self) -> bool {
        while !self.eof() && !self.at(Ty::RBrace) {
            match self.parse_enum_entry() {
                EnumEntry::Failed => {
                    if self.at(Ty::Semi) {
                        self.advance();
                        return true;
                    }
                    return false;
                }
                EnumEntry::NoDelimiter => return false,
                EnumEntry::Comma => {}
                EnumEntry::Semicolon => return true,
            }
        }
        false
    }

    fn parse_enum_entry(&mut self) -> EnumEntry {
        let m = self.mark();
        self.parse_modifier_list(COMMA_SEMICOLON_RBRACE_SET);
        if !self.at_set(SOFT_KEYWORDS_AT_MEMBER_START) && self.at(Ty::Ident) {
            self.advance();
            if self.at(Ty::LPar) {
                self.parse_value_argument_list();
            }
            if self.at(Ty::LBrace) {
                self.parse_class_body();
            }
            let comma = self.at(Ty::Comma);
            if comma {
                self.advance();
            }
            let semicolon = self.at(Ty::Semi);
            if semicolon {
                self.advance();
            }
            if semicolon {
                EnumEntry::Semicolon
            } else if comma {
                EnumEntry::Comma
            } else {
                EnumEntry::NoDelimiter
            }
        } else {
            self.rollback(m);
            EnumEntry::Failed
        }
    }

    fn parse_class_body(&mut self) {
        if !self.enter() {
            self.leave();
            return;
        }
        self.enable_newlines();
        if self.expect(Ty::LBrace) {
            self.parse_members();
            self.expect(Ty::RBrace);
        }
        self.restore_newlines();
        self.leave();
    }

    fn parse_members(&mut self) {
        while !self.eof() && !self.at(Ty::RBrace) {
            let before = self.pos;
            self.parse_member_declaration();
            if self.pos == before {
                self.advance();
            }
        }
    }

    fn parse_member_declaration(&mut self) {
        if self.at(Ty::Semi) {
            self.advance();
            return;
        }
        let companion_block = self.at(Ty::Soft(S::Companion)) && self.lookahead(1) == Ty::LBrace;
        let mut detector = Detector::default();
        self.parse_modifier_list_detect(&mut detector, Local::No);
        let found = if companion_block {
            self.parse_class_body();
            true
        } else {
            self.parse_member_declaration_rest(&detector)
        };
        if !found {
            self.error_with_recovery(Some(EMPTY));
        }
    }

    fn parse_member_declaration_rest(&mut self, detector: &Detector) -> bool {
        let name_mode = if detector.companion {
            NameMode::Allowed
        } else {
            NameMode::Required
        };
        if self.parse_common_declaration(detector, name_mode, DeclMode::Member) {
            return true;
        }
        if self.at(Ty::Soft(S::Init)) {
            self.advance();
            if self.at(Ty::LBrace) {
                self.parse_block();
            }
            true
        } else if self.at(Ty::Soft(S::Constructor)) {
            self.parse_secondary_constructor();
            true
        } else if self.at(Ty::LBrace) {
            self.parse_block();
            true
        } else {
            false
        }
    }

    fn parse_secondary_constructor(&mut self) {
        self.advance();
        if self.at(Ty::LPar) {
            self.parse_value_parameter_list(false, true, VALUE_ARGS_RECOVERY_SET);
        } else {
            self.error_with_recovery(Some(VALUE_ARGS_RECOVERY_COLON_SET));
        }
        if self.at(Ty::Colon) {
            self.advance();
            if self.at(Ty::Kw(K::This)) || self.at(Ty::Kw(K::Super)) {
                self.advance();
                self.parse_value_argument_list();
            } else {
                let mut before = None;
                if !self.at(Ty::LPar) {
                    before = Some(self.mark());
                    self.advance();
                }
                self.parse_value_argument_list();
                if let Some(b) = before
                    && !self.at(Ty::LBrace)
                {
                    self.rollback(b);
                }
            }
        }
        if self.at(Ty::LBrace) {
            self.parse_block();
        }
    }

    fn parse_type_alias(&mut self) {
        self.advance();
        self.expect_or(
            Ty::Ident,
            Some(LT_EQ_SEMICOLON_TOP_LEVEL_DECLARATION_FIRST_SET),
        );
        self.parse_type_parameter_list(TYPE_PARAMETER_GT_RECOVERY_SET);
        if self.at(Ty::Soft(S::Where)) {
            self.parse_type_constraints();
        }
        self.expect_or(Ty::Eq, Some(TOP_LEVEL_DECLARATION_FIRST_SEMICOLON_SET));
        self.parse_type_ref();
        self.consume_if(Ty::Semi);
    }

    fn parse_property(&mut self, mode: DeclMode) {
        let short_form = self.at(Ty::Kw(K::Val)) || self.at(Ty::Kw(K::Var));
        if short_form {
            self.advance();
        }
        let _ =
            self.at(Ty::Lt) && self.parse_type_parameter_list(IDENTIFIER_EQ_COLON_SEMICOLON_SET);
        self.disable_joining();
        let receiver = self.parse_receiver_type(PROPERTY_NAME_FOLLOW_SET);
        let multi = self.at(Ty::LPar) || self.at(Ty::LBracket);
        let name_on_next_line = self.eof() || self.newline_before();
        let before_name = self.mark();
        if multi {
            let follow = if short_form {
                PROPERTY_NAME_FOLLOW_SET
            } else {
                DESTRUCTURING_PROPERTY_NAME_FOLLOW_SET
            };
            let multi_mode = if short_form {
                MultiMode::Short
            } else {
                MultiMode::Full
            };
            self.parse_multi_declaration_entry(
                follow,
                PROPERTY_NAME_FOLLOW_MULTI_DECLARATION_RECOVERY_SET,
                multi_mode,
            );
        } else {
            self.parse_function_or_property_name(
                PROPERTY_NAME_FOLLOW_SET,
                PROPERTY_NAME_FOLLOW_FUNCTION_OR_PROPERTY_RECOVERY_SET,
                true,
            );
        }
        self.restore_joining();
        let mut no_type = true;
        if self.at(Ty::Colon) {
            no_type = false;
            self.advance();
            self.parse_type_ref();
        }
        self.parse_type_constraints_guarded();
        if !self.parse_property_delegate_or_assignment()
            && name_on_next_line
            && no_type
            && !receiver
        {
            if !multi || short_form {
                self.rollback(before_name);
            }
            return;
        }
        if mode.accessors() {
            self.enable_newlines();
            let newline_with_semicolon = self.consume_if(Ty::Semi) && self.newline_before();
            self.restore_newlines();
            if !newline_with_semicolon {
                let mut read = [false; 3];
                while let Some(kind) = self.parse_property_component(&read) {
                    read[kind as usize] = true;
                }
                if !self.at_set(EOL_OR_SEMICOLON_RBRACE_SET) {
                    if self.last_token() != Ty::Semi {
                        self.error_until(PROPERTY_END_RECOVERY);
                    }
                } else {
                    self.consume_if(Ty::Semi);
                }
            }
        }
    }

    fn parse_property_delegate_or_assignment(&mut self) -> bool {
        // `by` turns into a keyword here, before `=` is tried.
        if self.at(Ty::Soft(S::By)) || self.at(Ty::Eq) {
            self.advance();
            self.parse_expression();
            true
        } else {
            false
        }
    }

    fn parse_multi_declaration_entry(&mut self, follow: Set, recovery: Set, mode: MultiMode) {
        self.disable_newlines();
        let parens = self.at(Ty::LPar);
        let closing = if parens { Ty::RPar } else { Ty::RBracket };
        self.advance();
        if !self.at_set(follow) {
            loop {
                if self.at(Ty::Comma) {
                    self.advance();
                } else if self.at(closing) {
                    break;
                }
                match mode {
                    MultiMode::Full => {
                        if self.at(Ty::Kw(K::Val)) || self.at(Ty::Kw(K::Var)) {
                            self.advance();
                        } else {
                            self.error_with_recovery(Some(recovery));
                        }
                    }
                    MultiMode::FullValOnly => {
                        if self.at(Ty::Kw(K::Val)) {
                            self.advance();
                        } else {
                            self.error_with_recovery(Some(recovery));
                        }
                    }
                    MultiMode::Short => {
                        self.parse_modifier_list(COMMA_RPAR_RBRACKET_COLON_EQ_SET);
                    }
                }
                self.expect_or(Ty::Ident, Some(recovery));
                if self.at(Ty::Colon) {
                    self.advance();
                    self.parse_type_ref_recovery(follow, true);
                }
                if self.at(Ty::Eq) && closing == Ty::RPar {
                    self.advance();
                    self.parse_simple_name_expression();
                }
                if !self.at(Ty::Comma) {
                    break;
                }
                self.advance();
                if self.at(closing) {
                    break;
                }
            }
        }
        self.expect_or(closing, Some(follow));
        self.restore_newlines();
    }

    fn parse_property_component(&mut self, read: &[bool; 3]) -> Option<Component> {
        let m = self.mark();
        self.parse_modifier_list(EMPTY);
        let kind = if self.at(Ty::Soft(S::Get)) {
            Component::Get
        } else if self.at(Ty::Soft(S::Set)) {
            Component::Set
        } else if self.at(Ty::Soft(S::Field)) {
            Component::Field
        } else {
            self.rollback(m);
            return None;
        };
        if read[kind as usize] {
            self.rollback(m);
            return None;
        }
        self.advance();
        if !self.at(Ty::LPar) && kind != Component::Field {
            if !self.at_set(ACCESSOR_FIRST_OR_PROPERTY_END) {
                self.error_until(ACCESSOR_BODY_RECOVERY);
            } else {
                return Some(kind);
            }
        }
        self.disable_newlines();
        if kind != Component::Field {
            self.expect_or(Ty::LPar, Some(RPAR_IDENTIFIER_COLON_LBRACE_EQ_SET));
            if kind == Component::Set {
                self.parse_modifier_list(COMMA_COLON_RPAR_SET);
                self.expect_or(Ty::Ident, Some(RPAR_COLON_LBRACE_EQ_SET));
                if self.at(Ty::Colon) {
                    self.advance();
                    self.parse_type_ref();
                }
                if self.at(Ty::Comma) {
                    self.advance();
                }
            }
            if !self.at(Ty::RPar) {
                self.error_until(SETTER_RPAR_RECOVERY);
            }
            if self.at(Ty::RPar) {
                self.advance();
            }
        }
        self.restore_newlines();
        if self.at(Ty::Colon) {
            self.advance();
            self.parse_type_ref();
        }
        if kind != Component::Field {
            self.parse_function_contract();
            self.parse_function_body();
        } else if self.at(Ty::Eq) {
            self.advance();
            self.parse_expression();
            self.consume_if(Ty::Semi);
        }
        Some(kind)
    }

    /// `parseFunction`. Returns false only when `fail_if_identifier_exists`
    /// and a name follows.
    fn parse_function(&mut self, fail_if_identifier_exists: bool) -> bool {
        self.advance();
        if self.at(Ty::RBrace) {
            return true;
        }
        let mut type_parameters = false;
        if self.at(Ty::Lt) {
            self.parse_type_parameter_list(LBRACKET_LBRACE_RBRACE_LPAR_SET);
            type_parameters = true;
        }
        self.disable_joining();
        let receiver = self.parse_receiver_type(FUNCTION_NAME_FOLLOW_SET);
        if self.at(Ty::Ident) && fail_if_identifier_exists {
            self.restore_joining();
            return false;
        }
        let _ = receiver;
        self.parse_function_or_property_name(
            FUNCTION_NAME_FOLLOW_SET,
            FUNCTION_NAME_RECOVERY_SET,
            false,
        );
        self.restore_joining();
        if self.at(Ty::Lt) {
            let m = self.mark();
            self.parse_type_parameter_list(LPAR_VALUE_PARAMETERS_FOLLOW_SET);
            if type_parameters {
                let finish = self.pos;
                self.rollback(m);
                // `advance(finishIndex - rawTokenIndex())` counts raw
                // tokens, white space included, but advances over that
                // many real ones.
                let n = finish - self.pos;
                self.advance_n(n);
            }
        }
        if self.at(Ty::LPar) {
            self.parse_value_parameter_list(false, false, VALUE_PARAMETERS_FOLLOW_SET);
        }
        if self.at(Ty::Colon) {
            self.advance();
            self.parse_type_ref();
        }
        let contract = self.parse_function_contract();
        self.parse_type_constraints_guarded();
        if !contract {
            self.parse_function_contract();
        }
        if self.at(Ty::Semi) {
            self.advance();
        } else if self.at(Ty::Eq) || self.at(Ty::LBrace) {
            self.parse_function_body();
        }
        true
    }

    fn parse_receiver_type(&mut self, name_follow: Set) -> bool {
        let annotations = self.mark();
        let present = self.parse_annotations(Ann::Default);
        let last_dot = self.last_dot_after_receiver();
        if present && last_dot.is_some() {
            self.rollback(annotations);
        }
        let Some(last_dot) = last_dot else {
            return false;
        };
        let (limit, truncated) = (self.limit, self.truncated);
        self.limit = last_dot.min(limit);
        self.truncated = true;
        self.parse_type_ref_inner(None, false);
        self.limit = limit;
        self.truncated = truncated;
        if self.at_set(RECEIVER_TYPE_TERMINATORS) {
            self.advance();
        } else {
            self.error_with_recovery(Some(name_follow));
        }
        true
    }

    /// `lastDotAfterReceiver`: the index of the `.` that ends the
    /// receiver type of a function or property, if there is one.
    fn last_dot_after_receiver(&mut self) -> Option<usize> {
        let lpar = self.at(Ty::LPar);
        let m = self.mark();
        let mut opens: Vec<Ty> = Vec::new();
        let (mut angles, mut braces, mut parens, mut brackets) = (0i32, 0i32, 0i32, 0i32);
        let mut last = None;
        while !self.eof() {
            let top = angles == 0 && brackets == 0 && braces == 0 && parens == 0;
            let looked_for = top && self.at_set(RECEIVER_TYPE_TERMINATORS);
            if lpar {
                // `FirstBefore`.
                if looked_for {
                    last = Some(self.pos);
                    break;
                }
                let stop = top
                    && (self.at_set(DEFINITELY_OUT_OF_RECEIVER)
                        || (!self.at(Ty::Quest) && !self.at(Ty::LPar) && !self.at(Ty::RPar)));
                if stop {
                    break;
                }
            } else {
                // `LastBefore`.
                if looked_for {
                    last = Some(self.pos);
                }
                let stop = if top && (self.at_set(DEFINITELY_OUT_OF_RECEIVER) || self.at(Ty::LPar))
                {
                    true
                } else if top && self.at(Ty::Ident) {
                    let la = self.lookahead(1);
                    !matches!(la, Ty::Lt | Ty::Dot | Ty::SafeAccess | Ty::Quest)
                } else {
                    false
                };
                if stop && top {
                    break;
                }
            }
            match self.tt() {
                Ty::LPar => {
                    parens += 1;
                    opens.push(Ty::LPar);
                }
                Ty::Lt => {
                    angles += 1;
                    opens.push(Ty::Lt);
                }
                Ty::LBrace => {
                    braces += 1;
                    opens.push(Ty::LBrace);
                }
                Ty::LBracket => {
                    brackets += 1;
                    opens.push(Ty::LBracket);
                }
                Ty::RPar => {
                    parens -= 1;
                    let _ = opens.pop();
                }
                Ty::Gt => angles -= 1,
                Ty::RBrace => braces -= 1,
                Ty::RBracket => brackets -= 1,
                _ => {}
            }
            self.advance();
        }
        self.rollback(m);
        last
    }

    fn parse_function_or_property_name(&mut self, follow: Set, recovery: Set, name_required: bool) {
        if !name_required && self.at_set(follow) {
            return;
        }
        if self.expect(Ty::Ident) {
            return;
        }
        self.error_with_recovery(Some(recovery));
    }

    fn parse_function_body(&mut self) {
        if self.at(Ty::LBrace) {
            self.parse_block();
        } else if self.at(Ty::Eq) {
            self.advance();
            self.parse_expression();
            self.consume_if(Ty::Semi);
        }
    }

    fn parse_block(&mut self) {
        if !self.enter() {
            self.leave();
            return;
        }
        self.enable_newlines();
        self.expect(Ty::LBrace);
        self.parse_statements(false);
        self.expect(Ty::RBrace);
        self.restore_newlines();
        self.leave();
    }

    fn parse_delegation_specifier_list(&mut self) {
        loop {
            if self.at(Ty::Comma) {
                self.advance();
                continue;
            }
            self.parse_delegation_specifier();
            if !self.at(Ty::Comma) {
                break;
            }
            self.advance();
        }
    }

    fn parse_delegation_specifier(&mut self) {
        self.parse_type_ref();
        if self.at(Ty::Soft(S::By)) {
            self.advance();
            let outer = self.by_clause.replace(0);
            self.parse_expression();
            self.by_clause = outer;
        } else if self.at(Ty::LPar) {
            self.parse_value_argument_list();
        }
    }

    fn parse_type_parameter_list(&mut self, recovery: Set) -> bool {
        if !self.at(Ty::Lt) {
            return false;
        }
        self.disable_newlines();
        self.advance();
        loop {
            if self.at(Ty::Comma) {
                self.advance();
            }
            self.parse_type_parameter();
            if !self.at(Ty::Comma) {
                break;
            }
            self.advance();
            if self.at(Ty::Gt) {
                break;
            }
        }
        self.expect_or(Ty::Gt, Some(recovery));
        self.restore_newlines();
        true
    }

    fn parse_type_constraints_guarded(&mut self) {
        self.parse_type_constraints();
    }

    fn parse_type_constraints(&mut self) -> bool {
        if self.at(Ty::Soft(S::Where)) {
            self.advance();
            loop {
                if self.at(Ty::Comma) {
                    self.advance();
                }
                self.parse_type_constraint();
                if !self.at(Ty::Comma) {
                    break;
                }
                self.advance();
            }
            return true;
        }
        false
    }

    fn parse_type_constraint(&mut self) {
        self.parse_annotations(Ann::Default);
        self.expect_or(
            Ty::Ident,
            Some(COLON_COMMA_LBRACE_RBRACE_TYPE_REF_FIRST_SET),
        );
        self.expect_or(Ty::Colon, Some(LBRACE_RBRACE_TYPE_REF_FIRST_SET));
        self.parse_type_ref();
    }

    fn parse_function_contract(&mut self) -> bool {
        if self.at(Ty::Soft(S::Contract)) {
            self.advance();
            self.expect(Ty::LBracket);
            self.enable_newlines();
            loop {
                if self.at(Ty::Comma) {
                    self.advance();
                }
                if self.at(Ty::RBracket) {
                    break;
                }
                self.parse_expression();
                if !self.at(Ty::Comma) {
                    break;
                }
                self.advance();
            }
            self.expect(Ty::RBracket);
            self.restore_newlines();
            return true;
        }
        false
    }

    fn parse_type_parameter(&mut self) {
        if self.at_set(TYPE_PARAMETER_GT_RECOVERY_SET) {
            return;
        }
        self.parse_modifier_list(GT_COMMA_COLON_SET);
        self.expect_or(Ty::Ident, Some(EMPTY));
        if self.at(Ty::Colon) {
            self.advance();
            self.parse_type_ref();
        }
    }

    fn parse_type_ref(&mut self) {
        self.parse_type_ref_inner(None, true);
    }

    fn parse_type_ref_recovery(&mut self, extra: Set, intersections: bool) {
        self.parse_type_ref_inner(Some(extra), intersections);
    }

    fn parse_type_ref_inner(&mut self, extra: Option<Set>, intersections: bool) {
        if !self.enter() {
            self.leave();
            return;
        }
        self.parse_type_ref_contents(extra, intersections);
        self.leave();
    }

    fn parse_type_ref_contents(&mut self, extra: Option<Set>, intersections: bool) {
        self.parse_type_modifier_list();
        let la = self.lookahead(1);
        let la2 = self.lookahead(2);
        let mut type_before_dot = true;
        let context = self.at(Ty::Soft(S::Context)) && la == Ty::LPar;
        let mut function_type = false;
        if context {
            self.parse_context_parameter_or_receiver_list(true);
        }
        if self.at(Ty::Ident)
            && !(la == Ty::Dot && la2 == Ty::Ident)
            && la != Ty::Lt
            && self.at(Ty::Soft(S::Dynamic))
        {
            self.advance();
        } else if self.at(Ty::Ident)
            || self.at(Ty::Kw(K::Package))
            || self.at_parenthesized_mutable(0)
        {
            self.parse_user_type(false);
        } else if self.at(Ty::LPar) {
            let m = self.mark();
            self.advance();
            self.parse_type_ref_contents(None, true);
            if self.at(Ty::RPar) && self.lookahead(1) != Ty::Arrow {
                self.advance();
            } else {
                self.rollback(m);
                self.parse_function_type();
                function_type = true;
            }
        } else {
            self.error_with_recovery_either(TYPE_RECOVERY, extra);
            type_before_dot = false;
        }
        self.disable_joining();
        while self.at(Ty::Quest) && self.raw(1) != Ty::Colon {
            self.advance();
        }
        self.restore_joining();
        let mut intersection = false;
        if intersections && self.at(Ty::And) {
            self.advance();
            self.parse_type_ref_inner(extra, true);
            intersection = true;
        }
        if type_before_dot && self.at(Ty::Dot) && !intersection && !function_type {
            self.advance();
            if self.at(Ty::LPar) {
                self.parse_function_type();
            }
            function_type = true;
        }
        if context && !function_type {
            self.error_with_recovery_either(TYPE_RECOVERY, extra);
        }
    }

    fn parse_user_type(&mut self, attribute: bool) {
        if self.at(Ty::Kw(K::Package)) {
            self.advance();
            self.expect_or(
                Ty::Dot,
                Some(set(|t| matches!(t, Ty::Ident | Ty::LBrace | Ty::RBrace))),
            );
        }
        loop {
            self.recover_on_parenthesized_word(0, "Mutable", true);
            let at = self.pos;
            if self.expect_or(Ty::Ident, Some(USER_TYPE_NAME_RECOVERY_SET)) {
                if attribute {
                    self.note(Note::Attribute(at));
                }
            } else {
                break;
            }
            self.parse_type_argument_list();
            if self.at(Ty::Excl) {
                self.advance();
            }
            if !self.at(Ty::Dot) {
                break;
            }
            if self.lookahead(1) == Ty::LPar && !self.at_parenthesized_mutable(1) {
                break;
            }
            if attribute {
                self.note(Note::Attribute(self.pos));
            }
            self.advance();
        }
    }

    fn at_parenthesized_mutable(&mut self, offset: usize) -> bool {
        self.recover_on_parenthesized_word(offset, "Mutable", false)
    }

    fn recover_on_parenthesized_word(&mut self, offset: usize, word: &str, consume: bool) -> bool {
        if self.lookahead(offset) == Ty::LPar
            && self.lookahead(offset + 1) == Ty::Ident
            && self.lookahead(offset + 2) == Ty::RPar
            && self.lookahead(offset + 3) == Ty::Ident
        {
            let m = self.mark();
            self.advance_n(offset);
            self.advance();
            if self.token_text() != word {
                self.rollback(m);
                return false;
            }
            self.advance();
            self.advance();
            if !consume {
                self.rollback(m);
            }
            return true;
        }
        false
    }

    fn parse_type_argument_list(&mut self) {
        if !self.at(Ty::Lt) {
            return;
        }
        self.try_parse_type_argument_list(None);
    }

    fn try_parse_type_argument_list(&mut self, extra: Option<Set>) -> bool {
        self.disable_newlines();
        self.advance();
        loop {
            self.recover_on_parenthesized_word(0, "out", true);
            self.parse_type_argument_modifier_list();
            if self.at(Ty::Mul) {
                self.advance();
            } else {
                self.parse_type_ref_inner(extra, true);
            }
            if !self.at(Ty::Comma) {
                break;
            }
            self.advance();
            if self.at(Ty::Gt) {
                break;
            }
        }
        let gt = self.at(Ty::Gt);
        if gt {
            self.advance();
        }
        self.restore_newlines();
        gt
    }

    fn parse_function_type(&mut self) {
        self.parse_value_parameter_list(true, true, EMPTY);
        self.expect_or(Ty::Arrow, Some(set(is_type_ref_first)));
        self.parse_type_ref();
    }

    fn parse_value_parameter_list(
        &mut self,
        function_type: bool,
        type_required: bool,
        recovery: Set,
    ) {
        self.disable_newlines();
        self.value_parameter_loop(function_type, recovery, |p| {
            if function_type {
                if !p.parse_value_parameter_impl(true, type_required) {
                    p.parse_function_type_value_parameter_modifier_list();
                    p.parse_type_ref();
                }
            } else {
                p.parse_value_parameter_impl(false, type_required);
            }
            true
        });
        self.restore_newlines();
    }

    fn value_parameter_loop(
        &mut self,
        function_type: bool,
        recovery: Set,
        mut parse_parameter: impl FnMut(&mut Self) -> bool,
    ) -> bool {
        self.advance();
        let mut no_error = true;
        if !self.at(Ty::RPar) && !self.at_set(recovery) {
            loop {
                if self.stopped {
                    break;
                }
                let before = self.pos;
                if self.at(Ty::RPar) {
                    break;
                }
                no_error = parse_parameter(self) && no_error;
                if self.at(Ty::Comma) {
                    self.advance();
                } else if self.at(Ty::Colon) {
                    if self.pos == before {
                        break;
                    }
                    continue;
                } else {
                    if !self.at(Ty::RPar) {
                        no_error = false;
                    }
                    let first = if function_type {
                        LAMBDA_VALUE_PARAMETER_FIRST
                    } else {
                        VALUE_PARAMETER_FIRST
                    };
                    if !self.at_set(first) {
                        break;
                    }
                    if before == self.pos {
                        break;
                    }
                }
            }
        }
        self.expect_or(Ty::RPar, Some(recovery)) && no_error
    }

    fn parse_value_parameter(&mut self, type_required: bool) {
        self.parse_value_parameter_impl(false, type_required);
    }

    fn parse_value_parameter_impl(
        &mut self,
        rollback_on_failure: bool,
        type_required: bool,
    ) -> bool {
        let m = self.mark();
        self.parse_modifier_list(NO_MODIFIER_BEFORE_FOR_VALUE_PARAMETER);
        if self.at(Ty::Kw(K::Var)) || self.at(Ty::Kw(K::Val)) {
            self.advance();
        }
        if !self.parse_function_parameter_rest(type_required) && rollback_on_failure {
            self.rollback(m);
            return false;
        }
        true
    }

    fn parse_function_parameter_rest(&mut self, type_required: bool) -> bool {
        let mut no_errors = true;
        if self.at(Ty::Comma) || self.at(Ty::RPar) {
            no_errors = false;
        } else if self.at(Ty::Ident) && self.lookahead(1) == Ty::Lt {
            no_errors = false;
            self.parse_type_ref();
        } else if self.at(Ty::Colon) {
            self.advance();
            self.parse_type_ref();
        } else {
            self.expect_or(Ty::Ident, Some(PARAMETER_NAME_RECOVERY_SET));
            if self.at(Ty::Colon) {
                self.advance();
                if self.at(Ty::Ident) && self.lookahead(1) == Ty::Colon {
                    return false;
                }
                self.parse_type_ref();
            } else if type_required {
                self.error_with_recovery(Some(PARAMETER_NAME_RECOVERY_SET));
                no_errors = false;
            }
        }
        if self.at(Ty::Eq) {
            self.advance();
            self.parse_expression();
        }
        no_errors
    }

    // `KotlinExpressionParsing`

    fn parse_expression(&mut self) {
        if !self.at_set(EXPRESSION_FIRST) {
            return;
        }
        self.parse_binary_expression(Prec::Assignment);
    }

    fn parse_binary_expression(&mut self, max: Prec) -> Prec {
        if !self.enter() {
            self.leave();
            return Prec::As;
        }
        self.parse_prefix_expression();
        let mut min = Prec::As;
        while !self.interrupted_with_newline() {
            let token = self.tt();
            let Some(next) = Prec::of(token) else {
                break;
            };
            if next > max || next < min {
                break;
            }
            if next == Prec::Infix && matches!(token, Ty::Soft(_)) {
                self.remap(Ty::Ident);
            }
            self.advance();
            match token {
                Ty::Kw(K::As) | Ty::AsSafe => {
                    self.parse_type_ref_inner(None, false);
                    min = Prec::As;
                }
                Ty::Kw(K::Is) | Ty::NotIs => {
                    self.parse_type_ref_inner(None, false);
                    min = Prec::InOrIs;
                }
                _ => {
                    min = self.parse_binary_expression(next.higher());
                }
            }
            if self.stopped {
                break;
            }
        }
        self.leave();
        min
    }

    fn parse_labeled_expression(&mut self) {
        self.parse_label_definition();
        self.parse_prefix_expression();
    }

    fn parse_prefix_expression(&mut self) {
        if !self.enter() {
            self.leave();
            return;
        }
        if self.at(Ty::At) {
            if !self.parse_local_declaration(false, false) {
                self.parse_annotations(Ann::Default);
                self.parse_prefix_expression();
            }
        } else {
            self.disable_joining();
            if self.is_at_label_definition_or_missing_identifier() {
                self.restore_joining();
                self.parse_labeled_expression();
            } else if self.at_set(set(|t| {
                matches!(
                    t,
                    Ty::Minus | Ty::Plus | Ty::MinusMinus | Ty::PlusPlus | Ty::Excl
                )
            })) {
                self.advance();
                self.restore_joining();
                self.parse_prefix_expression();
            } else {
                self.restore_joining();
                self.parse_postfix_expression();
            }
        }
        self.leave();
    }

    fn parse_double_colon_suffix(&mut self) -> bool {
        if !self.at(Ty::ColonColon) {
            return false;
        }
        self.advance();
        if self.at(Ty::Kw(K::Class)) {
            self.advance();
            return true;
        }
        self.parse_simple_name_expression();
        if self.at(Ty::Lt) {
            let m = self.mark();
            if !self.try_parse_type_argument_list(Some(TYPE_ARGUMENT_LIST_STOPPERS)) {
                self.rollback(m);
            }
        }
        if self.at(Ty::LPar) && !self.newline_before() {
            self.parse_call_suffix();
        }
        true
    }

    fn skip_question_marks_before_double_colon(&mut self) {
        if self.at(Ty::Quest) {
            let mut k = 1;
            while self.lookahead(k) == Ty::Quest {
                k += 1;
            }
            if self.lookahead(k) == Ty::ColonColon {
                self.advance_n(k);
            }
        }
    }

    fn parse_postfix_expression(&mut self) {
        let mut first = if self.at(Ty::ColonColon) {
            self.parse_double_colon_suffix()
        } else {
            self.parse_atomic_expression()
        };
        loop {
            if self.stopped || self.interrupted_with_newline() {
                break;
            } else if self.at(Ty::LBracket) {
                self.parse_collection(false);
            } else if self.parse_call_suffix() {
            } else if self.at(Ty::Dot) || self.at(Ty::SafeAccess) {
                self.advance();
                if !first {
                    first = self.parse_atomic_expression();
                    continue;
                }
                self.parse_selector_call_expression();
            } else if self.at_set(set(|t| {
                matches!(
                    t,
                    Ty::PlusPlus | Ty::MinusMinus | Ty::ExclExcl | Ty::Dot | Ty::SafeAccess
                )
            })) {
                self.advance();
            } else {
                self.skip_question_marks_before_double_colon();
                if !self.parse_double_colon_suffix() {
                    break;
                }
            }
        }
    }

    fn parse_call_suffix(&mut self) -> bool {
        if self.parse_call_with_closure() {
        } else if self.at(Ty::LPar) {
            self.parse_value_argument_list();
            self.parse_call_with_closure();
        } else if self.at(Ty::Lt) {
            let m = self.mark();
            if self.try_parse_type_argument_list(Some(TYPE_ARGUMENT_LIST_STOPPERS)) {
                if !self.newline_before() && self.at(Ty::LPar) {
                    self.parse_value_argument_list();
                }
                self.parse_call_with_closure();
            } else {
                self.rollback(m);
                return false;
            }
        } else {
            return false;
        }
        true
    }

    fn parse_selector_call_expression(&mut self) {
        self.parse_atomic_expression();
        if !self.newline_before() {
            self.parse_call_suffix();
        }
    }

    fn parse_call_with_closure(&mut self) -> bool {
        if self.by_clause == Some(0) {
            return false;
        }
        let mut success = false;
        while !self.stopped && self.parse_annotated_lambda(false) {
            success = true;
        }
        success
    }

    fn parse_annotated_lambda(&mut self, prefer_block: bool) -> bool {
        let m = self.mark();
        self.parse_annotations(Ann::Default);
        if self.is_at_label_definition_or_missing_identifier() {
            self.parse_label_definition();
        }
        if !self.at(Ty::LBrace) {
            self.rollback(m);
            return false;
        }
        self.parse_function_literal(prefer_block);
        true
    }

    fn is_at_label_definition_or_missing_identifier(&mut self) -> bool {
        (self.at(Ty::Ident) && self.raw(1) == Ty::At) || self.at(Ty::At)
    }

    fn parse_atomic_expression(&mut self) -> bool {
        let mut ok = true;
        match self.tt() {
            Ty::LPar => self.parse_parenthesized_expression(),
            Ty::LBracket => self.parse_collection(true),
            Ty::Kw(K::This) => self.parse_this_expression(),
            Ty::Kw(K::Super) => self.parse_super_expression(),
            Ty::Kw(K::Object) => self.parse_object(NameMode::Prohibited),
            Ty::Kw(K::Throw) => {
                self.advance();
                self.parse_expression();
            }
            Ty::Kw(K::Return) => self.parse_return(),
            Ty::Kw(K::Continue | K::Break) => {
                self.advance();
                self.parse_label_reference_with_no_whitespace();
            }
            Ty::Kw(K::If) => self.parse_if(),
            Ty::Kw(K::When) => self.parse_when(),
            Ty::Kw(K::Try) => self.parse_try(),
            Ty::Kw(K::For) => self.parse_for(),
            Ty::Kw(K::While) => {
                self.advance();
                self.parse_condition();
                self.parse_loop_body();
            }
            Ty::Kw(K::Do) => self.parse_do_while(),
            Ty::Ident => {
                if self.at(Ty::Soft(S::Context)) && self.lookahead(1) == Ty::LPar {
                    if self.parse_local_declaration(true, false) {
                        return true;
                    }
                    self.at(Ty::Ident);
                }
                self.parse_simple_name_expression();
            }
            Ty::LBrace => self.parse_function_literal(false),
            Ty::InterpPrefix | Ty::OpenQuote => self.parse_string_template(),
            Ty::Kw(K::True | K::False | K::Null) | Ty::Int | Ty::Char | Ty::Float => {
                self.advance();
            }
            Ty::Kw(K::Class | K::Interface | K::Fun | K::Val | K::Var | K::Typealias) => {
                let rollback = self.newline_before();
                if !self.parse_local_declaration(rollback, false) {
                    ok = false;
                }
            }
            _ => ok = false,
        }
        if !ok {
            self.error_with_recovery(Some(EXPRESSION_FOLLOW_TEMPLATE));
        }
        ok
    }

    fn parse_string_template(&mut self) {
        if self.at(Ty::InterpPrefix) {
            self.advance();
        }
        self.advance();
        while !self.eof() {
            if self.at(Ty::ClosingQuote) || self.at(Ty::Dangling) {
                break;
            }
            self.parse_string_template_element();
        }
        if self.at(Ty::Dangling) {
            self.advance();
        } else {
            self.expect(Ty::ClosingQuote);
        }
    }

    fn parse_string_template_element(&mut self) {
        if self.at(Ty::StrPart) || self.at(Ty::Escape) {
            self.advance();
        } else if self.at(Ty::ShortStart) {
            self.advance();
            if self.at(Ty::Kw(K::This)) {
                self.advance();
            } else if let Some(t) = keyword_text(self.token_text()) {
                // `KEYWORD_TEXTS` holds the names of the tokens, which are
                // their texts except for these three.
                self.remap(t);
                self.advance();
            } else {
                self.expect(Ty::Ident);
            }
        } else if self.at(Ty::LongStart) {
            self.advance();
            while !self.eof() {
                let before = self.pos;
                self.parse_expression();
                if self.at_exact(Ty::LongEnd) {
                    self.advance();
                    break;
                }
                if before == self.pos {
                    self.advance();
                }
            }
        } else {
            self.advance();
        }
    }

    fn parse_when(&mut self) {
        self.advance();
        self.disable_newlines();
        if self.at(Ty::LPar) {
            self.advance();
            let m = self.mark();
            self.parse_annotations_list(EQ_RPAR_SET);
            if self.at(Ty::Kw(K::Val)) || self.at(Ty::Kw(K::Var)) {
                self.parse_property(DeclMode::Local);
            } else {
                self.rollback(m);
                self.parse_expression();
            }
            self.expect(Ty::RPar);
        }
        self.restore_newlines();
        self.enable_newlines();
        if self.expect(Ty::LBrace) {
            while !self.eof() && !self.at(Ty::RBrace) {
                let before = self.pos;
                self.parse_when_entry();
                if self.pos == before {
                    self.advance();
                }
            }
            self.expect(Ty::RBrace);
        }
        self.restore_newlines();
    }

    fn parse_when_entry(&mut self) {
        if self.at(Ty::Kw(K::Else)) {
            self.advance();
            self.parse_when_entry_guard_or_suggest();
            if !self.at(Ty::Arrow) {
                self.error_until(WHEN_ARROW_RECOVERY);
            }
            if self.at(Ty::Arrow) {
                self.advance();
                if !self.at_set(WHEN_CONDITION_RECOVERY_SET) {
                    self.parse_control_structure_body();
                }
            } else if self.at(Ty::LBrace) {
                self.parse_control_structure_body();
            } else if !self.at_set(WHEN_CONDITION_RECOVERY_SET) {
                self.advance();
            }
        } else {
            self.parse_when_entry_not_else();
        }
        self.consume_if(Ty::Semi);
    }

    fn parse_when_entry_not_else(&mut self) {
        loop {
            while self.at(Ty::Comma) {
                self.advance();
            }
            self.parse_when_condition();
            if !self.at(Ty::Comma) {
                break;
            }
            self.advance();
            if self.at(Ty::Arrow) {
                break;
            }
        }
        self.parse_when_entry_guard_or_suggest();
        self.expect_or(Ty::Arrow, Some(WHEN_CONDITION_RECOVERY_SET));
        if !self.at_set(WHEN_CONDITION_RECOVERY_SET) {
            self.parse_control_structure_body();
        }
    }

    fn parse_when_condition(&mut self) {
        self.disable_newlines();
        match self.tt() {
            Ty::Kw(K::In) | Ty::NotIn => {
                self.advance();
                if !self.at_set(WHEN_CONDITION_RECOVERY_SET_WITH_ARROW) {
                    self.parse_expression();
                }
            }
            Ty::Kw(K::Is) | Ty::NotIs => {
                self.advance();
                if !self.at_set(WHEN_CONDITION_RECOVERY_SET_WITH_ARROW) {
                    self.parse_type_ref();
                }
            }
            Ty::RBrace | Ty::Kw(K::Else) | Ty::Arrow | Ty::Dot => {}
            _ => self.parse_expression(),
        }
        self.restore_newlines();
    }

    fn parse_when_entry_guard_or_suggest(&mut self) {
        if self.at(Ty::AndAnd) {
            self.error_until(ELSE_GUARD_RECOVERY);
        } else if self.at(Ty::Kw(K::If)) {
            self.advance();
            self.parse_expression();
        }
    }

    fn parse_collection(&mut self, can_be_empty: bool) {
        self.disable_newlines();
        self.advance();
        if can_be_empty || !self.at(Ty::RBracket) {
            loop {
                if self.at(Ty::RBracket) || self.stopped {
                    break;
                }
                self.parse_expression();
                if !self.at(Ty::Comma) {
                    break;
                }
                self.advance();
            }
        }
        self.expect(Ty::RBracket);
        self.restore_newlines();
    }

    fn parse_simple_name_expression(&mut self) {
        self.expect(Ty::Ident);
    }

    fn parse_local_declaration(
        &mut self,
        rollback_if_definitely_not_expression: bool,
        script: bool,
    ) -> bool {
        let m = self.mark();
        let mut detector = Detector::default();
        let local = if script {
            Local::ScriptTopLevel
        } else {
            Local::Yes
        };
        self.parse_modifier_list_detect(&mut detector, local);
        if self.parse_local_declaration_rest(
            &detector,
            rollback_if_definitely_not_expression,
            script,
        ) {
            true
        } else {
            self.rollback(m);
            false
        }
    }

    fn parse_local_declaration_rest(
        &mut self,
        detector: &Detector,
        fail_if_not_expression: bool,
        script: bool,
    ) -> bool {
        let keyword = self.tt();
        if fail_if_not_expression {
            if keyword != Ty::Kw(K::Fun) {
                return false;
            }
            return self.parse_function(true);
        }
        if keyword == Ty::Kw(K::Object) && matches!(self.lookahead(1), Ty::Colon | Ty::LBrace) {
            return false;
        }
        let mode = if script {
            DeclMode::ScriptTopLevel
        } else {
            DeclMode::Local
        };
        self.parse_common_declaration(detector, NameMode::Required, mode)
    }

    fn parse_function_literal(&mut self, prefer_block: bool) {
        if !self.enter() {
            self.leave();
            return;
        }
        self.enable_newlines();
        self.advance();
        let mut params = false;
        let token = self.tt();
        if token == Ty::Arrow {
            self.advance();
            params = true;
        } else if matches!(token, Ty::Ident | Ty::Colon | Ty::LPar | Ty::LBracket) {
            let m = self.mark();
            let next = self.lookahead(1);
            let prefer_params = matches!(next, Ty::Comma | Ty::Colon);
            self.parse_function_literal_parameter_list();
            params = if prefer_params {
                if self.at(Ty::Arrow) {
                    self.advance();
                    true
                } else if self.at(Ty::RBrace) {
                    true
                } else {
                    self.rollback(m);
                    false
                }
            } else if self.at(Ty::Arrow) {
                self.advance();
                true
            } else {
                self.rollback(m);
                false
            };
        }
        let _ = (params, prefer_block);
        self.parse_statements(false);
        self.expect(Ty::RBrace);
        self.restore_newlines();
        self.leave();
    }

    fn parse_function_literal_parameter_list(&mut self) {
        while !self.eof() {
            if self.at(Ty::Arrow) {
                break;
            }
            if self.at(Ty::Colon) {
            } else if self.at(Ty::LPar) || self.at(Ty::LBracket) {
                let mode = if self.lookahead(1) == Ty::Kw(K::Val) {
                    MultiMode::FullValOnly
                } else {
                    MultiMode::Short
                };
                self.parse_multi_declaration_entry(
                    LAMBDA_DESTRUCTURING_FOLLOW,
                    LAMBDA_DESTRUCTURING_RECOVERY,
                    mode,
                );
            } else {
                self.expect_or(Ty::Ident, Some(ARROW_SET));
            }
            if self.at(Ty::Colon) {
                self.advance();
                self.parse_type_ref_recovery(ARROW_COMMA_SET, true);
            }
            if self.at(Ty::Arrow) {
                break;
            } else if self.at(Ty::Comma) {
                self.advance();
            } else {
                break;
            }
        }
    }

    fn parse_statements(&mut self, script: bool) {
        while self.at(Ty::Semi) {
            self.advance();
        }
        while !self.eof() && !self.at(Ty::RBrace) {
            let before = self.pos;
            if !self.at_set(STATEMENT_FIRST) {
                self.advance();
            }
            if self.at_set(STATEMENT_FIRST) {
                self.parse_statement(script);
            }
            if self.at(Ty::Semi) {
                while self.at(Ty::Semi) {
                    self.advance();
                }
            } else if self.at(Ty::RBrace) {
                break;
            } else if !script
                && !self.newline_before()
                && !self.at_set(STATEMENT_NEW_LINE_QUICK_RECOVERY_SET)
            {
                self.error_until(STATEMENT_ERROR_UNTIL);
            }
            if self.pos == before {
                self.advance();
            }
        }
    }

    fn parse_statement(&mut self, script: bool) {
        if !self.parse_local_declaration(false, script) {
            if !self.at_set(EXPRESSION_FIRST) {
                self.advance();
            } else {
                self.parse_block_level_expression();
            }
        }
    }

    fn parse_block_level_expression(&mut self) {
        if !self.enter() {
            self.leave();
            return;
        }
        if self.at(Ty::At) {
            let m = self.mark();
            self.parse_annotations(Ann::Default);
            if !self.newline_before() {
                self.rollback(m);
                self.parse_expression();
            } else {
                self.parse_block_level_expression();
            }
        } else {
            self.parse_expression();
        }
        self.leave();
    }

    fn parse_do_while(&mut self) {
        self.advance();
        if !self.at(Ty::Kw(K::While)) {
            self.parse_loop_body();
        }
        if self.expect(Ty::Kw(K::While)) {
            self.parse_condition();
        }
    }

    fn parse_for(&mut self) {
        self.advance();
        if self.expect_or(Ty::LPar, Some(EXPRESSION_FIRST)) {
            self.disable_newlines();
            if !self.at(Ty::RPar) {
                if !self.at(Ty::Kw(K::In)) {
                    self.parse_modifier_list(IN_KEYWORD_R_PAR_COLON_SET);
                }
                if self.at(Ty::Kw(K::Val)) || self.at(Ty::Kw(K::Var)) {
                    self.advance();
                }
                if self.at(Ty::LPar) || self.at(Ty::LBracket) {
                    let mode = if self.lookahead(1) == Ty::Kw(K::Val) {
                        MultiMode::FullValOnly
                    } else {
                        MultiMode::Short
                    };
                    self.parse_multi_declaration_entry(
                        IN_KEYWORD_L_BRACE_SET,
                        IN_KEYWORD_L_BRACE_RECOVERY_SET,
                        mode,
                    );
                } else {
                    self.expect_or(Ty::Ident, Some(COLON_IN_KEYWORD_SET));
                    if self.at(Ty::Colon) {
                        self.advance();
                        self.parse_type_ref_recovery(IN_KEYWORD_SET, true);
                    }
                }
                if self.expect_or(Ty::Kw(K::In), Some(L_PAR_L_BRACE_R_PAR_SET)) {
                    self.parse_expression();
                }
            }
            if self.at(Ty::RPar) {
                self.advance();
            }
            self.restore_newlines();
        }
        self.parse_loop_body();
    }

    fn parse_control_structure_body(&mut self) {
        if !self.parse_annotated_lambda(true) {
            self.parse_block_level_expression();
        }
    }

    fn parse_loop_body(&mut self) {
        if !self.at(Ty::Semi) {
            self.parse_control_structure_body();
        }
    }

    fn parse_try(&mut self) {
        self.advance();
        self.parse_block();
        while self.at(Ty::Soft(S::Catch)) {
            self.advance();
            if !self.at_set(TRY_CATCH_RECOVERY_TOKEN_SET) {
                self.expect_or(Ty::LPar, Some(TRY_CATCH_RECOVERY_TOKEN_SET));
                if !self.at_set(TRY_CATCH_RECOVERY_TOKEN_SET) {
                    self.parse_value_parameter(true);
                    if self.at(Ty::Comma) {
                        self.advance();
                    }
                    self.expect_or(Ty::RPar, Some(TRY_CATCH_RECOVERY_TOKEN_SET));
                }
            }
            if self.at(Ty::LBrace) {
                self.parse_block();
            }
        }
        if self.at(Ty::Soft(S::Finally)) {
            self.advance();
            self.parse_block();
        }
    }

    fn parse_if(&mut self) {
        self.advance();
        self.parse_condition();
        if !self.at(Ty::Kw(K::Else)) && !self.at(Ty::Semi) {
            self.parse_control_structure_body();
        }
        if self.at(Ty::Semi) && self.lookahead(1) == Ty::Kw(K::Else) {
            self.advance();
        }
        if self.at(Ty::Kw(K::Else)) && self.lookahead(1) != Ty::Arrow {
            self.advance();
            if !self.at(Ty::Semi) {
                self.parse_control_structure_body();
            }
        }
    }

    fn parse_condition(&mut self) {
        self.disable_newlines();
        if self.expect_or(Ty::LPar, Some(EXPRESSION_FIRST)) {
            self.parse_expression();
            self.expect(Ty::RPar);
        }
        self.restore_newlines();
    }

    fn parse_return(&mut self) {
        self.advance();
        self.parse_label_reference_with_no_whitespace();
        if self.at_set(EXPRESSION_FIRST) && !self.at_eol() {
            self.parse_expression();
        }
    }

    fn parse_label_reference_with_no_whitespace(&mut self) {
        if self.at(Ty::At) && !self.newline_before() {
            self.parse_label_reference();
        }
    }

    fn parse_label_definition(&mut self) {
        if self.at(Ty::At) {
            self.advance();
            return;
        }
        self.note(Note::Label(self.pos));
        self.advance();
        self.note(Note::Label(self.pos));
        self.advance();
    }

    fn parse_label_reference(&mut self) {
        if self.raw(1) != Ty::Ident {
            self.advance();
            return;
        }
        self.note(Note::Label(self.pos));
        self.advance();
        self.note(Note::Label(self.pos));
        self.advance();
    }

    fn parse_parenthesized_expression(&mut self) {
        self.disable_newlines();
        self.advance();
        if !self.at(Ty::RPar) {
            self.parse_expression();
        }
        self.expect(Ty::RPar);
        self.restore_newlines();
    }

    fn parse_this_expression(&mut self) {
        self.advance();
        self.parse_label_reference_with_no_whitespace();
    }

    fn parse_super_expression(&mut self) {
        self.advance();
        if self.at(Ty::Lt) {
            let m = self.mark();
            self.disable_newlines();
            self.advance();
            self.parse_type_ref();
            if self.at(Ty::Gt) {
                self.advance();
            } else {
                self.rollback(m);
            }
            self.restore_newlines();
        }
        self.parse_label_reference_with_no_whitespace();
    }

    fn parse_value_argument_list(&mut self) {
        self.disable_newlines();
        if self.expect_or(Ty::LPar, Some(EXPRESSION_FOLLOW)) {
            if !self.at(Ty::RPar) {
                loop {
                    if self.stopped {
                        break;
                    }
                    self.parse_value_argument();
                    if self.at(Ty::Colon) && self.lookahead(1) == Ty::Ident {
                        self.advance_n(2);
                    }
                    if !self.at(Ty::Comma) {
                        if self.at_set(EXPRESSION_FIRST) {
                            continue;
                        }
                        break;
                    }
                    self.advance();
                    if self.at(Ty::RPar) {
                        break;
                    }
                }
            }
            self.expect_or(Ty::RPar, Some(EXPRESSION_FOLLOW));
        }
        self.restore_newlines();
    }

    fn parse_value_argument(&mut self) {
        if self.at(Ty::Ident) && self.lookahead(1) == Ty::Eq {
            self.advance();
            self.advance();
        }
        if self.at(Ty::Mul) {
            self.advance();
        }
        self.parse_expression();
    }

    fn interrupted_with_newline(&self) -> bool {
        !matches!(
            self.tt(),
            Ty::Dot
                | Ty::SafeAccess
                | Ty::Colon
                | Ty::Kw(K::As)
                | Ty::AsSafe
                | Ty::Elvis
                | Ty::AndAnd
                | Ty::OrOr
        ) && self.newline_before()
    }
}

// ---------------------------------------------------------------------
// Colors
// ---------------------------------------------------------------------

/// Whether the escape at the start of `s` is one that Kotlin accepts:
/// `\t`, `\b`, `\n`, `\r`, `\'`, `\"`, `\\`, `\$` and `\u` with four hex
/// digits.
fn valid_escape(s: &[u8]) -> bool {
    match s.get(1) {
        Some(b't' | b'b' | b'n' | b'r' | b'\'' | b'"' | b'\\' | b'$') => s.len() == 2,
        Some(b'u') => s.len() == 6 && s[2..].iter().all(u8::is_ascii_hexdigit),
        _ => false,
    }
}

/// Color a character literal, and the escapes in it.
fn char_literal(text: &str, start: usize, end: usize, out: &mut Tokens) {
    let b = text.as_bytes();
    let mut plain = start;
    let mut i = start + 1;
    while i < end {
        if b[i] == b'\\' && i + 1 < end {
            let len = if b[i + 1] == b'u'
                && i + 6 <= end
                && b[i + 2..i + 6].iter().all(u8::is_ascii_hexdigit)
            {
                6
            } else {
                1 + text[i + 1..].chars().next().map_or(1, char::len_utf8)
            };
            if valid_escape(&b[i..i + len]) {
                out.push(plain..i, Kind::String);
                out.push(i..i + len, Kind::Escape);
                plain = i + len;
            }
            i += len;
        } else {
            i += 1;
        }
    }
    out.push(plain..end, Kind::String);
}

pub fn lex(text: &str, out: &mut Tokens) {
    let toks = lex_tokens(text);
    let mut p = Parser::new(text, &toks);
    p.parse_script();
    let mut notes = vec![None; toks.len()];
    for n in &p.notes {
        let (i, n) = match *n {
            Note::Attribute(i) | Note::Label(i) | Note::Joined(i) => (i, *n),
        };
        if i < notes.len() {
            notes[i] = Some(n);
        }
    }
    let mut joined = false;
    for (i, t) in toks.iter().enumerate() {
        let note = notes[i];
        let r = t.start..t.end;
        if joined {
            joined = false;
            out.push(r, Kind::Operator);
            continue;
        }
        let kind = match (p.ty[i], note) {
            (_, Some(Note::Attribute(_))) => Kind::Attribute,
            (_, Some(Note::Label(_))) => Kind::Lifetime,
            (_, Some(Note::Joined(_))) => {
                joined = true;
                Kind::Operator
            }
            (Ty::Space | Ty::Dangling | Ty::Bad | Ty::Eof, _) => continue,
            (Ty::Comment, _) => Kind::Comment,
            (Ty::Ident | Ty::FieldIdent, _) => Kind::Identifier,
            (Ty::Kw(K::True | K::False | K::Null), _) => Kind::Constant,
            (Ty::Kw(_) | Ty::Soft(_) | Ty::AsSafe | Ty::NotIn | Ty::NotIs, _) => Kind::Keyword,
            (Ty::Int | Ty::Float, _) => Kind::Number,
            (Ty::Char, _) => {
                char_literal(text, t.start, t.end, out);
                continue;
            }
            (Ty::InterpPrefix | Ty::OpenQuote | Ty::ClosingQuote | Ty::StrPart, _) => Kind::String,
            (Ty::Escape, _) => {
                if valid_escape(&text.as_bytes()[t.start..t.end]) {
                    Kind::Escape
                } else {
                    Kind::String
                }
            }
            (Ty::ShortStart | Ty::LongStart | Ty::LongEnd, _) => Kind::Punctuation,
            (
                Ty::LBracket
                | Ty::RBracket
                | Ty::LBrace
                | Ty::RBrace
                | Ty::LPar
                | Ty::RPar
                | Ty::Dot
                | Ty::Comma
                | Ty::Colon
                | Ty::ColonColon
                | Ty::Semi
                | Ty::DoubleSemi,
                _,
            ) => Kind::Punctuation,
            (Ty::At, _) => Kind::Attribute,
            _ => Kind::Operator,
        };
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

    fn keywords(text: &str) -> Vec<&str> {
        kinds_of(text, Kind::Keyword)
    }

    #[test]
    fn lexes_a_class() {
        use Kind::*;
        assert_eq!(
            tokens("class A<T>(val x: Int = 0x1F) : B<T>() { fun f(): String? = null }"),
            [
                ("class", Keyword),
                ("<", Operator),
                (">", Operator),
                ("(", Punctuation),
                ("val", Keyword),
                (":", Punctuation),
                ("=", Operator),
                ("0x1F", Number),
                (")", Punctuation),
                (":", Punctuation),
                ("<", Operator),
                (">", Operator),
                ("()", Punctuation),
                ("{", Punctuation),
                ("fun", Keyword),
                ("():", Punctuation),
                ("?", Operator),
                ("=", Operator),
                ("null", Constant),
                ("}", Punctuation),
            ]
        );
        assert_eq!(
            identifiers("class A<T>(val x: Int) : B<T>() { fun f() = x }"),
            ["A", "T", "x", "Int", "B", "T", "f", "x"]
        );
    }

    #[test]
    fn comments() {
        use Kind::*;
        // Block comments nest, and one without its end runs on.
        assert_eq!(
            tokens("/* a /* b */ c */ x // d\r\ny /** e */ /**/ z /* /*"),
            [
                ("/* a /* b */ c */", Comment),
                ("// d", Comment),
                ("/** e */", Comment),
                ("/**/", Comment),
                ("/* /*", Comment),
            ]
        );
        assert_eq!(
            tokens("#!/usr/bin/env kotlin\nval x = 1 #!"),
            [
                ("#!/usr/bin/env kotlin", Comment),
                ("val", Keyword),
                ("=", Operator),
                ("1", Number),
                ("#!", Operator),
            ]
        );
    }

    #[test]
    fn strings_and_templates() {
        use Kind::*;
        assert_eq!(
            tokens("\"a\\n\\t\\$\\u00e9\\q\\u12 $x ${y + \"${z}\"} $this $1 $\""),
            [
                ("\"a", String),
                ("\\n\\t\\$\\u00e9", Escape),
                ("\\q\\u12 ", String),
                ("$", Punctuation),
                (" ", String),
                ("${", Punctuation),
                ("+", Operator),
                ("\"", String),
                ("${", Punctuation),
                ("}", Punctuation),
                ("\"", String),
                ("}", Punctuation),
                (" ", String),
                ("$", Punctuation),
                ("this", Keyword),
                (" $1 $\"", String),
            ]
        );
        assert_eq!(identifiers(r#""$x ${y} $`a b`""#), ["x", "y", "`a b`"]);
        // A string ends with its line, and so does a template in it, but
        // a template in braces can go on over lines.
        assert_eq!(
            tokens("\"a ${\nb } c\nval\"\"\" "),
            [
                ("\"a ", String),
                ("${", Punctuation),
                ("}", Punctuation),
                (" c", String),
                ("val", Keyword),
                ("\"\"\" ", String),
            ]
        );
    }

    #[test]
    fn raw_strings() {
        use Kind::*;
        // Raw strings have no escapes, and the last three of several
        // quotes end them.
        assert_eq!(
            tokens("\"\"\"a\\n\"b\n$x\"\"\"\" val"),
            [
                ("\"\"\"a\\n\"b\n", String),
                ("$", Punctuation),
                ("\"\"\"\"", String),
                ("val", Keyword),
            ]
        );
        assert_eq!(tokens("\"\"\"open\n"), [("\"\"\"open\n", String)]);
    }

    #[test]
    fn multi_dollar_interpolation() {
        use Kind::*;
        // After `$$"`, it takes two `$`s to start a template, and the
        // ones before them are text.
        assert_eq!(
            tokens(r#"$$"$a $$b $$$c ${d} $${e}""#),
            [
                ("$$\"$a ", String),
                ("$$", Punctuation),
                (" $", String),
                ("$$", Punctuation),
                (" ${d} ", String),
                ("$${", Punctuation),
                ("}", Punctuation),
                ("\"", String),
            ]
        );
        assert_eq!(
            identifiers(r#"$$"$a $$b $$$c ${d} $${e}""#),
            ["b", "c", "e"]
        );
        assert_eq!(tokens("$\"a\""), [("$\"a\"", String)]);
    }

    #[test]
    fn characters() {
        use Kind::*;
        assert_eq!(
            tokens("'a' '\\n' '\\u0041' '\\'' '\\q' 'ab' '"),
            [
                ("'a'", String),
                ("'", String),
                ("\\n", Escape),
                ("'", String),
                ("'", String),
                ("\\u0041", Escape),
                ("'", String),
                ("'", String),
                ("\\'", Escape),
                ("'", String),
                ("'\\q'", String),
                ("'ab'", String),
                ("'", String),
            ]
        );
    }

    #[test]
    fn numbers() {
        assert_eq!(
            kinds_of(
                "0 1L 1uL 1u 0x1Fu 0XffL 0b1010 0b12 1_000 1.5 .5 1e5 1e 1E+3f 1f 2.5F 1.0e-3",
                Kind::Number
            ),
            [
                "0", "1L", "1uL", "1u", "0x1Fu", "0XffL", "0b1010", "0b12", "1_000", "1.5", ".5",
                "1e5", "1e", "1E+3f", "1f", "2.5F", "1.0e-3"
            ]
        );
        // A number takes no letters after it, and needs a digit after a
        // point.
        assert_eq!(
            kinds_of("1.foo 1..2 1d 1Lu x.5 1.e3", Kind::Number),
            ["1", "1", "2", "1", "1L", ".5", "1"]
        );
        assert_eq!(
            identifiers("1.foo 1d 1Lu x.5 1.e3"),
            ["foo", "d", "u", "x", "e3"]
        );
    }

    #[test]
    fn names_and_operators() {
        use Kind::*;
        assert_eq!(
            identifiers("_a b1 é 日本 `class` `a b` $x a$b"),
            ["_a", "b1", "é", "日本", "`class`", "`a b`", "$x", "a", "$b"]
        );
        assert_eq!(
            kinds_of(
                "a !in b !is C !inx as? D ===  !== ..< ... -> => :: ?: ?.e !! &",
                Operator
            ),
            [
                "!", "===", "!==", "..<", "...", "->", "=>", "?:", "?.", "!!", "&"
            ]
        );
        assert_eq!(
            keywords("a !in b !is C as? D as E"),
            ["!in", "!is", "as?", "as"]
        );
        // `?.` and `?:` are operators only where the parser joins them.
        assert_eq!(tokens("a?.b ?: c"), [("?.", Operator), ("?:", Operator)]);
        assert_eq!(
            tokens("fun A?.f()"),
            [
                ("fun", Keyword),
                ("?", Operator),
                (".", Punctuation),
                ("()", Punctuation)
            ]
        );
        // A backquote without its pair.
        assert_eq!(identifiers("a ` b"), ["a", "b"]);
    }

    #[test]
    fn modifiers() {
        assert_eq!(
            keywords(
                "public data class A(private vararg val x: Int)\n\
                 enum class E { open, data }\n\
                 inline fun <reified T> f(noinline g: () -> Unit, crossinline h: suspend () -> Unit) {}\n\
                 abstract sealed interface S\n\
                 fun interface F { operator fun invoke() }"
            ),
            [
                "public",
                "data",
                "class",
                "private",
                "vararg",
                "val",
                "enum",
                "class",
                "inline",
                "fun",
                "reified",
                "noinline",
                "crossinline",
                "suspend",
                "abstract",
                "sealed",
                "interface",
                "fun",
                "interface",
                "operator",
                "fun",
            ]
        );
        // As names.
        assert_eq!(
            keywords(
                "fun f(data: Int, open: Int) { val value = data.open(); suspend { }; inline + 1 }"
            ),
            ["fun", "val"]
        );
        assert_eq!(identifiers("val x = data\nfun f() {}"), ["x", "data", "f"]);
    }

    #[test]
    fn declarations() {
        assert_eq!(
            keywords(
                "class A private constructor(x: Int) : B by b, C where T : D {\n\
                 \x20 init { }\n\
                 \x20 constructor() : this(1)\n\
                 \x20 companion object { const val c = 1 }\n\
                 \x20 val v: Int by lazy { 1 }\n\
                 \x20 var w = 0\n\
                 \x20   private set\n\
                 \x20 val u get() = field\n\
                 }"
            ),
            [
                "class",
                "private",
                "constructor",
                "by",
                "where",
                "init",
                "constructor",
                "this",
                "companion",
                "object",
                "const",
                "val",
                "val",
                "by",
                "var",
                "private",
                "set",
                "val",
                "get",
            ]
        );
        // In expressions and local declarations, these are names.
        assert_eq!(
            keywords(
                "fun f() {\n\
                 \x20 val a = x by y\n\
                 \x20 val b = 1\n\
                 \x20 get()\n\
                 \x20 init()\n\
                 \x20 constructor.where\n\
                 \x20 c.catch { }\n\
                 }"
            ),
            ["fun", "val", "val"]
        );
    }

    #[test]
    fn statements() {
        assert_eq!(
            keywords(
                "import a.b.C as D\n\
                 fun f() {\n\
                 \x20 try { } catch (e: E) { } finally { }\n\
                 \x20 for (x in xs) when (x) { is A -> {} in b -> {} else -> {} }\n\
                 \x20 while (true) break\n\
                 }"
            ),
            [
                "import", "as", "fun", "try", "catch", "finally", "for", "in", "when", "is", "in",
                "else", "while", "break"
            ]
        );
    }

    #[test]
    fn types() {
        assert_eq!(
            keywords(
                "val a: List<out T> = x\n\
                 val b: suspend () -> Unit = y\n\
                 val c: dynamic = z\n\
                 val d: dynamic.A = w\n\
                 fun <T> e(): Map<in K, out> = v"
            ),
            [
                "val", "out", "val", "suspend", "val", "dynamic", "val", "fun", "in"
            ]
        );
        assert_eq!(
            identifiers("val d: dynamic.A = w"),
            ["d", "dynamic", "A", "w"]
        );
    }

    #[test]
    fn context_parameters() {
        assert_eq!(
            keywords("context(a: A) fun f() {}\nval g = context(a) { }"),
            ["context", "fun", "val"]
        );
        // Context receivers, which only a file's declarations may have,
        // and a call that the compiler reads as such in a script.
        assert_eq!(
            keywords("context(A, B)\nclass X\ncontext(C::class) { f() }"),
            ["context", "class", "class"]
        );
        assert_eq!(keywords("fun g() { context(A) class X }"), ["fun", "class"]);
    }

    #[test]
    fn shebang_without_line_break() {
        use Kind::*;
        // The compiler's lexer only reads `#!` as a comment when a line
        // break follows.
        assert_eq!(tokens("#!x"), [("#!", Operator)]);
        assert_eq!(tokens("#!x\n"), [("#!x", Comment)]);
    }

    #[test]
    fn annotations() {
        use Kind::*;
        assert_eq!(
            tokens(
                "@file:JvmName(\"A\")\npackage p\n@Target(AnnotationTarget.CLASS) @a.b.C<D> \
                 annotation class X(@get:JvmName(\"y\") val y: Int)"
            ),
            [
                ("@file:JvmName", Attribute),
                ("(", Punctuation),
                ("\"A\"", String),
                (")", Punctuation),
                ("package", Keyword),
                ("@Target", Attribute),
                ("(", Punctuation),
                (".", Punctuation),
                (")", Punctuation),
                ("@a.b.C", Attribute),
                ("<", Operator),
                (">", Operator),
                ("annotation", Keyword),
                ("class", Keyword),
                ("(", Punctuation),
                ("@get:JvmName", Attribute),
                ("(", Punctuation),
                ("\"y\"", String),
                (")", Punctuation),
                ("val", Keyword),
                (":", Punctuation),
                (")", Punctuation),
            ]
        );
        assert_eq!(
            kinds_of("@[A B] fun f() { @Suppress(\"x\") val y = 1 }", Attribute),
            ["@", "A", "B", "@Suppress"]
        );
    }

    #[test]
    fn labels() {
        use Kind::*;
        assert_eq!(
            kinds_of(
                "loop@ for (x in xs) { xs.forEach inner@{ return@inner }; break@loop; this@A; super<B>@C }",
                Lifetime
            ),
            ["loop@", "inner@", "@inner", "@loop", "@A", "@C"]
        );
        assert_eq!(identifiers("loop@ while (a) break@loop"), ["a"]);
    }

    #[test]
    fn deep_nesting() {
        // The parser gives up rather than run out of stack.
        let text = "(".repeat(100_000) + &"{".repeat(100_000) + "data class";
        let handle = std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(move || tokens(&text).len())
            .expect("spawning a thread");
        assert!(handle.join().expect("lexing on a small stack") > 0);
        let text = "\"${".repeat(100_000);
        assert!(!tokens(&text).is_empty());
    }
}
