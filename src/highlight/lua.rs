//! A lexer for Lua.
//!
//! It follows the lexer of Lua 5.5, `llex.c`, to find where tokens start
//! and end, and reads files as `luaL_loadfile` does, which skips a
//! byte order mark and a first line that starts with `#`.
//!
//! Two things depend on more than the token itself. `global` is a
//! keyword only where a statement can start and a declaration follows,
//! since Lua 5.5 keeps it a name everywhere else for older code. The
//! attributes of a declaration, as in `local x <const>`, get the
//! attribute color rather than looking like comparisons. Everything
//! else gets its color from the token alone.
//!
//! Without a parser we can't know what an identifier names, so every
//! other name gets a color from its name (see `Kind::Identifier`).

use std::ops::Range;

use logos::{Lexer, Logos};

use super::{Kind, Tokens};

#[derive(Logos, Debug, Clone, Copy, PartialEq, Eq)]
#[logos(skip r"[ \t\n\r\x0B\x0C]+")]
enum Token {
    #[token("--", comment)]
    Comment,

    #[token("\"", |lex| bump_string(lex, b'"'))]
    #[token("'", |lex| bump_string(lex, b'\''))]
    Str,

    // A long string such as `[[a]]` or `[==[a]==]`, which has no
    // escapes.
    #[regex(r"\[=*\[", |lex| bump_long(lex, lex.slice().len() - 2))]
    LongStr,

    // The lexer takes digits, hexadecimal letters, periods, and a sign
    // after an exponent's letter, and checks the number afterwards. The
    // letter of the exponent is `p` in a hexadecimal number and `e`
    // otherwise, where `e` is also a digit. Lua stops a number with an
    // error when a letter comes right after it, so the rest of a name
    // that comes right after is part of the number here. That way
    // suffixes of LuaJIT such as `1ULL` and `2i` are numbers too.
    #[regex(r"[0-9]([eE][+-]?|[0-9a-fA-F.])*[a-zA-Z0-9_]*")]
    #[regex(r"\.[0-9]([eE][+-]?|[0-9a-fA-F.])*[a-zA-Z0-9_]*")]
    #[regex(r"0[xX]([pP][+-]?|[0-9a-fA-F.])*[a-zA-Z0-9_]*")]
    Number,

    // Kept apart from the other operators, since they also bracket an
    // attribute.
    #[token("<")]
    Lt,
    #[token(">")]
    Gt,

    #[regex(r"[+\-*/%^#&~|=]|//|==|~=|<=|>=|<<|>>|\.\.")]
    Operator,

    // The arguments of a function with any number of them, which is an
    // expression.
    #[token("...")]
    Vararg,

    #[regex(r"[()\[\]{};:,.]|::")]
    Punctuation,

    // Lua itself only takes ASCII letters, but LuaJIT, and Lua built
    // with `LUA_UCID`, take other characters in names too.
    #[regex(r"[a-zA-Z_\u{80}-\u{10FFFF}][a-zA-Z0-9_\u{80}-\u{10FFFF}]*")]
    Name,

    // Logos prefers the longest match, so a name that starts with a
    // keyword is still a name.
    #[token("and")]
    #[token("break")]
    #[token("do")]
    #[token("else")]
    #[token("elseif")]
    #[token("end")]
    #[token("for")]
    #[token("function")]
    #[token("goto")]
    #[token("if")]
    #[token("in")]
    #[token("local")]
    #[token("not")]
    #[token("or")]
    #[token("repeat")]
    #[token("return")]
    #[token("then")]
    #[token("until")]
    #[token("while")]
    Keyword,

    #[token("true")]
    #[token("false")]
    #[token("nil")]
    Constant,
}

/// Skip the rest of a comment after its `--`. It's a long comment when
/// a long bracket such as `[[` or `[=[` opens it, and otherwise it ends
/// with its line.
fn comment(lex: &mut Lexer<Token>) {
    let rest = lex.remainder().as_bytes();
    if let Some(level) = long_bracket(rest) {
        lex.bump(level + 2);
        bump_long(lex, level);
    } else {
        lex.bump(
            rest.iter()
                .position(|&b| b == b'\n' || b == b'\r')
                .unwrap_or(rest.len()),
        );
    }
}

