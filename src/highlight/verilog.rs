//! A lexer for Verilog and SystemVerilog.
//!
//! It follows the lexer of slang, a SystemVerilog compiler, in
//! `source/parsing/Lexer.cpp`, and also follows its preprocessor and
//! parser in the few places where they read tokens differently. Those are
//! the file name after `` `include ``, the digits after a base such as
//! `'h`, attributes such as `(* keep *)`, and `` `begin_keywords ``, which
//! changes which words are keywords.
//!
//! Verilog and SystemVerilog share the lexer and differ only in their
//! keywords. Verilog gets those of IEEE 1364-2005, and SystemVerilog those
//! of IEEE 1800-2023.
//!
//! Without a parser we can't know what an identifier names, so every
//! identifier gets a color from its name (see `Kind::Identifier`).

use std::ops::Range;

use logos::{Lexer, Logos};

use super::{Kind, Language, Tokens};

#[derive(Logos, Debug, Clone, Copy, PartialEq, Eq)]
#[logos(skip r"[ \t\x0B\x0C\r]+")]
enum Token {
    // The file name of an `include must be on the directive's line, and
    // the body of a macro ends with its line, so line breaks aren't
    // skipped.
    #[token("\n")]
    Newline,

    // A backslash at the end of a line carries a macro definition on to
    // the next line. It joins nothing elsewhere. slang reads a backquote
    // before it as part of it.
    #[regex(r"`?\\\r?\n")]
    Continuation,

    #[regex(r"//[^\n]*", allow_greedy = true)]
    #[token("/*", block_comment)]
    Comment,

    #[token("\"", string)]
    Str,

    // Underscores can go anywhere after the first digit. A period needs no
    // digits after it, and an exponent needs none after a period, as in
    // `1.e`. Without a period, an `e` with no digits after it isn't an
    // exponent, so `1e` is `1` and the name `e`, which can be the digits
    // of a hexadecimal number.
    #[regex(r"[0-9][0-9_]*(\.[0-9_]*)?")]
    #[regex(r"[0-9][0-9_]*\.[0-9_]*[eE][+-]?[0-9_]*")]
    #[regex(r"[0-9][0-9_]*[eE][+-]?_*[0-9][0-9_]*")]
    Number,

    // A time, such as `10ns` or `1.5ps`, and `1step`. The unit must follow
    // the number with nothing between, and needn't end a word, so `1sx` is
    // `1s` and `x`.
    #[regex(r"[0-9][0-9_]*(\.[0-9_]*)?[mupnf]?s")]
    #[token("1step")]
    Time,

    // An unbased, unsized literal such as `'1`, which fills its context.
    #[regex(r"'[01xXzZ]")]
    Unbased,

    // The base of a number, such as `'h` or `'sb`. The digits can come
    // after spaces, and a size such as the `8` in `8'hFF` before them.
    #[regex(r"'[sS]?[bBoOdDhH]|'[sS]")]
    Base,

    #[token("'{")]
    ApostropheBrace,

    // A cast, as in `int'(x)`.
    #[token("'")]
    Apostrophe,

    #[regex(r"[a-zA-Z_][a-zA-Z0-9_$]*")]
    Ident,

    // An escaped identifier such as `\bus[0]`, which takes in everything
    // up to the next space. Only printable ASCII can be in one.
    #[regex(r"\\[!-~]*")]
    EscapedIdent,

    // A system task or function such as `$display`, or `$` alone.
    #[regex(r"\$[a-zA-Z0-9_$]*")]
    System,

    // A compiler directive such as `` `define ``, or the use of a macro.
    #[regex(r"`[a-zA-Z0-9_$]+")]
    Directive,

    // An escaped quote in a macro string, `` `\`" ``, or the use of a
    // macro with an escaped name. `lex` tells them apart.
    #[token("`\\")]
    BacktickBackslash,

    // Pastes two tokens together in a macro.
    #[token("``")]
    Paste,

    // Quotes a string in a macro, which can hold the macro's arguments.
    #[token("`\"")]
    MacroQuote,

    #[token("`\"\"\"")]
    MacroTripleQuote,

    #[token("(")]
    OpenParen,

    #[token(")")]
    CloseParen,

    #[regex(r"[\[{]")]
    Open,

    #[regex(r"[\]}]")]
    Close,

    #[token(",")]
    Comma,

    #[token(";")]
    Semicolon,

    #[token(".")]
    Dot,

    // `:` also starts `::`, `:=` and `:/`, which `lex` finds, because
    // `:/` is only one token when no comment starts at its `/`.
    #[token(":")]
    Colon,

    // These two are apart from the other operators because a `*` before
    // a `)` can end an attribute, and `?` can be a digit.
    #[token("*")]
    Star,

    #[token("?")]
    Question,

    #[token("!")]
    #[token("!=")]
    #[token("!==")]
    #[token("!=?")]
    #[token("#")]
    #[token("##")]
    #[token("#-#")]
    #[token("#=#")]
    #[token("%")]
    #[token("%=")]
    #[token("&")]
    #[token("&&")]
    #[token("&&&")]
    #[token("&=")]
    #[token("**")]
    #[token("*=")]
    #[token("*>")]
    #[token("+")]
    #[token("++")]
    #[token("+=")]
    #[token("+:")]
    #[token("+/-")]
    #[token("+%-")]
    #[token("-")]
    #[token("--")]
    #[token("-=")]
    #[token("-:")]
    #[token("->")]
    #[token("->>")]
    #[token("/")]
    #[token("/=")]
    #[token("<")]
    #[token("<=")]
    #[token("<->")]
    #[token("<<")]
    #[token("<<=")]
    #[token("<<<")]
    #[token("<<<=")]
    #[token("=")]
    #[token("==")]
    #[token("===")]
    #[token("==?")]
    #[token("=>")]
    #[token(">")]
    #[token(">=")]
    #[token(">>")]
    #[token(">>=")]
    #[token(">>>")]
    #[token(">>>=")]
    #[token("@")]
    #[token("@@")]
    #[token("^")]
    #[token("^~")]
    #[token("^=")]
    #[token("|")]
    #[token("||")]
    #[token("|->")]
    #[token("|=>")]
    #[token("|=")]
    #[token("~")]
    #[token("~&")]
    #[token("~|")]
    #[token("~^")]
    Operator,
}

/// Skip to the end of a block comment. Block comments don't nest.
fn block_comment(lex: &mut Lexer<Token>) {
    let rest = lex.remainder();
    lex.bump(rest.find("*/").map_or(rest.len(), |i| i + 2));
}

/// Skip to the end of a string, after its opening quote. A string that
/// starts with three quotes ends with three, and can go on over several
/// lines. Any other string ends with its line unless a backslash escapes
/// the line break, and one without its closing quote ends there.
fn string(lex: &mut Lexer<Token>) {
    let rest = lex.remainder().as_bytes();
    let triple = rest.starts_with(b"\"\"");
    let mut i = if triple { 2 } else { 0 };
    while i < rest.len() {
        match rest[i] {
            b'\\' if rest[i + 1..].starts_with(b"\r\n") => i += 3,
            b'\\' => i += 2,
            b'"' if !triple => {
                i += 1;
                break;
            }
            b'"' if rest[i..].starts_with(b"\"\"\"") => {
                i += 3;
                break;
            }
            b'\n' if !triple => break,
            _ => i += 1,
        }
    }
    // A backslash at the very end steps one past it.
    lex.bump(i.min(rest.len()));
}

/// The pieces of a string. Anything else in one, such as a backslash
/// before a character that can't be escaped, is plain string.
#[derive(Logos, Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    // The last one escapes a line break, which carries the string on to
    // the next line.
    #[regex(r#"\\([ntvfa\\"]|[0-7][0-7]?[0-7]?|x[0-9a-fA-F][0-9a-fA-F]?|\r?\n)"#)]
    Escape,
    #[regex(r"[^\\]+", allow_greedy = true)]
    Text,
}

/// The versions of the standards, as `` `begin_keywords `` names them, in
/// the order that they added keywords. 1364-2001 adds the keywords of
/// configurations to those of 1364-2001-noconfig, and 1800-2017 and
/// 1800-2023 added none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Version {
    V1995,
    V2001NoConfig,
    V2001,
    V2005,
    Sv2005,
    Sv2009,
    Sv2012,
}

impl Version {
    fn named(name: &str) -> Option<Version> {
        Some(match name {
            "1364-1995" => Version::V1995,
            "1364-2001-noconfig" => Version::V2001NoConfig,
            "1364-2001" => Version::V2001,
            "1364-2005" => Version::V2005,
            "1800-2005" => Version::Sv2005,
            "1800-2009" => Version::Sv2009,
            "1800-2012" | "1800-2017" | "1800-2023" => Version::Sv2012,
            _ => return None,
        })
    }
}

/// The version of the standards that made `word` a keyword, if one did.
fn keyword(word: &str) -> Option<Version> {
    use Version::*;
    Some(match word {
        "always" | "and" | "assign" | "begin" | "buf" | "bufif0" | "bufif1" | "case" | "casex"
        | "casez" | "cmos" | "deassign" | "default" | "defparam" | "disable" | "edge" | "else"
        | "end" | "endcase" | "endfunction" | "endmodule" | "endprimitive" | "endspecify"
        | "endtable" | "endtask" | "event" | "for" | "force" | "forever" | "fork" | "function"
        | "highz0" | "highz1" | "if" | "ifnone" | "initial" | "inout" | "input" | "integer"
        | "join" | "large" | "macromodule" | "medium" | "module" | "nand" | "negedge" | "nmos"
        | "nor" | "not" | "notif0" | "notif1" | "or" | "output" | "parameter" | "pmos"
        | "posedge" | "primitive" | "pull0" | "pull1" | "pulldown" | "pullup" | "rcmos"
        | "real" | "realtime" | "reg" | "release" | "repeat" | "rnmos" | "rpmos" | "rtran"
        | "rtranif0" | "rtranif1" | "scalared" | "small" | "specify" | "specparam" | "strong0"
        | "strong1" | "supply0" | "supply1" | "table" | "task" | "time" | "tran" | "tranif0"
        | "tranif1" | "tri" | "tri0" | "tri1" | "triand" | "trior" | "trireg" | "vectored"
        | "wait" | "wand" | "weak0" | "weak1" | "while" | "wire" | "wor" | "xnor" | "xor" => V1995,
        "automatic"
        | "endgenerate"
        | "generate"
        | "genvar"
        | "localparam"
        | "noshowcancelled"
        | "pulsestyle_ondetect"
        | "pulsestyle_onevent"
        | "showcancelled"
        | "signed"
        | "unsigned" => V2001NoConfig,
        "cell" | "config" | "design" | "endconfig" | "incdir" | "include" | "instance"
        | "liblist" | "library" | "use" => V2001,
        "uwire" => V2005,
        "alias" | "always_comb" | "always_ff" | "always_latch" | "assert" | "assume" | "before"
        | "bind" | "bins" | "binsof" | "bit" | "break" | "byte" | "chandle" | "class"
        | "clocking" | "const" | "constraint" | "context" | "continue" | "cover" | "covergroup"
        | "coverpoint" | "cross" | "dist" | "do" | "endclass" | "endclocking" | "endgroup"
        | "endinterface" | "endpackage" | "endprogram" | "endproperty" | "endsequence" | "enum"
        | "expect" | "export" | "extends" | "extern" | "final" | "first_match" | "foreach"
        | "forkjoin" | "iff" | "ignore_bins" | "illegal_bins" | "import" | "inside" | "int"
        | "interface" | "intersect" | "join_any" | "join_none" | "local" | "logic" | "longint"
        | "matches" | "modport" | "new" | "null" | "package" | "packed" | "priority"
        | "program" | "property" | "protected" | "pure" | "rand" | "randc" | "randcase"
        | "randsequence" | "ref" | "return" | "sequence" | "shortint" | "shortreal" | "solve"
        | "static" | "string" | "struct" | "super" | "tagged" | "this" | "throughout"
        | "timeprecision" | "timeunit" | "type" | "typedef" | "union" | "unique" | "var"
        | "virtual" | "void" | "wait_order" | "wildcard" | "with" | "within" => Sv2005,
        "accept_on" | "checker" | "endchecker" | "eventually" | "global" | "implies" | "let"
        | "nexttime" | "reject_on" | "restrict" | "s_always" | "s_eventually" | "s_nexttime"
        | "s_until" | "s_until_with" | "strong" | "sync_accept_on" | "sync_reject_on"
        | "unique0" | "until" | "until_with" | "untyped" | "weak" => Sv2009,
        "implements" | "interconnect" | "nettype" | "soft" => Sv2012,
        _ => return None,
    })
}