/// The level of a long bracket such as `[==[` at the start of `s`,
/// which is how many `=` it has.
fn long_bracket(s: &[u8]) -> Option<usize> {
    let level = s.get(1..)?.iter().take_while(|&&b| b == b'=').count();
    (s[0] == b'[' && s.get(level + 1) == Some(&b'[')).then_some(level)
}

/// Skip to the end of a long string or comment of the given level. One
/// that isn't closed goes on to the end of the text.
fn bump_long(lex: &mut Lexer<Token>, level: usize) {
    let rest = lex.remainder();
    let close = format!("]{}]", "=".repeat(level));
    lex.bump(rest.find(&close).map_or(rest.len(), |i| i + close.len()));
}

fn bump_string(lex: &mut Lexer<Token>, quote: u8) {
    // The string starts with the quote that the lexer just read.
    let start = lex.span().start;
    let end = short_string(&lex.source().as_bytes()[start..], quote, |_| {});
    lex.bump(end - 1);
}

/// The length of the short string that starts at `s`, after its opening
/// `quote`, and each escape in it. A string can't go on to the next line
/// except through an escape, so one without its closing quote ends with
/// its line.
fn short_string(s: &[u8], quote: u8, mut escape: impl FnMut(Range<usize>)) -> usize {
    let mut i = 1;
    while i < s.len() {
        match s[i] {
            b'\n' | b'\r' => return i,
            b'\\' => match escape_len(&s[i + 1..]) {
                Some(n) => {
                    escape(i..i + 1 + n);
                    i += 1 + n;
                }
                // Lua stops with an error at one it doesn't know. Quotes
                // and line breaks can always be escaped, so whatever
                // comes after the backslash can't end the string.
                None => i += 1,
            },
            b if b == quote => return i + 1,
            _ => i += 1,
        }
    }
    s.len()
}

/// How long the escape is whose backslash comes right before `s`, not
/// counting the backslash, or `None` if Lua doesn't take it.
fn escape_len(s: &[u8]) -> Option<usize> {
    let hex = |i: usize| s.get(i).is_some_and(u8::is_ascii_hexdigit);
    match *s.first()? {
        b'a' | b'b' | b'f' | b'n' | b'r' | b't' | b'v' | b'\\' | b'"' | b'\'' => Some(1),
        // A line break in the string, where `\r\n` and `\n\r` count as
        // one.
        b'\n' | b'\r' => match s.get(..2) {
            Some(b"\r\n" | b"\n\r") => Some(2),
            _ => Some(1),
        },
        b'x' => (hex(1) && hex(2)).then_some(3),
        // `\z` skips the spaces and line breaks after it.
        b'z' => Some(1 + s[1..].iter().take_while(|b| is_space(**b)).count()),
        // A code point of up to 31 bits, as in `\u{7FFFFFFF}`, with any
        // number of leading zeros.
        b'u' => {
            if s.get(1) != Some(&b'{') || !hex(2) {
                return None;
            }
            let digits = s[2..].iter().take_while(|b| b.is_ascii_hexdigit()).count();
            // Lua checks the value before it adds each digit.
            s[2..2 + digits].iter().try_fold(0u32, |v, &d| {
                let d = (d as char).to_digit(16)?;
                (v <= 0x7FF_FFFF).then_some(v << 4 | d)
            })?;
            (s.get(2 + digits) == Some(&b'}')).then_some(3 + digits)
        }
        // Up to three decimal digits, for a byte.
        b'0'..=b'9' => {
            let digits = s.iter().take(3).take_while(|b| b.is_ascii_digit()).count();
            let value = s[..digits]
                .iter()
                .fold(0u32, |v, d| v * 10 + u32::from(d - b'0'));
            (value <= 255).then_some(digits)
        }
        _ => None,
    }
}

fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'\x0B' | b'\x0C')
}