/// Whether `name` names a compiler directive, rather than a macro. The
/// last four are the old directives of Verilog-XL's encrypted code.
fn is_directive(name: &str) -> bool {
    matches!(
        name,
        "begin_keywords"
            | "celldefine"
            | "default_nettype"
            | "define"
            | "else"
            | "elsif"
            | "end_keywords"
            | "endcelldefine"
            | "endif"
            | "ifdef"
            | "ifndef"
            | "include"
            | "line"
            | "nounconnected_drive"
            | "pragma"
            | "resetall"
            | "timescale"
            | "unconnected_drive"
            | "undef"
            | "undefineall"
            | "default_decay_time"
            | "default_trireg_strength"
            | "delay_mode_distributed"
            | "delay_mode_path"
            | "delay_mode_unit"
            | "delay_mode_zero"
            | "protect"
            | "endprotect"
            | "protected"
            | "endprotected"
    )
}

/// Whether the text of a `.v` file looks like Verilog, rather than Coq
/// or Rocq, whose files end in `.v` too. Verilog has `endmodule` and the
/// like, and directives such as `` `timescale ``, at the start of a line.
pub fn looks_like_verilog(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line.trim_start();
        if let Some(rest) = line.strip_prefix('`') {
            return rest.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_');
        }
        let end = line
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$'))
            .unwrap_or(line.len());
        matches!(
            &line[..end],
            "endmodule"
                | "endprimitive"
                | "endinterface"
                | "endpackage"
                | "endprogram"
                | "endclass"
                | "endfunction"
                | "endtask"
        )
    })
}

/// Where we are in the digits of a number, after its base.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Digits {
    /// Not in a number.
    None,
    /// Right after a base, whose digits can come after spaces, comments
    /// and line breaks. The flag says whether it's hexadecimal.
    First { hex: bool },
    /// After a token of digits that ends at `end`. The digits can go on
    /// in a token right after it, as in `'b1x`, which reads as `1` and
    /// `x`.
    Next { end: usize, hex: bool },
}

/// Where we are in an attribute, such as `(* full_case, keep = 1 *)`.
#[derive(Debug, Clone, Copy)]
struct Attr {
    /// How many brackets in its values are open.
    depth: u32,
    /// Whether the next token can be the name of an attribute, which it
    /// can right after the `(*` and after a comma between them.
    name: bool,
}

/// A string in the body of a macro, such as `` `"a `x b`" ``. It ends
/// with its closing quote, or with the body.
#[derive(Debug, Clone, Copy)]
struct MacroStr {
    /// Where the part not colored yet starts.
    start: usize,
    /// Whether it started with `` `""" ``, which only `` `""" `` ends.
    triple: bool,
}

struct State<'a> {
    text: &'a str,
    out: &'a mut Tokens,
    /// The versions that `` `begin_keywords `` chose, and under them the
    /// language's own. `` `end_keywords `` goes back to the one before.
    versions: Vec<Version>,
    digits: Digits,
    /// Whether we're right after `` `include ``, before its file name.
    include: bool,
    /// Whether we're right after `` `begin_keywords ``, before the string
    /// that names a version, which can be on a later line.
    begin_keywords: bool,
    /// Whether we're in the body of a macro, the rest of the line after
    /// `` `define `` and the lines that continuations join to it.
    define: bool,
    attr: Option<Attr>,
    macro_str: Option<MacroStr>,
}

impl State<'_> {
    fn version(&self) -> Version {
        self.versions.last().copied().unwrap_or(Version::Sv2012)
    }

    fn is_keyword(&self, word: &str) -> bool {
        keyword(word).is_some_and(|v| v <= self.version())
    }

    fn token(&mut self, lex: &mut Lexer<Token>, token: Result<Token, ()>, span: Range<usize>) {
        // A backslash before a space, or at the end, starts no name. (One
        // before a line break is a continuation.)
        let token = match token {
            Ok(Token::EscapedIdent) if span.len() == 1 && self.space_at(span.end) => Err(()),
            _ => token,
        };
        if let Some(m) = self.macro_str {
            self.macro_str_token(lex, m, token, span);
            return;
        }
        match token {
            Ok(Token::Newline) => {
                self.include = false;
                self.define = false;
                return;
            }
            // Outside a macro, the preprocessor reads a continuation as a
            // line break.
            Ok(Token::Continuation) => {
                self.include = false;
                return;
            }
            Ok(Token::Comment) => {
                self.out.push(span, Kind::Comment);
                return;
            }
            _ => {}
        }
        let slice = &self.text[span.clone()];
        if self.digits(token, span.clone()) {
            return;
        }
        // The file name of an `include and the version of a
        // `begin_keywords come after any tokens that the preprocessor
        // drops.
        let dropped = self.dropped(token, &span);
        if !dropped && std::mem::take(&mut self.include) && self.file_name(lex, token, span.clone())
        {
            return;
        }
        if !dropped
            && std::mem::take(&mut self.begin_keywords)
            && token == Ok(Token::Str)
            && let Some(v) = slice
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .and_then(Version::named)
        {
            self.versions.push(v);
        }
        if self.attribute(lex, token, span.clone()) {
            return;
        }
        let kind = match token {
            Ok(Token::Str) => {
                self.string(span);
                return;
            }
            Ok(Token::Number | Token::Time | Token::Unbased) => Kind::Number,
            Ok(Token::Base) => {
                let hex = slice.ends_with(['h', 'H']);
                self.digits = Digits::First { hex };
                Kind::Number
            }
            Ok(Token::Ident) if slice == "null" && self.is_keyword(slice) => Kind::Constant,
            Ok(Token::Ident) if self.is_keyword(slice) => Kind::Keyword,
            Ok(Token::Ident) => Kind::Identifier,
            Ok(Token::EscapedIdent) => Kind::Identifier,
            // `$` alone stands for the end of a range or a queue, as in
            // `q[$]` or `##[1:$]`.
            Ok(Token::System) if slice == "$" => Kind::Constant,
            // Users can define system tasks, but only through the
            // simulator, and they look like part of the language.
            Ok(Token::System) => Kind::Keyword,
            Ok(Token::Directive) => {
                self.directive(span);
                return;
            }
            Ok(Token::BacktickBackslash) => {
                self.backtick_backslash(lex, span);
                return;
            }
            Ok(Token::MacroQuote | Token::MacroTripleQuote) if self.define => {
                self.macro_str = Some(MacroStr {
                    start: span.start,
                    triple: token == Ok(Token::MacroTripleQuote),
                });
                return;
            }
            Ok(Token::Colon) => {
                let rest = lex.remainder().as_bytes();
                let (len, kind) = match rest {
                    [b'=', ..] => (1, Kind::Operator),
                    [b':', ..] => (1, Kind::Punctuation),
                    [b'/', b'/' | b'*', ..] => (0, Kind::Punctuation),
                    [b'/', ..] => (1, Kind::Operator),
                    _ => (0, Kind::Punctuation),
                };
                lex.bump(len);
                self.out.push(span.start..span.end + len, kind);
                return;
            }
            // Outside a macro, the quotes of macro strings mean nothing.
            Ok(
                Token::Apostrophe
                | Token::Paste
                | Token::MacroQuote
                | Token::MacroTripleQuote
                | Token::Star
                | Token::Question
                | Token::Operator,
            ) => Kind::Operator,
            Ok(
                Token::ApostropheBrace
                | Token::OpenParen
                | Token::CloseParen
                | Token::Open
                | Token::Close
                | Token::Comma
                | Token::Semicolon
                | Token::Dot,
            ) => Kind::Punctuation,
            Ok(Token::Newline | Token::Continuation | Token::Comment) | Err(()) => return,
        };
        self.out.push(span, kind);
    }

    /// Whether `at` is at a space, a line break or the end of the text.
    fn space_at(&self, at: usize) -> bool {
        matches!(
            self.text.as_bytes().get(at),
            None | Some(b' ' | b'\t' | b'\x0B' | b'\x0C' | b'\r' | b'\n')
        )
    }

    /// Whether the preprocessor drops a token, so that the parser looks
    /// past it as it does past spaces. Outside the body of a macro, it
    /// drops `` `` `` and the quotes of macro strings, as it does
    /// continuations. We treat `` `` `` the same way in a macro, whose body
    /// the parser only reads once it's expanded.
    fn dropped(&self, token: Result<Token, ()>, span: &Range<usize>) -> bool {
        match token {
            Ok(Token::Paste) => true,
            Ok(Token::MacroQuote | Token::MacroTripleQuote) => !self.define,
            Ok(Token::BacktickBackslash) => {
                self.text[span.end..].starts_with("`\"") && !self.define
            }
            _ => false,
        }
    }

    /// Color a token in the digits of a number, if it's one, and say
    /// whether it was. The parser takes the digits of a number after its
    /// base from any tokens that could be digits and touch each other, so
    /// in `'hFF` and `'h 1f` the name `FF` and the tokens `1` and `f` are
    /// digits.
    fn digits(&mut self, token: Result<Token, ()>, span: Range<usize>) -> bool {
        let hex = match self.digits {
            Digits::First { hex } => hex,
            Digits::Next { end, hex } if end == span.start => hex,
            _ => {
                self.digits = Digits::None;
                return false;
            }
        };
        if self.dropped(token, &span) {
            return false;
        }
        let slice = &self.text[span.clone()];
        let digit = match token {
            Ok(Token::Number | Token::Question | Token::EscapedIdent) => true,
            Ok(Token::Ident) => !self.is_keyword(slice),
            _ => false,
        };
        if !digit {
            self.digits = Digits::None;
            return false;
        }
        self.digits = Digits::Next { end: span.end, hex };
        // In `'h 3e+2`, the lexer reads `3e+2` as a real number. The
        // parser takes `3e` as the digits and lexes the rest again, so
        // `+` is an operator and `2` a number of its own.
        if hex
            && token == Ok(Token::Number)
            && !slice.contains('.')
            && let Some(sign) = slice.find(['+', '-'])
        {
            let at = span.start + sign;
            self.out.push(span.start..at, Kind::Number);
            self.out.push(at..at + 1, Kind::Operator);
            let kind = match slice.as_bytes().get(sign + 1) {
                Some(b'_') => Kind::Identifier,
                _ => Kind::Number,
            };
            self.out.push(at + 1..span.end, kind);
            self.digits = Digits::None;
            return true;
        }
        self.out.push(span, Kind::Number);
        true
    }

    /// Color the file name after `` `include ``, if this is one, and say
    /// whether it was. It's a string, or `<...>` on the same line, and
    /// backslashes in it are part of the path rather than escapes.
    fn file_name(
        &mut self,
        lex: &mut Lexer<Token>,
        token: Result<Token, ()>,
        span: Range<usize>,
    ) -> bool {
        if token == Ok(Token::Str) {
            self.out.push(span, Kind::String);
            return true;
        }
        if !self.text[span.clone()].starts_with('<') {
            return false;
        }
        let line = self.text[span.start..].split('\n').next().unwrap_or("");
        let Some(close) = line.find('>') else {
            return false;
        };
        let end = span.start + close + 1;
        lex.bump(end.saturating_sub(span.end));
        self.out.push(span.start..end, Kind::String);
        true
    }

    /// Follow the start and end of an attribute, and color its `(*`, its
    /// `*)` and its names. Say whether the token was colored.
    fn attribute(
        &mut self,
        lex: &mut Lexer<Token>,
        token: Result<Token, ()>,
        span: Range<usize>,
    ) -> bool {
        if self.attr.is_none() {
            // `@(*)` waits for a change in anything its statement reads,
            // and `(**)` holds the operator `**`.
            let rest = lex.remainder().as_bytes();
            if token == Ok(Token::OpenParen)
                && rest.first() == Some(&b'*')
                && !matches!(rest.get(1), Some(b'*' | b'=' | b'>'))
                && rest[1..]
                    .iter()
                    .find(|b| !b" \t\x0B\x0C\r\n".contains(b))
                    .is_none_or(|&b| b != b')')
            {
                lex.bump(1);
                self.out.push(span.start..span.end + 1, Kind::Attribute);
                self.attr = Some(Attr {
                    depth: 0,
                    name: true,
                });
                return true;
            }
            return false;
        }
        if self.dropped(token, &span) {
            return false;
        }
        let keyword = token == Ok(Token::Ident) && self.is_keyword(&self.text[span.clone()]);
        let Some(attr) = &mut self.attr else {
            return false;
        };
        let name = std::mem::take(&mut attr.name);
        match token {
            Ok(Token::OpenParen | Token::Open | Token::ApostropheBrace) => attr.depth += 1,
            Ok(Token::CloseParen | Token::Close) => attr.depth = attr.depth.saturating_sub(1),
            Ok(Token::Comma) if attr.depth == 0 => attr.name = true,
            Ok(Token::Star) if attr.depth == 0 && lex.remainder().starts_with(')') => {
                lex.bump(1);
                self.out.push(span.start..span.end + 1, Kind::Attribute);
                self.attr = None;
                return true;
            }
            // An attribute can't hold a `;`, so one that has a `(*` without
            // its `*)` ends here.
            Ok(Token::Semicolon) => self.attr = None,
            Ok(Token::EscapedIdent) if name => {
                self.out.push(span, Kind::Attribute);
                return true;
            }
            Ok(Token::Ident) if name && !keyword => {
                self.out.push(span, Kind::Attribute);
                return true;
            }
            _ => {}
        }
        false
    }

    /// Color a directive, or the use of a macro.
    fn directive(&mut self, span: Range<usize>) {
        let name = &self.text[span.start + 1..span.end];
        if !is_directive(name) {
            self.out.push(span.start..span.start + 1, Kind::Operator);
            self.out.push(span.start + 1..span.end, Kind::Identifier);
            return;
        }
        match name {
            "define" => self.define = true,
            "include" => self.include = true,
            "begin_keywords" => self.begin_keywords = true,
            "end_keywords" if self.versions.len() > 1 => {
                self.versions.pop();
            }
            _ => {}
        }
        self.out.push(span, Kind::Keyword);
    }

    /// Color `` `\ `` and what follows it, which is either the escaped
    /// quote `` `\`" `` or a macro with an escaped name, such as
    /// `` `\a+b ``. Return where the escaped quote ends, if it's one.
    /// As with escaped identifiers, the name is only the backslash when
    /// a character that isn't printable ASCII follows it, and there's no
    /// name when a space follows it.
    fn backtick_backslash(&mut self, lex: &mut Lexer<Token>, span: Range<usize>) -> Option<usize> {
        let rest = lex.remainder();
        if rest.starts_with("`\"") {
            lex.bump(2);
            let kind = if self.define {
                Kind::Escape
            } else {
                Kind::Operator
            };
            self.out.push(span.start..span.end + 2, kind);
            return Some(span.end + 2);
        }
        let len = rest
            .bytes()
            .position(|b| !(b'!'..=b'~').contains(&b))
            .unwrap_or(rest.len());
        if !self.space_at(span.end) && self.macro_str.is_none() {
            self.out.push(span.start..span.start + 1, Kind::Operator);
            self.out
                .push(span.start + 1..span.end + len, Kind::Identifier);
        }
        lex.bump(len);
        None
    }

    /// Handle a token inside a macro string. The string gets the string
    /// color, apart from escaped quotes and comments, which the lexer
    /// still finds there.
    fn macro_str_token(
        &mut self,
        lex: &mut Lexer<Token>,
        m: MacroStr,
        token: Result<Token, ()>,
        span: Range<usize>,
    ) {
        match token {
            Ok(Token::Newline) => {
                self.out.push(m.start..span.start, Kind::String);
                self.macro_str = None;
                self.include = false;
                self.define = false;
            }
            Ok(Token::Comment) => {
                self.out.push(m.start..span.start, Kind::String);
                self.out.push(span.clone(), Kind::Comment);
                self.macro_str = Some(MacroStr {
                    start: span.end,
                    ..m
                });
            }
            Ok(Token::MacroQuote) if !m.triple => {
                self.out.push(m.start..span.end, Kind::String);
                self.macro_str = None;
            }
            Ok(Token::MacroTripleQuote) if m.triple => {
                self.out.push(m.start..span.end, Kind::String);
                self.macro_str = None;
            }
            Ok(Token::BacktickBackslash) => {
                self.out.push(m.start..span.start, Kind::String);
                let start = self.backtick_backslash(lex, span.clone());
                self.macro_str = Some(MacroStr {
                    start: start.unwrap_or(span.start),
                    ..m
                });
            }
            _ => {}
        }
    }

    /// Color a string and the escapes in it.
    fn string(&mut self, span: Range<usize>) {
        for (part, r) in Part::lexer(&self.text[span.clone()]).spanned() {
            let kind = match part {
                Ok(Part::Escape) => Kind::Escape,
                _ => Kind::String,
            };
            self.out
                .push(span.start + r.start..span.start + r.end, kind);
        }
    }

    fn finish(&mut self) {
        if let Some(m) = self.macro_str {
            self.out.push(m.start..self.text.len(), Kind::String);
        }
    }
}