/// What a significant token turned out to be, where its color depends
/// on the tokens around it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Plain,
    /// `global` that starts a declaration.
    Global,
    /// Part of an attribute before the names of a declaration, as in
    /// `local <const> x`.
    Prefix,
    /// Part of an attribute after a name, as in `local x <const>`.
    Postfix,
    /// The `*` of `global *`, which declares every name.
    Star,
}

/// Where we are in the names of a `local` or `global` declaration,
/// `local [attrib] name [attrib] {, name [attrib]}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decl {
    None,
    /// Right after `local` or `global`.
    Start,
    /// After a prefix attribute or a comma.
    Name,
    /// After a name.
    AfterName,
    /// After a postfix attribute.
    AfterAttribute,
}

pub fn lex(text: &str, out: &mut Tokens) {
    // `luaL_loadfile` skips a byte order mark, and then the first line
    // if it starts with `#`, as in `#!/usr/bin/env lua`. It keeps the
    // line break, so the lexer starts there.
    let mut start = if text.starts_with('\u{feff}') { 3 } else { 0 };
    if text[start..].starts_with('#') {
        let end = text[start..].find('\n').map_or(text.len(), |i| start + i);
        out.push(start..end, Kind::Comment);
        start = end;
    }
    let text = &text[start..];

    let toks: Vec<(Range<usize>, Result<Token, ()>)> =
        Token::lexer(text).spanned().map(|(t, r)| (r, t)).collect();
    let roles = roles(text, &toks);
    for ((r, tok), role) in toks.into_iter().zip(roles) {
        let at = |r: Range<usize>| start + r.start..start + r.end;
        let kind = match (tok, role) {
            (_, Role::Prefix | Role::Postfix) => Kind::Attribute,
            (_, Role::Global) => Kind::Keyword,
            (Ok(Token::Comment), _) => Kind::Comment,
            (Ok(Token::Str), _) => {
                let s = &text.as_bytes()[r.clone()];
                let mut pos = 0;
                short_string(s, s[0], |e| {
                    out.push(at(r.start + pos..r.start + e.start), Kind::String);
                    out.push(at(r.start + e.start..r.start + e.end), Kind::Escape);
                    pos = e.end;
                });
                out.push(at(r.start + pos..r.end), Kind::String);
                continue;
            }
            (Ok(Token::LongStr), _) => Kind::String,
            (Ok(Token::Number), _) => Kind::Number,
            (Ok(Token::Lt | Token::Gt | Token::Operator), _) => Kind::Operator,
            (Ok(Token::Vararg | Token::Constant), _) => Kind::Constant,
            (Ok(Token::Punctuation), _) => Kind::Punctuation,
            (Ok(Token::Name), _) => Kind::Identifier,
            (Ok(Token::Keyword), _) => Kind::Keyword,
            (Err(()), _) => continue,
        };
        out.push(at(r), kind);
    }
}

/// A token that the parser sees, and its text.
type Sig<'a> = (Result<Token, ()>, &'a str);

/// The role of each token, which only differs from `Role::Plain` for
/// `global` and for attributes.
fn roles(text: &str, toks: &[(Range<usize>, Result<Token, ()>)]) -> Vec<Role> {
    let mut roles = vec![Role::Plain; toks.len()];
    // The tokens that the parser sees, without comments, as indices into
    // `toks`.
    let sig: Vec<usize> = (0..toks.len())
        .filter(|&i| toks[i].1 != Ok(Token::Comment))
        .collect();
    let tok = |j: usize| sig.get(j).map(|&i| (toks[i].1, &text[toks[i].0.clone()]));
    let mut decl = Decl::None;
    let mut j = 0;
    while let Some((t, s)) = tok(j) {
        let prev = j
            .checked_sub(1)
            .and_then(|p| Some((tok(p)?, roles[sig[p]])));
        // An attribute is `<`, a name and `>`, in a declaration.
        let attribute = t == Ok(Token::Lt)
            && matches!(tok(j + 1), Some((Ok(Token::Name), _)))
            && matches!(tok(j + 2), Some((Ok(Token::Gt), _)));
        decl = match decl {
            Decl::Start if attribute => {
                for k in j..j + 3 {
                    roles[sig[k]] = Role::Prefix;
                }
                j += 3;
                Decl::Name
            }
            Decl::AfterName if attribute => {
                for k in j..j + 3 {
                    roles[sig[k]] = Role::Postfix;
                }
                j += 3;
                Decl::AfterAttribute
            }
            Decl::Start | Decl::Name if s == "*" => {
                roles[sig[j]] = Role::Star;
                j += 1;
                Decl::None
            }
            Decl::Start | Decl::Name if t == Ok(Token::Name) => {
                j += 1;
                Decl::AfterName
            }
            Decl::AfterName | Decl::AfterAttribute if s == "," => {
                j += 1;
                Decl::Name
            }
            _ if t == Ok(Token::Keyword) && s == "local" => {
                j += 1;
                Decl::Start
            }
            _ if t == Ok(Token::Name)
                && s == "global"
                && starts_statement(prev)
                && starts_declaration(tok(j + 1)) =>
            {
                roles[sig[j]] = Role::Global;
                j += 1;
                Decl::Start
            }
            _ => {
                j += 1;
                Decl::None
            }
        };
    }
    roles
}

/// Whether a statement can start after the token `prev`, as far as we
/// can tell without a parser. Lua has nothing that ends a statement, so
/// one can start after any token that can end an expression. Tokens
/// that start a block can come right before one too.
fn starts_statement(prev: Option<(Sig, Role)>) -> bool {
    let Some(((t, s), role)) = prev else {
        return true;
    };
    match role {
        // `global` and a prefix attribute come before a name.
        Role::Global | Role::Prefix => return false,
        // These can end the declaration.
        Role::Postfix | Role::Star => return true,
        Role::Plain => {}
    }
    match t {
        Ok(
            Token::Name
            | Token::Number
            | Token::Str
            | Token::LongStr
            | Token::Vararg
            | Token::Constant,
        ) => true,
        Ok(Token::Punctuation) => matches!(s, ")" | "]" | "}" | ";" | "::"),
        Ok(Token::Keyword) => matches!(s, "end" | "break" | "do" | "then" | "else" | "repeat"),
        _ => false,
    }
}

/// Whether the token after `global` makes it a declaration. Lua 5.5
/// looks at it to tell `global x` from an expression such as
/// `global.x`. Since `global` isn't reserved there, it can be the name
/// that's declared, as in `global global`.
fn starts_declaration(next: Option<Sig>) -> bool {
    matches!(
        next,
        Some((Ok(Token::Lt | Token::Name), _))
            | Some((Ok(Token::Operator), "*"))
            | Some((Ok(Token::Keyword), "function"))
    )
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
        let text = "local function f(t, ...) return #t > 0 and t[1] or nil end";
        assert_eq!(
            tokens(text),
            [
                ("local", Keyword),
                ("function", Keyword),
                ("(", Punctuation),
                (",", Punctuation),
                ("...", Constant),
                (")", Punctuation),
                ("return", Keyword),
                ("#", Operator),
                (">", Operator),
                ("0", Number),
                ("and", Keyword),
                ("[", Punctuation),
                ("1", Number),
                ("]", Punctuation),
                ("or", Keyword),
                ("nil", Constant),
                ("end", Keyword),
            ]
        );
        assert_eq!(identifiers(text), ["f", "t", "t", "t"]);
    }

    #[test]
    fn comments() {
        assert_eq!(
            tokens("x -- y \"z\n--[[ a\nb ]] y --[==[ ]] ]=] ]==] z"),
            [
                ("-- y \"z", Kind::Comment),
                ("--[[ a\nb ]]", Kind::Comment),
                ("--[==[ ]] ]=] ]==]", Kind::Comment),
            ]
        );
        // Without a second `[`, it's a line comment.
        assert_eq!(
            tokens("--[= a\nb --[ c\r\nd"),
            [("--[= a", Kind::Comment), ("--[ c", Kind::Comment)]
        );
        // A long comment without its end goes on to the end of the text.
        assert_eq!(tokens("--[[ a\n]=]"), [("--[[ a\n]=]", Kind::Comment)]);
        assert_eq!(
            tokens("a - -b"),
            [("-", Kind::Operator), ("-", Kind::Operator)]
        );
    }

    #[test]
    fn first_line() {
        assert_eq!(
            tokens("#!/usr/bin/env lua\nprint(#t)"),
            [
                ("#!/usr/bin/env lua", Kind::Comment),
                ("(", Kind::Punctuation),
                ("#", Kind::Operator),
                (")", Kind::Punctuation),
            ]
        );
        assert_eq!(tokens("\u{feff}# a\r\nb"), [("# a\r", Kind::Comment)]);
        assert_eq!(tokens("#"), [("#", Kind::Comment)]);
        assert_eq!(identifiers("\u{feff}x"), ["x"]);
        // Only the first line.
        assert_eq!(tokens("x\n#y"), [("#", Kind::Operator)]);
    }

    #[test]
    fn strings_and_escapes() {
        use Kind::*;
        assert_eq!(
            tokens(r#""a\n\"b" '\x7f\u{1F600}\065\9' "\q\x1\u{}\256\u{80000000}""#),
            [
                ("\"a", String),
                ("\\n\\\"", Escape),
                ("b\"", String),
                ("'", String),
                ("\\x7f\\u{1F600}\\065\\9", Escape),
                ("'", String),
                ("\"\\q\\x1\\u{}\\256\\u{80000000}\"", String),
            ]
        );
        assert_eq!(
            tokens(r#""\u{7FFFFFFF}\u{000000000041}\1234""#),
            [
                ("\"", String),
                ("\\u{7FFFFFFF}\\u{000000000041}\\123", Escape),
                ("4\"", String),
            ]
        );
        // A string can go on to the next line through an escaped line
        // break, or `\z`, which skips the spaces and line breaks after it.
        assert_eq!(
            tokens("'a\\\r\nb\\\n\rc' \"d\\z \n\t e\""),
            [
                ("'a", String),
                ("\\\r\n", Escape),
                ("b", String),
                ("\\\n\r", Escape),
                ("c'", String),
                ("\"d", String),
                ("\\z \n\t ", Escape),
                ("e\"", String),
            ]
        );
        // Otherwise, one without its closing quote ends with its line.
        assert_eq!(
            tokens("\"open\nx = 'a\ry\"\\"),
            [
                ("\"open", String),
                ("=", Operator),
                ("'a", String),
                ("\"\\", String),
            ]
        );
    }

    #[test]
    fn long_strings() {
        assert_eq!(
            tokens("x = [[a\\n]] .. [==[\n]]\n]=]]==] [=x"),
            [
                ("=", Kind::Operator),
                ("[[a\\n]]", Kind::String),
                ("..", Kind::Operator),
                ("[==[\n]]\n]=]]==]", Kind::String),
                ("[", Kind::Punctuation),
                ("=", Kind::Operator),
            ]
        );
        assert_eq!(tokens("[=[ a ]]"), [("[=[ a ]]", Kind::String)]);
        assert_eq!(
            tokens("t[ [[k]] ]"),
            [
                ("[", Kind::Punctuation),
                ("[[k]]", Kind::String),
                ("]", Kind::Punctuation),
            ]
        );
    }

    #[test]
    fn numbers() {
        assert_eq!(
            kinds_of(
                "3 345 0xff 0xBEBADA 3.0 3.1416 314.16e-2 0.31416E1 34e1 0x0.1E 0xA23p-4 \
                 0X1.921FB54442D18P+1 .5 5. a.b",
                Kind::Number
            ),
            [
                "3",
                "345",
                "0xff",
                "0xBEBADA",
                "3.0",
                "3.1416",
                "314.16e-2",
                "0.31416E1",
                "34e1",
                "0x0.1E",
                "0xA23p-4",
                "0X1.921FB54442D18P+1",
                ".5",
                "5.",
            ]
        );
        // In a hexadecimal number, `e` is a digit, so a sign after it
        // isn't part of the number.
        assert_eq!(
            tokens("0x1e+2"),
            [
                ("0x1e", Kind::Number),
                ("+", Kind::Operator),
                ("2", Kind::Number)
            ]
        );
        // Lua reads these as one number each, and rejects them.
        assert_eq!(
            kinds_of("1..2 3abc 0x1p4x 1ULL 0x10LL 2i 1_000", Kind::Number),
            ["1..2", "3abc", "0x1p4x", "1ULL", "0x10LL", "2i", "1_000"]
        );
        assert_eq!(
            tokens("a..1 ...5"),
            [
                ("..", Kind::Operator),
                ("1", Kind::Number),
                ("...", Kind::Constant),
                ("5", Kind::Number),
            ]
        );
    }

    #[test]
    fn keywords_and_names() {
        assert_eq!(
            tokens("for i = 1, n do goto continue end ::continue:: until true elseif false"),
            [
                ("for", Kind::Keyword),
                ("=", Kind::Operator),
                ("1", Kind::Number),
                (",", Kind::Punctuation),
                ("do", Kind::Keyword),
                ("goto", Kind::Keyword),
                ("end", Kind::Keyword),
                ("::", Kind::Punctuation),
                ("::", Kind::Punctuation),
                ("until", Kind::Keyword),
                ("true", Kind::Constant),
                ("elseif", Kind::Keyword),
                ("false", Kind::Constant),
            ]
        );
        assert_eq!(
            identifiers("ends nil_ _ENV self éfor x·y"),
            ["ends", "nil_", "_ENV", "self", "éfor", "x·y"]
        );
    }

    #[test]
    fn operators() {
        assert_eq!(
            kinds_of(
                "a // b ~= c ~ d << e >> f <= g >= h == i & j | k ^ l % m .. n",
                Kind::Operator
            ),
            [
                "//", "~=", "~", "<<", ">>", "<=", ">=", "==", "&", "|", "^", "%", ".."
            ]
        );
        assert_eq!(
            tokens("a.b:c{} $ ! @"),
            [
                (".", Kind::Punctuation),
                (":", Kind::Punctuation),
                ("{}", Kind::Punctuation),
            ]
        );
    }

    #[test]
    fn attributes() {
        use Kind::*;
        assert_eq!(
            tokens("local x <const>, y <close> = 1"),
            [
                ("local", Keyword),
                ("<const>", Attribute),
                (",", Punctuation),
                ("<close>", Attribute),
                ("=", Operator),
                ("1", Number),
            ]
        );
        assert_eq!(
            kinds_of("local < const > x, y --[[ c ]] <const>", Attribute),
            ["<", "const", ">", "<const>"]
        );
        // Elsewhere, they're comparisons.
        assert_eq!(
            kinds_of(
                "local x = a <b> c; f(x <y> z); if a < b > c then end",
                Attribute
            ),
            [] as [&str; 0]
        );
        assert_eq!(
            kinds_of("local <const> x <close>, y", Attribute),
            ["<const>", "<close>"]
        );
        assert_eq!(
            kinds_of("local function f <a> b", Attribute),
            [] as [&str; 0]
        );
    }

    #[test]
    fn global() {
        use Kind::*;
        assert_eq!(
            tokens("global x; global <const> *; global function f() end"),
            [
                ("global", Keyword),
                (";", Punctuation),
                ("global", Keyword),
                ("<const>", Attribute),
                ("*", Operator),
                (";", Punctuation),
                ("global", Keyword),
                ("function", Keyword),
                ("()", Punctuation),
                ("end", Keyword),
            ]
        );
        // `global` is a name everywhere else.
        assert_eq!(
            kinds_of(
                "global.x = global; f(global) global(); local global = 1; return global * 2; \
                 x = a .. global; t.global = 1; function global() end; ::global::",
                Keyword
            ),
            ["local", "return", "function", "end"]
        );
        // A statement can start after any expression, and `global` can
        // be the name that's declared.
        assert_eq!(
            kinds_of(
                "x = y global z; f() global global; do global <close> x end",
                Keyword
            ),
            ["global", "global", "do", "global", "end"]
        );
        assert_eq!(
            kinds_of("local x <const> global y; global <const> global", Keyword),
            ["local", "global", "global"]
        );
        assert_eq!(
            kinds_of("global * global x; y = 1 * global", Keyword),
            ["global", "global"]
        );
        assert_eq!(identifiers("global global, global"), ["global", "global"]);
    }
}