pub fn lex(text: &str, lang: Language, out: &mut Tokens) {
    let version = match lang {
        Language::Verilog => Version::V2005,
        _ => Version::Sv2012,
    };
    let mut state = State {
        text,
        out,
        versions: vec![version],
        digits: Digits::None,
        include: false,
        begin_keywords: false,
        define: false,
        attr: None,
        macro_str: None,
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
    fn tokens_in(lang: Language, text: &str) -> Vec<(&str, Kind)> {
        let mut out = Tokens::default();
        lex(text, lang, &mut out);
        out.colored(text)
    }

    fn tokens(text: &str) -> Vec<(&str, Kind)> {
        tokens_in(Language::SystemVerilog, text)
    }

    fn kinds_in(lang: Language, text: &str, kind: Kind) -> Vec<&str> {
        tokens_in(lang, text)
            .into_iter()
            .filter(|&(_, k)| k == kind)
            .map(|(t, _)| t)
            .collect()
    }

    fn kinds_of(text: &str, kind: Kind) -> Vec<&str> {
        kinds_in(Language::SystemVerilog, text, kind)
    }

    fn identifiers_in(lang: Language, text: &str) -> Vec<&str> {
        let mut out = Tokens::default();
        lex(text, lang, &mut out);
        out.identifiers(text)
    }

    fn identifiers(text: &str) -> Vec<&str> {
        identifiers_in(Language::SystemVerilog, text)
    }

    #[test]
    fn lexes_a_module() {
        use Kind::*;
        let text = "module m #(int W = 8) (input logic [W-1:0] d, output q);\n  \
                    always_ff @(posedge clk) q <= d[0] ? 1'b1 : '0;\nendmodule";
        assert_eq!(
            tokens(text),
            [
                ("module", Keyword),
                ("#", Operator),
                ("(", Punctuation),
                ("int", Keyword),
                ("=", Operator),
                ("8", Number),
                (")", Punctuation),
                ("(", Punctuation),
                ("input", Keyword),
                ("logic", Keyword),
                ("[", Punctuation),
                ("-", Operator),
                ("1", Number),
                (":", Punctuation),
                ("0", Number),
                ("]", Punctuation),
                (",", Punctuation),
                ("output", Keyword),
                (");", Punctuation),
                ("always_ff", Keyword),
                ("@", Operator),
                ("(", Punctuation),
                ("posedge", Keyword),
                (")", Punctuation),
                ("<=", Operator),
                ("[", Punctuation),
                ("0", Number),
                ("]", Punctuation),
                ("?", Operator),
                ("1'b1", Number),
                (":", Punctuation),
                ("'0", Number),
                (";", Punctuation),
                ("endmodule", Keyword),
            ]
        );
        assert_eq!(
            identifiers(text),
            ["m", "W", "W", "d", "q", "clk", "q", "d"]
        );
    }

    #[test]
    fn keywords_depend_on_the_language() {
        let text = "wire logic bit uwire generate config null this soft byte";
        assert_eq!(
            kinds_in(Language::Verilog, text, Kind::Keyword),
            ["wire", "uwire", "generate", "config"]
        );
        assert_eq!(
            identifiers_in(Language::Verilog, text),
            ["logic", "bit", "null", "this", "soft", "byte"]
        );
        assert_eq!(
            kinds_of(text, Kind::Keyword),
            [
                "wire", "logic", "bit", "uwire", "generate", "config", "this", "soft", "byte"
            ]
        );
        assert_eq!(kinds_of(text, Kind::Constant), ["null"]);
        // Names can hold `$` and digits, so these are names.
        assert_eq!(
            identifiers("wire$ wire1 _wire"),
            ["wire$", "wire1", "_wire"]
        );
    }

    #[test]
    fn begin_keywords_changes_the_keywords() {
        let text = "`begin_keywords \"1364-1995\"\nlogic generate\n\
                    `begin_keywords \"1800-2005\"\nlogic checker\n`end_keywords\n\
                    logic generate\n`end_keywords\nlogic generate\n`end_keywords\nlogic";
        assert_eq!(
            identifiers(text),
            ["logic", "generate", "checker", "logic", "generate"]
        );
        assert_eq!(
            kinds_of(text, Kind::Keyword)
                .into_iter()
                .filter(|k| !k.starts_with('`'))
                .collect::<Vec<_>>(),
            ["logic", "logic", "generate", "logic"]
        );
        // 1364-2001-noconfig leaves out the keywords of configurations.
        assert_eq!(
            identifiers(
                "`begin_keywords \"1364-2001-noconfig\" config generate\n\
                 `begin_keywords \"1364-2001\" config"
            ),
            ["config"]
        );
        // The version is the next token, maybe on a later line, and must
        // be one that the standards name.
        assert_eq!(
            identifiers(
                "`begin_keywords\n\"1364-1995\" logic `begin_keywords x \"1800-2005\" bit \
                 `begin_keywords \"x\" bit"
            ),
            ["logic", "x", "bit", "bit"]
        );
    }

    #[test]
    fn comments() {
        assert_eq!(
            tokens("a // b /* c\n/* d\n // e */ f /* g /* h */ */"),
            [
                ("// b /* c", Kind::Comment),
                ("/* d\n // e */", Kind::Comment),
                ("/* g /* h */", Kind::Comment),
                ("*/", Kind::Operator),
            ]
        );
        assert_eq!(tokens("/* open\n"), [("/* open\n", Kind::Comment)]);
    }

    #[test]
    fn strings_and_escapes() {
        assert_eq!(
            tokens(r#""a\n\t\\\"\v\f\a" "\101\7\x41\xa" "\q\%\x\8""#),
            [
                ("\"a", Kind::String),
                ("\\n\\t\\\\\\\"\\v\\f\\a", Kind::Escape),
                ("\"", Kind::String),
                ("\"", Kind::String),
                ("\\101\\7\\x41\\xa", Kind::Escape),
                ("\"", Kind::String),
                ("\"\\q\\%\\x\\8\"", Kind::String),
            ]
        );
        // A backslash carries a string on to the next line. Otherwise one
        // without its closing quote ends with its line.
        assert_eq!(
            tokens("\"a\\\nb\\\r\nc\" \"open\nx = 1"),
            [
                ("\"a", Kind::String),
                ("\\\n", Kind::Escape),
                ("b", Kind::String),
                ("\\\r\n", Kind::Escape),
                ("c\"", Kind::String),
                ("\"open", Kind::String),
                ("=", Kind::Operator),
                ("1", Kind::Number),
            ]
        );
        assert_eq!(tokens("\"open\\"), [("\"open\\", Kind::String)]);
    }

    #[test]
    fn triple_quoted_strings() {
        assert_eq!(
            tokens("\"\"\"a \"b\" \"\"\n\\n\"\"\" x \"\" \"\"\"open\n"),
            [
                ("\"\"\"a \"b\" \"\"\n", Kind::String),
                ("\\n", Kind::Escape),
                ("\"\"\"", Kind::String),
                ("\"\"", Kind::String),
                ("\"\"\"open\n", Kind::String),
            ]
        );
    }

    #[test]
    fn numbers() {
        assert_eq!(
            kinds_of(
                "12 1_000 0.5 1.5e3 2E-2 1e5 1. 1.e 3.0e+ 10ns 1.5ps 2s 1step 7ms",
                Kind::Number
            ),
            [
                "12", "1_000", "0.5", "1.5e3", "2E-2", "1e5", "1.", "1.e", "3.0e+", "10ns",
                "1.5ps", "2s", "1step", "7ms"
            ]
        );
        // An exponent needs a digit when there's no period. A unit needn't
        // end a word.
        assert_eq!(
            tokens("1e 1e+ 1sx 1steps 1ens"),
            [
                ("1", Kind::Number),
                ("1", Kind::Number),
                ("+", Kind::Operator),
                ("1s", Kind::Number),
                ("1step", Kind::Number),
                ("1", Kind::Number),
            ]
        );
        assert_eq!(
            identifiers("1e 1e+ 1sx 1steps 1ens"),
            ["e", "e", "x", "s", "ens"]
        );
    }

    #[test]
    fn numbers_with_bases() {
        assert_eq!(
            kinds_of(
                "8'hFF 'b1010_x?z0 16'sd5 'o17 4'B10?? 'hDEAD_beef 'SH7f 's 'h1e5",
                Kind::Number
            ),
            [
                "8'hFF",
                "'b1010_x?z0",
                "16'sd5",
                "'o17",
                "4'B10??",
                "'hDEAD_beef",
                "'SH7f",
                "'s",
                "'h1e5"
            ]
        );
        // The size, the base and the digits can have spaces, comments and
        // line breaks between them, but the digits can't.
        assert_eq!(
            tokens("8 'h FF 'h /* c */\nab c 'b 1 0"),
            [
                ("8", Kind::Number),
                ("'h", Kind::Number),
                ("FF", Kind::Number),
                ("'h", Kind::Number),
                ("/* c */", Kind::Comment),
                ("ab", Kind::Number),
                ("'b", Kind::Number),
                ("1", Kind::Number),
                ("0", Kind::Number),
            ]
        );
        assert_eq!(identifiers("8 'h FF 'h /* c */\nab c 'b 1 0"), ["c"]);
        // Outside a macro, the preprocessor drops continuations and
        // `` `` ``, so digits can come after them. It doesn't drop
        // characters that start no token.
        assert_eq!(
            kinds_of("'h\\\nFF 'h `` 1 'h é FF 'h \\ FF", Kind::Number),
            ["'h", "FF", "'h", "1", "'h", "'h"]
        );
        // A keyword can't be digits.
        assert_eq!(
            tokens("'d begin"),
            [("'d", Kind::Number), ("begin", Kind::Keyword)]
        );
        // The digits of a hexadecimal number end at a sign, even when the
        // lexer read a real number.
        assert_eq!(
            tokens("'h 3e+2 'h3E-_2 'd 3e+2"),
            [
                ("'h", Kind::Number),
                ("3e", Kind::Number),
                ("+", Kind::Operator),
                ("2", Kind::Number),
                ("'h3E", Kind::Number),
                ("-", Kind::Operator),
                ("'d", Kind::Number),
                ("3e+2", Kind::Number),
            ]
        );
        assert_eq!(
            tokens("'h?3e+2"),
            [
                ("'h?3e", Kind::Number),
                ("+", Kind::Operator),
                ("2", Kind::Number),
            ]
        );
        assert_eq!(identifiers("'h3E-_2"), ["_2"]);
    }

    #[test]
    fn apostrophes() {
        assert_eq!(
            tokens("'{1, '1} int'(x) 'x 'Z '2"),
            [
                ("'{", Kind::Punctuation),
                ("1", Kind::Number),
                (",", Kind::Punctuation),
                ("'1", Kind::Number),
                ("}", Kind::Punctuation),
                ("int", Kind::Keyword),
                ("'", Kind::Operator),
                ("(", Kind::Punctuation),
                (")", Kind::Punctuation),
                ("'x", Kind::Number),
                ("'Z", Kind::Number),
                ("'", Kind::Operator),
                ("2", Kind::Number),
            ]
        );
    }

    #[test]
    fn escaped_and_system_names() {
        assert_eq!(
            identifiers("\\bus[0] \\a+b\n\\x\t\\begin \\é"),
            ["\\bus[0]", "\\a+b", "\\x", "\\begin", "\\"]
        );
        // A backslash before a space is nothing.
        assert_eq!(identifiers("\\ x \\"), ["x"]);
        assert_eq!(
            tokens("$display(\"x\"); $unit::a q[$] $ $$a"),
            [
                ("$display", Kind::Keyword),
                ("(", Kind::Punctuation),
                ("\"x\"", Kind::String),
                (");", Kind::Punctuation),
                ("$unit", Kind::Keyword),
                ("::", Kind::Punctuation),
                ("[", Kind::Punctuation),
                ("$", Kind::Constant),
                ("]", Kind::Punctuation),
                ("$", Kind::Constant),
                ("$$a", Kind::Keyword),
            ]
        );
    }

    #[test]
    fn directives_and_macros() {
        use Kind::*;
        let text = "`define MAX(a, b) ((a) > (b) ? (a) : (b))\n`ifdef X\n`MAX(1, 2)\n`endif";
        assert_eq!(
            tokens(text)
                .into_iter()
                .filter(|(_, k)| *k != Punctuation)
                .collect::<Vec<_>>(),
            [
                ("`define", Keyword),
                (">", Operator),
                ("?", Operator),
                ("`ifdef", Keyword),
                ("`", Operator),
                ("1", Number),
                ("2", Number),
                ("`endif", Keyword),
            ]
        );
        assert_eq!(
            identifiers(text),
            ["MAX", "a", "b", "a", "b", "a", "b", "X", "MAX"]
        );
        assert_eq!(
            tokens("`define C(x) x``_y \\\n  + 1 `\\a+b `__FILE__ ` x"),
            [
                ("`define", Keyword),
                ("(", Punctuation),
                (")", Punctuation),
                ("``", Operator),
                ("+", Operator),
                ("1", Number),
                ("`", Operator),
                ("`", Operator),
            ]
        );
        assert_eq!(
            identifiers("`define C(x) x``_y \\\n  + 1 `\\a+b `__FILE__ ` x"),
            ["C", "x", "x", "_y", "\\a+b", "__FILE__", "x"]
        );
        // The name is only the backslash before a character that isn't
        // printable ASCII, and there's none before a space.
        assert_eq!(identifiers("`\\é `\\ x"), ["\\", "x"]);
        assert_eq!(kinds_of("`\\é `\\ x", Kind::Operator), ["`"]);
    }

    #[test]
    fn included_file_names() {
        assert_eq!(
            tokens("`include \"a\\b.svh\"\n`include <c/d.vh> // e\n`include\n<f>"),
            [
                ("`include", Kind::Keyword),
                ("\"a\\b.svh\"", Kind::String),
                ("`include", Kind::Keyword),
                ("<c/d.vh>", Kind::String),
                ("// e", Kind::Comment),
                ("`include", Kind::Keyword),
                ("<", Kind::Operator),
                (">", Kind::Operator),
            ]
        );
        // `<` without `>` on its line is no file name.
        assert_eq!(
            tokens("`include <a\n>"),
            [
                ("`include", Kind::Keyword),
                ("<", Kind::Operator),
                (">", Kind::Operator),
            ]
        );
    }

    #[test]
    fn macro_strings() {
        use Kind::*;
        assert_eq!(
            tokens("`define S(x) `\"x is `\\`\"bad`\\`\" // c\n\"a\""),
            [
                ("`define", Keyword),
                ("(", Punctuation),
                (")", Punctuation),
                ("`\"x is ", String),
                ("`\\`\"", Escape),
                ("bad", String),
                ("`\\`\"", Escape),
                (" ", String),
                ("// c", Comment),
                ("\"a\"", String),
            ]
        );
        // A macro string ends with another `" or with the body of the
        // macro, which continuations carry on to the next line.
        assert_eq!(
            tokens("`define A `\"a \\\n b`\" c `\"d\ne"),
            [
                ("`define", Keyword),
                ("`\"a \\\n b`\"", String),
                ("`\"d", String)
            ]
        );
        assert_eq!(
            tokens("`define A `\"\"\"a `\" \\\n b`\"\"\" c `\"\"\"d\ne"),
            [
                ("`define", Keyword),
                ("`\"\"\"a `\" \\\n b`\"\"\"", String),
                ("`\"\"\"d", String)
            ]
        );
        assert_eq!(
            tokens("`define A `\"open"),
            [("`define", Keyword), ("`\"open", String)]
        );
        // Outside a macro, their quotes mean nothing.
        assert_eq!(
            tokens("`\"a`\" `\\`\""),
            [("`\"", Operator), ("`\"", Operator), ("`\\`\"", Operator)]
        );
    }

    #[test]
    fn attributes() {
        use Kind::*;
        assert_eq!(
            tokens("(* full_case, keep = 1, src = \"a\", f = g(h, i) *) case"),
            [
                ("(*", Attribute),
                ("full_case", Attribute),
                (",", Punctuation),
                ("keep", Attribute),
                ("=", Operator),
                ("1", Number),
                (",", Punctuation),
                ("src", Attribute),
                ("=", Operator),
                ("\"a\"", String),
                (",", Punctuation),
                ("f", Attribute),
                ("=", Operator),
                ("(", Punctuation),
                (",", Punctuation),
                (")", Punctuation),
                ("*)", Attribute),
                ("case", Keyword),
            ]
        );
        assert_eq!(
            identifiers("(* a = b, c = d(e, f) *)"),
            ["b", "d", "e", "f"]
        );
        // These hold no attributes.
        assert_eq!(
            kinds_of("@(*) @(* ) @( * ) (**) (*= (*>", Attribute),
            [] as [&str; 0]
        );
        // A `;` ends an attribute that has no end.
        assert_eq!(kinds_of("(* a, b; c, d *)", Attribute), ["(*", "a", "b"]);
    }

    #[test]
    fn operators() {
        assert_eq!(
            kinds_of(
                "a <<<= b; c !=? d; e |-> f |=> g; h ##[1:$] i; j #-# k #=# l; m +/- n; \
                 o -> p ->> q <-> r; s &&& t; u ~^ v ^~ w; x.* y *> z; a+:b-:c @@ d",
                Kind::Operator
            ),
            [
                "<<<=", "!=?", "|->", "|=>", "##", "#-#", "#=#", "+/-", "->", "->>", "<->", "&&&",
                "~^", "^~", "*", "*>", "+:", "-:", "@@"
            ]
        );
        // A colon starts `::`, `:=` and `:/`, but not before a comment.
        assert_eq!(
            tokens("a::b c := d e :/ f g://h\ni:/*j*/"),
            [
                ("::", Kind::Punctuation),
                (":=", Kind::Operator),
                (":/", Kind::Operator),
                (":", Kind::Punctuation),
                ("//h", Kind::Comment),
                (":", Kind::Punctuation),
                ("/*j*/", Kind::Comment),
            ]
        );
    }

    #[test]
    fn finds_verilog_by_its_text() {
        assert!(looks_like_verilog("module a;\n  endmodule // a"));
        assert!(looks_like_verilog("// x\n`ifndef A_VH\n"));
        assert!(looks_like_verilog("\tendfunction\r\n"));
        assert!(!looks_like_verilog("Module M.\nEnd M.\n"));
        assert!(!looks_like_verilog("Context `{Monad M}.\nendmodules"));
        assert!(!looks_like_verilog("(* module\n   system *)"));
    }

    #[test]
    fn marks_plain_identifiers() {
        let text = "`include \"a.svh\"\nmodule m (* k *) (input \\b c);\n\
                    assign x = `M(y) + 4'hFF + $f(z);\nendmodule";
        assert_eq!(identifiers(text), ["m", "\\b", "c", "x", "M", "y", "z"]);
    }
}
