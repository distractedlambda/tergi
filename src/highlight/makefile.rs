//! A lexer for Makefiles, as GNU make 4.4.1 reads them.
//!
//! `eval` in `read.c` reads a makefile one logical line at a time, and
//! decides what each line is: a line of a recipe, a variable assignment,
//! a directive such as `include` or `ifeq`, or a rule. The lexer goes
//! over the lines in the same way, with the same state that `eval` keeps
//! for that, and with ports of the functions it calls, such as
//! `readline`, `collapse_continuations`, `find_map_unquote`,
//! `parse_variable_definition` and `get_next_mword`.
//!
//! Make expands the references in some lines before it knows what they
//! are, and their values can change what a line means. The lexer can't
//! know the values, so it reads each reference as a plain word. It also
//! reads every branch of a conditional, where make skips the branches it
//! doesn't take. `variable_expand_string` in `expand.c` and
//! `handle_function` in `function.c` find where references and calls of
//! functions end, and the lexer follows them.
//!
//! Recipes are shell commands, and so are `!=` assignments and the
//! argument of `$(shell ...)`. Make expands them before it runs them, so
//! the lexer gives the shell lexer a copy of each in which `$$` is `$`
//! and each reference is a word, and puts the colors of the references
//! back in.

use std::ops::Range;

use super::{Kind, Language, Tokens};

/// How deeply references can nest before we stop reading them as such.
/// Each level takes a few stack frames.
const MAX_DEPTH: usize = 64;

/// The place in the source of a byte that make made up, such as the
/// space that `collapse_continuations` puts where a line continuation
/// was.
const NOWHERE: usize = usize::MAX;

/// Make's built-in functions, from `function_table_init` in
/// `function.c`, with the most arguments that each takes. After that
/// many, the rest of the text is the last argument, commas and all. 0
/// means no limit. `guile` only exists when make is built with Guile.
const FUNCTIONS: &[(&str, usize)] = &[
    ("abspath", 1),
    ("addprefix", 2),
    ("addsuffix", 2),
    ("and", 0),
    ("basename", 1),
    ("call", 0),
    ("dir", 1),
    ("error", 1),
    ("eval", 1),
    ("file", 2),
    ("filter", 2),
    ("filter-out", 2),
    ("findstring", 2),
    ("firstword", 1),
    ("flavor", 1),
    ("foreach", 3),
    ("guile", 1),
    ("if", 3),
    ("info", 1),
    ("intcmp", 5),
    ("join", 2),
    ("lastword", 1),
    ("let", 3),
    ("notdir", 1),
    ("or", 0),
    ("origin", 1),
    ("patsubst", 3),
    ("realpath", 1),
    ("shell", 1),
    ("sort", 1),
    ("strip", 1),
    ("subst", 3),
    ("suffix", 1),
    ("value", 1),
    ("warning", 1),
    ("wildcard", 1),
    ("word", 2),
    ("wordlist", 3),
    ("words", 1),
];

/// The directives that `eval` reads after conditionals, when a line
/// isn't an assignment.
const DIRECTIVES: &[&str] = &[
    "export", "unexport", "vpath", "include", "-include", "sinclude", "load", "-load",
];

/// The targets that mean something to make itself, which
/// `check_specials` and `check_special_file` in `read.c` look for, along
/// with the ones that `snap_deps` in `file.c` reads.
const SPECIAL_TARGETS: &[&str] = &[
    ".DEFAULT",
    ".DELETE_ON_ERROR",
    ".EXPORT_ALL_VARIABLES",
    ".IGNORE",
    ".INTERMEDIATE",
    ".LOW_RESOLUTION_TIME",
    ".NOTINTERMEDIATE",
    ".NOTPARALLEL",
    ".ONESHELL",
    ".PHONY",
    ".POSIX",
    ".PRECIOUS",
    ".SECONDARY",
    ".SECONDEXPANSION",
    ".SILENT",
    ".SUFFIXES",
    ".WAIT",
];

pub fn lex(text: &str, out: &mut Tokens) {
    let mut lexer = Lexer {
        text,
        toks: Vec::new(),
        prefix: b'\t',
        depth: 0,
        shell: None,
        recipes: Vec::new(),
        commands: Vec::new(),
        oneshell: false,
        shells: Vec::new(),
    };
    lexer.eval();
    lexer.finish();
    let mut toks = lexer.toks;
    toks.sort_by_key(|(r, _)| r.start);
    let mut last = 0;
    for (r, kind) in toks {
        // Nothing should overlap, but if something does, the token that
        // starts first wins.
        let start = r.start.max(last);
        if start < r.end {
            out.push(start..r.end, kind);
            last = r.end;
        }
    }
}

/// Text that make reads, with the place in the source of each byte.
/// Make changes the text as it reads it, by joining lines and removing
/// backslashes, so the bytes needn't be in one piece of the source.
#[derive(Debug, Clone, Default)]
struct Buf {
    b: Vec<u8>,
    src: Vec<usize>,
}

impl Buf {
    fn push(&mut self, c: u8, src: usize) {
        self.b.push(c);
        self.src.push(src);
    }

    fn len(&self) -> usize {
        self.b.len()
    }

    fn at(&self, i: usize) -> u8 {
        // Make's strings end with a NUL, and code that looks past the end
        // sees one.
        self.b.get(i).copied().unwrap_or(0)
    }

    fn slice(&self, r: Range<usize>) -> Buf {
        Buf {
            b: self.b[r.clone()].to_vec(),
            src: self.src[r].to_vec(),
        }
    }

    fn remove(&mut self, r: Range<usize>) {
        self.b.drain(r.clone());
        self.src.drain(r);
    }

    fn truncate(&mut self, n: usize) {
        self.b.truncate(n);
        self.src.truncate(n);
    }

    fn extend(&mut self, other: &Buf, r: Range<usize>) {
        self.b.extend_from_slice(&other.b[r.clone()]);
        self.src.extend_from_slice(&other.src[r]);
    }
}

/// A logical line, as `readline` reads it, and where it ends in the
/// source, before its line break.
struct Line {
    buf: Buf,
    end: usize,
}

/// Space and tab, which make calls blanks.
fn is_blank(c: u8) -> bool {
    c == b' ' || c == b'\t'
}

/// What `isspace` accepts, which make's `ISSPACE` is.
fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

/// The characters that can be in the name of a function, which make's
/// `MAP_USERFUNC` has.
fn is_func_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.')
}

/// Where the spaces that start at `i` end, as make's `next_token` finds.
fn next_token(b: &Buf, mut i: usize) -> usize {
    while i < b.len() && is_space(b.b[i]) {
        i += 1;
    }
    i
}

/// Where the word that starts at `i` ends, as make's `end_of_token`
/// finds.
fn end_of_token(b: &Buf, mut i: usize) -> usize {
    while i < b.len() && !is_space(b.b[i]) {
        i += 1;
    }
    i
}

/// How many backslashes come right before `i`, but not before `from`.
fn backslashes(b: &Buf, from: usize, i: usize) -> usize {
    b.b[from..i]
        .iter()
        .rev()
        .take_while(|&&c| c == b'\\')
        .count()
}

/// Whether the word at `r` is `word`.
fn is_word(b: &Buf, r: &Range<usize>, word: &str) -> bool {
    &b.b[r.clone()] == word.as_bytes()
}

/// The maximum number of arguments of the function whose name starts at
/// `i`, and where the name ends, if a function's name is there. As in
/// `lookup_function`, a space or the end of the text must follow it.
fn function(b: &Buf, i: usize, end: usize) -> Option<(usize, usize)> {
    let mut e = i;
    while e < end && is_func_char(b.b[e]) {
        e += 1;
    }
    if e == i || (e < end && !is_space(b.b[e])) {
        return None;
    }
    let name = &b.b[i..e];
    let &(_, max) = FUNCTIONS.iter().find(|(f, _)| f.as_bytes() == name)?;
    Some((max, e))
}

/// What a `$` starts, and where it ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dollar {
    /// A `$` at the end of the text, which is a `$`.
    Literal,
    /// `$$`, which is a `$`.
    Escape,
    /// A reference or a function call.
    Reference,
}

/// What the `$` at `i` starts in a text that ends at `end`, and where
/// that ends. This follows `variable_expand_string`.
fn dollar(b: &Buf, i: usize, end: usize) -> (Dollar, usize) {
    if i + 1 >= end {
        return (Dollar::Literal, end);
    }
    match b.b[i + 1] {
        b'$' => (Dollar::Escape, i + 2),
        open @ (b'(' | b'{') => {
            let close = if open == b'(' { b')' } else { b'}' };
            let beg = i + 2;
            if let Some((_, name)) = function(b, beg, end) {
                return (Dollar::Reference, call_end(b, name, end, open, close).1);
            }
            (Dollar::Reference, variable(b, beg, end, open, close).1)
        }
        // A `$` and any other byte is a reference to the variable named
        // by that byte. Keep the rest of a UTF-8 character with it.
        _ => {
            let mut e = i + 2;
            while e < end && b.b[e] & 0xc0 == 0x80 {
                e += 1;
            }
            (Dollar::Reference, e)
        }
    }
}

/// Where the arguments of the call whose name ends at `name` start, and
/// where the call ends, in a text that ends at `end`. `handle_function`
/// counts only the kind of parenthesis that the call uses. A call that
/// doesn't close is an error, which goes on to the end.
fn call_end(b: &Buf, name: usize, end: usize, open: u8, close: u8) -> (usize, usize) {
    let args = next_token(b, name).min(end);
    match matching(&b.b[args..end], open, close) {
        Some(k) => (args, args + k + 1),
        None => (args, end),
    }
}

/// Where the first `close` that no `open` before it matches is in `b`.
fn matching(b: &[u8], open: u8, close: u8) -> Option<usize> {
    let mut count = 0usize;
    for (k, &c) in b.iter().enumerate() {
        if c == open {
            count += 1;
        } else if c == close {
            if count == 0 {
                return Some(k);
            }
            count -= 1;
        }
    }
    None
}

/// The name of the variable that a reference names when its text starts
/// at `beg`, where the reference ends, in a text that ends at `end`, and
/// whether make expands the name.
///
/// Without a `$` before the first closing parenthesis, the reference ends
/// there, even if more parentheses opened. Otherwise make counts them to
/// find where it ends, and expands the name. When the parentheses don't
/// match, the name ends at the first closing one, make doesn't expand
/// it, and the reference takes the rest of the text. A reference with no
/// closing parenthesis at all is an error, which goes on to the end.
fn variable(b: &Buf, beg: usize, end: usize, open: u8, close: u8) -> (Range<usize>, usize, bool) {
    let Some(first) = (beg..end).find(|&k| b.b[k] == close) else {
        return (beg..end, end, false);
    };
    if !b.b[beg..first].contains(&b'$') {
        return (beg..first, first + 1, false);
    }
    match matching(&b.b[beg..end], open, close) {
        Some(k) => (beg..beg + k, beg + k + 1, true),
        None => (beg..first, end, false),
    }
}

/// The kinds of word that `get_next_mword` finds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mword {
    Eol,
    Static,
    Variable,
    Colon,
    DoubleColon,
    AmpColon,
    AmpDoubleColon,
    Semicolon,
    Assign,
}

/// The next word of a rule's line from `i` on, as `get_next_mword`
/// reads it.
fn mword(b: &Buf, i: usize) -> (Mword, Range<usize>) {
    let mut p = i;
    while p < b.len() && is_space(b.b[p]) {
        p += 1;
    }
    let beg = p;
    let c = b.at(p);
    p += 1;
    let simple = |kind, end| (kind, beg..end);
    match c {
        0 => return (Mword::Eol, beg..beg),
        b';' => return simple(Mword::Semicolon, p),
        b'=' => return simple(Mword::Assign, p),
        b':' => {
            if b.at(p) == b'=' {
                return simple(Mword::Assign, p + 1);
            }
            if b.at(p) == b':' {
                p += 1;
                // This looks one byte too far, but that's what make does.
                if b.at(p + 1) == b'=' {
                    return simple(Mword::Assign, p + 1);
                }
                return simple(Mword::DoubleColon, p);
            }
            return simple(Mword::Colon, p);
        }
        b'&' if b.at(p) == b':' => {
            p += 1;
            if b.at(p) == b':' {
                return simple(Mword::AmpDoubleColon, p + 1);
            }
            return simple(Mword::AmpColon, p);
        }
        b'+' | b'?' | b'!' if b.at(p) == b'=' => return simple(Mword::Assign, p + 1),
        _ => {}
    }
    let mut kind = Mword::Static;
    let mut c = c;
    loop {
        if c == 0 || is_space(c) {
            break;
        }
        match c {
            b'=' | b':' => break,
            b'$' => {
                c = b.at(p);
                p += 1;
                if c == 0 {
                    break;
                }
                if c != b'$' {
                    kind = Mword::Variable;
                    let close = match c {
                        b'(' => Some(b')'),
                        b'{' => Some(b'}'),
                        _ => None,
                    };
                    if let Some(close) = close {
                        let mut count = 0usize;
                        while p < b.len() {
                            if b.b[p] == c {
                                count += 1;
                            } else if b.b[p] == close {
                                if count == 0 {
                                    p += 1;
                                    break;
                                }
                                count -= 1;
                            }
                            p += 1;
                        }
                    }
                }
            }
            b'?' | b'+' if b.at(p) == b'=' => break,
            b'\\' if matches!(b.at(p), b':' | b';' | b'=' | b'\\') => p += 1,
            b'&' if b.at(p) == b':' => break,
            _ => {}
        }
        c = b.at(p);
        p += 1;
    }
    (kind, beg..p - 1)
}

/// A variable definition, as `parse_variable_definition` finds it.
#[derive(Debug, Clone)]
struct VarDef {
    name: Range<usize>,
    op: Range<usize>,
}

impl VarDef {
    /// Whether the value is a shell command, as with `!=`.
    fn shell(&self, b: &Buf) -> bool {
        b.b[self.op.start] == b'!'
    }
}

/// The variable definition that starts at `i`, if there is one. The name
/// can't have spaces in it, but it can have references.
fn var_def(b: &Buf, i: usize) -> Option<VarDef> {
    let mut p = next_token(b, i);
    let start = p;
    let mut end: Option<usize> = None;
    loop {
        let c = b.at(p);
        p += 1;
        if c == b'#' || c == 0 {
            return None;
        }
        if is_blank(c) {
            if end.is_some() {
                return None;
            }
            end = Some(p - 1);
            p = next_token(b, p);
            continue;
        }
        if c == b'=' {
            let name = start..end.unwrap_or(p - 1);
            return Some(VarDef { name, op: p - 1..p });
        }
        if c == b':' {
            let name = start..end.unwrap_or(p - 1);
            let op = p - 1;
            let c = b.at(p);
            p += 1;
            if c == b'=' {
                return Some(VarDef { name, op: op..p });
            }
            if c == b':' {
                let c = b.at(p);
                p += 1;
                if c == b'=' {
                    return Some(VarDef { name, op: op..p });
                }
                if c == b':' && b.at(p) == b'=' {
                    return Some(VarDef {
                        name,
                        op: op..p + 1,
                    });
                }
            }
            return None;
        }
        if b.at(p) == b'=' && matches!(c, b'+' | b'?' | b'!') {
            let name = start..end.unwrap_or(p - 1);
            return Some(VarDef {
                name,
                op: p - 1..p + 1,
            });
        }
        if end.is_some() {
            return None;
        }
        if c == b'$' {
            let c = b.at(p);
            p += 1;
            let close = match c {
                b'(' => b')',
                b'{' => b'}',
                0 => return None,
                _ => continue,
            };
            let mut count = 1usize;
            while p < b.len() {
                if b.b[p] == close {
                    count -= 1;
                    if count == 0 {
                        p += 1;
                        break;
                    }
                }
                if b.b[p] == c {
                    count += 1;
                }
                p += 1;
            }
        }
    }
}

/// What `parse_var_assignment` makes of a line.
enum Assign {
    No,
    /// A variable assignment, after modifiers such as `export` and
    /// `override`.
    Var(Vec<Range<usize>>, VarDef),
    /// `define`, and where its name starts.
    Define(Vec<Range<usize>>, Range<usize>, usize),
    /// `undefine`, and where its name starts.
    Undefine(Vec<Range<usize>>, Range<usize>, usize),
}

/// Read the modifiers and the assignment that start at `i`, if any.
/// `define` and `undefine` can't come after the targets of a rule.
fn assignment(b: &Buf, i: usize, target: bool) -> Assign {
    let mut p = next_token(b, i);
    if p >= b.len() {
        return Assign::No;
    }
    let mut mods = Vec::new();
    loop {
        if let Some(def) = var_def(b, p) {
            return Assign::Var(mods, def);
        }
        let word = p..end_of_token(b, p);
        let next = next_token(b, word.end);
        if !target && is_word(b, &word, "define") {
            return Assign::Define(mods, word, next);
        }
        if !target && is_word(b, &word, "undefine") {
            return Assign::Undefine(mods, word, next);
        }
        if !["export", "unexport", "override", "private"]
            .iter()
            .any(|w| is_word(b, &word, w))
        {
            return Assign::No;
        }
        mods.push(word);
        p = next;
        if p >= b.len() {
            return Assign::No;
        }
    }
}

/// Reads logical lines the way `readline` does. A line that ends with an
/// odd number of backslashes goes on to the next, and the line break
/// stays in it. A carriage return before a line feed is dropped.
struct Reader<'a> {
    b: &'a [u8],
    i: usize,
}

impl Reader<'_> {
    fn next(&mut self) -> Option<Line> {
        if self.i >= self.b.len() {
            return None;
        }
        let mut buf = Buf::default();
        loop {
            let start = self.i;
            let nl = self.b[start..]
                .iter()
                .position(|&c| c == b'\n')
                .map(|n| start + n);
            let end = nl.unwrap_or(self.b.len());
            for (k, &c) in self.b[start..end].iter().enumerate() {
                buf.push(c, start + k);
            }
            let Some(nl) = nl else {
                self.i = end;
                // A file that ends right after a continuation leaves the
                // line feed at the end of the last line.
                let end = match buf.src.last() {
                    Some(&s) if buf.b.last() == Some(&b'\n') => s,
                    _ => end,
                };
                return Some(Line { buf, end });
            };
            self.i = nl + 1;
            let mut end = nl;
            if buf.b.last() == Some(&b'\r') {
                buf.truncate(buf.len() - 1);
                end -= 1;
            }
            let n = buf.b.iter().rev().take_while(|&&c| c == b'\\').count();
            if n.is_multiple_of(2) {
                return Some(Line { buf, end });
            }
            buf.push(b'\n', nl);
        }
    }
}

/// The lines of a rule's recipe, and the command after its `;`.
struct Recipe {
    lines: Vec<Buf>,
    /// The recipe prefix when make read the rule, which make takes out
    /// after each line break in the recipe.
    prefix: u8,
}

/// How to read a line of a recipe as a shell command.
#[derive(Clone, Copy)]
struct Opts {
    prefix: u8,
    /// Whether make takes the flags such as `@` out of each line, which
    /// it does in `.ONESHELL` for shells in the sh family.
    strip: bool,
}

/// What a `SHELL` assignment says about the shell that runs recipes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shell {
    /// A shell in the sh family, or a value that we can't read.
    Sh,
    /// A program in another language that tergi knows, such as Python.
    Other(Language),
    /// Something else, such as `cmd.exe`.
    Unknown,
}

struct Lexer<'a> {
    text: &'a str,
    toks: Vec<(Range<usize>, Kind)>,
    /// The recipe prefix, which `.RECIPEPREFIX` sets.
    prefix: u8,
    depth: usize,
    /// The depth of references at which the text is a shell command. A
    /// `$$` there is the shell's `$`, which gets the shell's colors.
    shell: Option<usize>,
    recipes: Vec<Recipe>,
    /// Shell commands other than recipes, from `!=` and `$(shell ...)`.
    commands: Vec<Buf>,
    /// Whether a rule names `.ONESHELL` as a target. Then make runs each
    /// recipe in one shell.
    oneshell: bool,
    shells: Vec<Shell>,
}

impl Lexer<'_> {
    /// Color the bytes of `b` in `r`, which can come from several pieces
    /// of the source.
    fn emit(&mut self, b: &Buf, r: Range<usize>, kind: Kind) {
        let mut k = r.start;
        while k < r.end {
            if b.src[k] == NOWHERE {
                k += 1;
                continue;
            }
            let start = b.src[k];
            let mut e = k + 1;
            while e < r.end && b.src[e] == b.src[e - 1] + 1 {
                e += 1;
            }
            self.toks.push((start..b.src[e - 1] + 1, kind));
            k = e;
        }
    }

    fn emit_src(&mut self, srcs: &[usize], kind: Kind) {
        for &s in srcs {
            if s != NOWHERE {
                self.toks.push((s..s + 1, kind));
            }
        }
    }

    /// The source from byte `i` of `b` to the end of the line, as a
    /// comment.
    fn comment(&mut self, b: &Buf, i: usize, end: usize) {
        if let Some(&s) = b.src.get(i)
            && s < end
        {
            self.toks.push((s..end, Kind::Comment));
        }
    }

    /// Go over the makefile's lines, as `eval` does.
    fn eval(&mut self) {
        let mut reader = Reader {
            b: self.text.as_bytes(),
            i: 0,
        };
        // Whether there's a rule that recipe lines can go with, which is
        // `filenames` in `eval`.
        let mut rule = false;
        let mut first = true;
        while let Some(Line { mut buf, end }) = reader.next() {
            if std::mem::take(&mut first) && buf.b.starts_with(b"\xef\xbb\xbf") {
                buf.remove(0..3);
            }
            if buf.b.is_empty() {
                continue;
            }
            if buf.b[0] == self.prefix && rule {
                let recipe = self.recipes.last_mut().expect("a rule has a recipe");
                recipe.lines.push(buf.slice(1..buf.len()));
                continue;
            }
            let mut escapes = Vec::new();
            let mut collapsed = collapse(&buf, &mut escapes);
            let comment = find_map_unquote(&mut collapsed, 0, b"#", true, &mut escapes).map(|c| {
                let s = collapsed.src[c];
                collapsed.truncate(c);
                s
            });
            let p = next_token(&collapsed, 0);
            match assignment(&collapsed, p, false) {
                Assign::No => {}
                assign => {
                    self.finish_line(comment, end, &escapes);
                    rule = false;
                    match assign {
                        Assign::Var(mods, def) => {
                            self.keywords(&collapsed, &mods);
                            self.assign(&collapsed, &def);
                        }
                        Assign::Define(mods, word, name) => {
                            self.keywords(&collapsed, &mods);
                            self.emit(&collapsed, word, Kind::Keyword);
                            self.define(&collapsed, name, &mut reader);
                        }
                        Assign::Undefine(mods, word, name) => {
                            self.keywords(&collapsed, &mods);
                            self.emit(&collapsed, word, Kind::Keyword);
                            self.names(&collapsed, name..collapsed.len());
                        }
                        Assign::No => {}
                    }
                    continue;
                }
            }
            if p >= collapsed.len() {
                // A blank line, or only a comment. A rule's recipe can go
                // on after it.
                self.finish_line(comment, end, &escapes);
                continue;
            }
            let word = p..end_of_token(&collapsed, p);
            if self.conditional(&collapsed, word.clone()) {
                self.finish_line(comment, end, &escapes);
                continue;
            }
            let args = next_token(&collapsed, word.end);
            if DIRECTIVES.iter().any(|w| is_word(&collapsed, &word, w)) {
                self.finish_line(comment, end, &escapes);
                rule = false;
                self.emit(&collapsed, word.clone(), Kind::Keyword);
                if matches!(&collapsed.b[word], b"export" | b"unexport") {
                    self.names(&collapsed, args..collapsed.len());
                } else {
                    self.refs(&collapsed, args..collapsed.len());
                }
                continue;
            }
            rule = self.rule(&buf, end);
        }
    }

    /// Color what all lines but rules have: a comment, which starts at
    /// `comment` in the source, and the escapes before it.
    fn finish_line(&mut self, comment: Option<usize>, end: usize, escapes: &[usize]) {
        let limit = comment.unwrap_or(end);
        if limit < end {
            self.toks.push((limit..end, Kind::Comment));
        }
        let inside: Vec<usize> = escapes.iter().copied().filter(|&s| s < limit).collect();
        self.emit_src(&inside, Kind::Escape);
    }

    fn keywords(&mut self, b: &Buf, words: &[Range<usize>]) {
        for w in words {
            self.emit(b, w.clone(), Kind::Keyword);
        }
    }

    /// Color a variable assignment, and note what it says about how make
    /// reads recipes.
    fn assign(&mut self, b: &Buf, def: &VarDef) {
        self.name(b, def.name.clone());
        self.emit(b, def.op.clone(), Kind::Operator);
        let value = next_token(b, def.op.end);
        let value = value.min(b.len())..b.len();
        if def.shell(b) {
            self.shell_refs(b, value.clone());
            self.commands.push(b.slice(value.clone()));
        } else {
            self.refs(b, value.clone());
        }
        let name = &b.b[def.name.clone()];
        let text = &b.b[value];
        let fixed = !text.contains(&b'$');
        if name == b".RECIPEPREFIX" && fixed && !def.shell(b) {
            self.prefix = text.first().copied().unwrap_or(b'\t');
        }
        if name == b"SHELL" {
            let shell = if !fixed || def.shell(b) {
                Shell::Sh
            } else {
                let line = format!("#!{}", String::from_utf8_lossy(text));
                match Language::for_shebang(&line) {
                    Some(Language::Shell) => Shell::Sh,
                    Some(lang) => Shell::Other(lang),
                    None => Shell::Unknown,
                }
            };
            self.shells.push(shell);
        }
    }

    /// Color the name of a variable. Its text is an identifier, and so is
    /// each piece of text between the references in it.
    fn name(&mut self, b: &Buf, r: Range<usize>) {
        let mut k = r.start;
        let mut text = k;
        while k < r.end {
            if b.b[k] != b'$' {
                k += 1;
                continue;
            }
            self.emit(b, text..k, Kind::Identifier);
            let e = self.reference(b, k, r.end);
            k = e;
            text = e;
        }
        self.emit(b, text..r.end, Kind::Identifier);
    }

    /// Color the names of variables in `r`, one in each word.
    fn names(&mut self, b: &Buf, r: Range<usize>) {
        for w in words(b, r) {
            self.name(b, w);
        }
    }

    /// Read the rest of a `define`, from its name to its `endef`, as
    /// `do_define` does.
    fn define(&mut self, b: &Buf, name: usize, reader: &mut Reader) {
        match var_def(b, name) {
            Some(def) => {
                self.name(b, trim_end(b, def.name.clone()));
                self.emit(b, def.op.clone(), Kind::Operator);
                // Text after the operator is an error.
                self.refs(b, def.op.end..b.len());
            }
            None => {
                let r = trim_end(b, name..b.len());
                if b.b[r.clone()].iter().any(|&c| is_space(c)) {
                    self.refs(b, r);
                } else {
                    self.name(b, r);
                }
            }
        }
        let mut body = Buf::default();
        let mut lines = 0;
        let mut levels = 1;
        while let Some(Line { buf, end }) = reader.next() {
            let mut escapes = Vec::new();
            let mut line = collapse(&buf, &mut escapes);
            let mut word = None;
            if line.at(0) != self.prefix {
                let p = next_token(&line, 0);
                let rest = line.len() - p;
                let is = |w: &str| {
                    let n = w.len();
                    line.b[p..].starts_with(w.as_bytes())
                        && (rest == n || (rest > n && is_blank(line.b[p + n])))
                };
                if is("define") {
                    levels += 1;
                    word = Some(p..p + 6);
                } else if is("endef") {
                    levels -= 1;
                    word = Some(p..p + 5);
                    let comment = find_map_unquote(&mut line, p + 5, b"#", true, &mut escapes);
                    if let Some(c) = comment {
                        self.comment(&line, c, end);
                        line.truncate(c);
                    }
                    self.refs(&line, p + 5..line.len());
                }
            }
            self.emit_src(&escapes, Kind::Escape);
            if let Some(w) = word {
                self.emit(&line, w, Kind::Keyword);
            }
            if levels == 0 {
                break;
            }
            if lines > 0 {
                body.push(b'\n', NOWHERE);
            }
            lines += 1;
            body.extend(&line, 0..line.len());
        }
        self.refs(&body, 0..body.len());
    }

    /// Color a conditional such as `ifeq` or `else`, if the line is one,
    /// as `conditional_line` reads it.
    fn conditional(&mut self, b: &Buf, word: Range<usize>) -> bool {
        let w = &b.b[word.clone()];
        if !matches!(
            w,
            b"ifdef" | b"ifndef" | b"ifeq" | b"ifneq" | b"else" | b"endif"
        ) {
            return false;
        }
        self.emit(b, word.clone(), Kind::Keyword);
        let mut p = next_token(b, word.end);
        match w {
            b"endif" => self.refs(b, p..b.len()),
            b"else" => {
                if p < b.len() {
                    let mut e = p + 1;
                    while e < b.len() && !is_space(b.b[e]) {
                        e += 1;
                    }
                    let next = p..e;
                    let nested = !matches!(&b.b[next.clone()], b"else" | b"endif")
                        && self.conditional(b, next);
                    if !nested {
                        self.refs(b, p..b.len());
                    }
                }
            }
            b"ifdef" | b"ifndef" => {
                // Only one name can follow, and more is an error.
                let e = words(b, p..b.len()).first().map_or(p, |w| w.end);
                self.name(b, p..e);
                self.refs(b, e..b.len());
            }
            _ => {
                // `ifeq (a,b)`, or `ifeq "a" "b"` with either kind of
                // quote.
                let open = b.at(p);
                if !matches!(open, b'(' | b'"' | b'\'') {
                    self.refs(b, p..b.len());
                    return true;
                }
                let s1 = p + 1;
                let mut q = s1;
                if open == b'(' {
                    self.emit(b, p..p + 1, Kind::Punctuation);
                    let mut count = 0isize;
                    while q < b.len() {
                        match b.b[q] {
                            b'(' => count += 1,
                            b')' => count -= 1,
                            b',' if count <= 0 => break,
                            _ => {}
                        }
                        q += 1;
                    }
                    self.refs(b, s1..q);
                    if q >= b.len() {
                        return true;
                    }
                    self.emit(b, q..q + 1, Kind::Punctuation);
                    q += 1;
                } else {
                    while q < b.len() && b.b[q] != open {
                        q += 1;
                    }
                    self.string(b, p..(q + 1).min(b.len()));
                    if q >= b.len() {
                        return true;
                    }
                    q = next_token(b, q + 1);
                }
                let close = if open == b'(' { b')' } else { b.at(q) };
                if !matches!(close, b')' | b'"' | b'\'') {
                    self.refs(b, q..b.len());
                    return true;
                }
                if close == b')' {
                    let s2 = next_token(b, q);
                    let mut e = s2;
                    let mut count = 0usize;
                    while e < b.len() {
                        match b.b[e] {
                            b'(' => count += 1,
                            b')' if count == 0 => break,
                            b')' => count -= 1,
                            _ => {}
                        }
                        e += 1;
                    }
                    self.refs(b, s2..e);
                    if e < b.len() {
                        self.emit(b, e..e + 1, Kind::Punctuation);
                    }
                    p = e + 1;
                } else {
                    let mut e = q + 1;
                    while e < b.len() && b.b[e] != close {
                        e += 1;
                    }
                    self.string(b, q..(e + 1).min(b.len()));
                    p = e + 1;
                }
                // Text after the second argument is an error.
                if p < b.len() {
                    self.refs(b, p..b.len());
                }
            }
        }
        true
    }

    /// Color text in quotes, with the references in it.
    fn string(&mut self, b: &Buf, r: Range<usize>) {
        let mut k = r.start;
        let mut text = k;
        while k < r.end {
            if b.b[k] != b'$' {
                k += 1;
                continue;
            }
            self.emit(b, text..k, Kind::String);
            let e = self.reference(b, k, r.end);
            k = e;
            text = e;
        }
        self.emit(b, text..r.end, Kind::String);
    }

    /// Read a rule's line, as the end of `eval` does, and say whether
    /// recipe lines can follow it.
    fn rule(&mut self, line: &Buf, end: usize) -> bool {
        // Backslashes that quote a `;` or a `#`, and line continuations.
        let mut quotes = Vec::new();
        let mut joins = Vec::new();
        let mut line = line.clone();
        let cut = find_map_unquote(&mut line, 0, b";#", true, &mut quotes);
        let mut command = None;
        let mut semi = None;
        if let Some(c) = cut {
            if line.b[c] == b'#' {
                self.comment(&line, c, end);
            } else {
                semi = Some(line.src[c]);
                command = Some(line.slice(c + 1..line.len()));
            }
            line.truncate(c);
        }
        let head = collapse(&line, &mut joins);
        self.emit_src(&joins, Kind::Escape);
        let (first, w) = mword(&head, 0);
        match first {
            Mword::Eol => return false,
            Mword::Colon | Mword::DoubleColon | Mword::AmpColon | Mword::AmpDoubleColon => {
                // A rule without targets, which make ignores, along with
                // its recipe.
                self.emit(&head, w.clone(), Kind::Operator);
                self.prerequisites(&head, w.end..head.len());
                self.recipe(command, semi);
                return true;
            }
            _ => {}
        }
        // Expand words until one of them has a colon. The backslashes
        // that quote colons before it are part of the targets' names.
        let mut targets = Vec::new();
        let mut w = w;
        let colon = loop {
            let mut piece = expand(&head, w.clone());
            // A `;` whose backslash find_map_unquote took out cuts the line
            // here, and there's no colon after it.
            if command.is_none()
                && let Some(c) = find_char_unquote(&mut piece.clone(), 0, b';', &mut Vec::new())
            {
                let at = head
                    .src
                    .iter()
                    .position(|&s| s == piece.src[c])
                    .unwrap_or(w.start);
                if at > w.start {
                    targets.push(w.start..at);
                }
                break None;
            }
            if let Some(c) = find_char_unquote(&mut piece, 0, b':', &mut Vec::new()) {
                let mut at = piece.src[c];
                if c > 0 && piece.b[c - 1] == b'&' {
                    at = piece.src[c - 1];
                }
                // Where the colon is in `head`.
                let at = head.src.iter().position(|&s| s == at).unwrap_or(w.start);
                if at > w.start {
                    targets.push(w.start..at);
                }
                break Some(at);
            }
            targets.push(w.clone());
            let (kind, next) = mword(&head, w.end);
            if kind == Mword::Eol {
                break None;
            }
            w = next;
        };
        for t in &targets {
            self.targets(&head, t.clone());
        }
        let Some(colon) = colon else {
            // No colon, which make calls a missing separator.
            return false;
        };
        let mut after = colon + 1;
        if head.b[colon] == b'&' {
            after += 1;
        }
        if head.at(after) == b':' {
            after += 1;
        }
        self.emit(&head, colon..after, Kind::Operator);
        if let Assign::Var(mods, def) = assignment(&head, after, true) {
            // A target-specific variable. A command after a `;` is part of
            // its value, even a `#` in it. The quoted `;` and `#` before the
            // colon are part of the names of targets.
            self.keywords(&head, &mods);
            let mut value = head.clone();
            if let (Some(cmd), Some(semi)) = (&command, semi) {
                value.push(b';', semi);
                let cmd = collapse(cmd, &mut joins);
                value.extend(&cmd, 0..cmd.len());
                self.emit_src(&joins, Kind::Escape);
            }
            self.name(&value, def.name.clone());
            self.emit(&value, def.op.clone(), Kind::Operator);
            let start = head.src[colon];
            quotes.retain(|&s| s > start);
            self.emit_src(&quotes, Kind::Escape);
            let v = next_token(&value, def.op.end).min(value.len())..value.len();
            if def.shell(&value) {
                self.shell_refs(&value, v.clone());
                self.commands.push(value.slice(v));
            } else {
                self.refs(&value, v);
            }
            return false;
        }
        // Where find_map_unquote took the backslash out of a `\;`, make
        // finds a `;` once it expands the prerequisites, and the recipe
        // starts there.
        let mut rest = after..head.len();
        if command.is_none()
            && let Some(k) = rest.clone().find(|&k| {
                head.b[k] == b';'
                    && backslashes(&head, rest.start, k).is_multiple_of(2)
                    && !inside_reference(&head, rest.start, k)
            })
        {
            semi = Some(head.src[k]);
            command = Some(head.slice(k + 1..head.len()));
            rest.end = k;
        }
        // A static pattern rule has a second colon, which make looks for
        // after it expands the prerequisites.
        let second = (rest.start..rest.end).find(|&k| {
            head.b[k] == b':'
                && backslashes(&head, rest.start, k).is_multiple_of(2)
                && !inside_reference(&head, rest.start, k)
        });
        match second {
            Some(s) => {
                self.prerequisites(&head, rest.start..s);
                self.emit(&head, s..s + 1, Kind::Operator);
                self.prerequisites(&head, s + 1..rest.end);
            }
            None => self.prerequisites(&head, rest),
        }
        self.recipe(command, semi);
        true
    }

    /// Color the targets of a rule in `r`.
    fn targets(&mut self, b: &Buf, r: Range<usize>) {
        for w in words(b, r) {
            if b.b[w.clone()].contains(&b'$') {
                self.refs(b, w);
            } else if SPECIAL_TARGETS.iter().any(|t| is_word(b, &w, t)) {
                if is_word(b, &w, ".ONESHELL") {
                    self.oneshell = true;
                }
                self.emit(b, w, Kind::Keyword);
            } else {
                self.emit(b, w, Kind::Identifier);
            }
        }
    }

    /// Color prerequisites in `r`. They're words like targets, and `|`
    /// starts the order-only ones.
    fn prerequisites(&mut self, b: &Buf, r: Range<usize>) {
        let mut k = r.start;
        while k < r.end {
            let c = b.b[k];
            if is_space(c) {
                k += 1;
                continue;
            }
            if c == b'|' {
                self.emit(b, k..k + 1, Kind::Operator);
                k += 1;
                continue;
            }
            let start = k;
            let mut refs = false;
            while k < r.end {
                let c = b.b[k];
                if c == b'$' {
                    refs = true;
                    k = dollar(b, k, r.end).1;
                    continue;
                }
                // A backslash keeps a space or a `|` in the name, but a `$`
                // after it still starts a reference.
                if c == b'\\' && k + 1 < r.end && b.b[k + 1] != b'$' {
                    k += 2;
                    continue;
                }
                if is_space(c) || c == b'|' {
                    break;
                }
                k += 1;
            }
            let w = start..k;
            if refs {
                self.refs(b, w);
            } else if is_word(b, &w, ".WAIT") {
                self.emit(b, w, Kind::Keyword);
            } else {
                self.emit(b, w, Kind::Identifier);
            }
        }
    }

    /// Start the recipe of a rule, with the command after its `;`.
    fn recipe(&mut self, command: Option<Buf>, semi: Option<usize>) {
        let mut recipe = Recipe {
            lines: Vec::new(),
            prefix: self.prefix,
        };
        if let (Some(c), Some(semi)) = (command, semi) {
            self.toks.push((semi..semi + 1, Kind::Punctuation));
            recipe.lines.push(c);
        }
        self.recipes.push(recipe);
    }

    /// Color the references and calls in `r`, which is a shell command
    /// once make expands it.
    fn shell_refs(&mut self, b: &Buf, r: Range<usize>) {
        let outer = self.shell.replace(self.depth);
        self.refs(b, r);
        self.shell = outer;
    }

    /// Color the references and calls in `r`.
    fn refs(&mut self, b: &Buf, r: Range<usize>) {
        let mut k = r.start;
        while k < r.end {
            if b.b[k] == b'$' {
                k = self.reference(b, k, r.end);
            } else {
                k += 1;
            }
        }
    }

    /// Color the `$` at `i` and what it starts, in a text that ends at
    /// `end`, and say where that ends.
    fn reference(&mut self, b: &Buf, i: usize, end: usize) -> usize {
        let (kind, e) = dollar(b, i, end);
        match kind {
            Dollar::Literal => return e,
            Dollar::Escape => {
                if self.shell != Some(self.depth) {
                    self.emit(b, i..e, Kind::Escape);
                }
                return e;
            }
            Dollar::Reference => {}
        }
        if self.depth >= MAX_DEPTH {
            return e;
        }
        self.depth += 1;
        let open = b.b[i + 1];
        if open != b'(' && open != b'{' {
            self.emit(b, i..i + 1, Kind::Punctuation);
            self.emit(b, i + 1..e, Kind::Identifier);
        } else {
            let close = if open == b'(' { b')' } else { b'}' };
            self.emit(b, i..i + 2, Kind::Punctuation);
            if let Some((max, name)) = function(b, i + 2, end) {
                self.call(b, i + 2..name, max, end, open, close);
            } else {
                let (name, _, expanded) = variable(b, i + 2, end, open, close);
                self.variable_name(b, name.clone(), expanded);
                if name.end < e && b.b[name.end] == close {
                    self.emit(b, name.end..name.end + 1, Kind::Punctuation);
                }
            }
        }
        self.depth -= 1;
        e
    }

    /// Color the name in a reference. It can be a substitution reference
    /// such as `$(a:.c=.o)`, which make finds after it expands the name.
    /// When make doesn't expand the name, a `$` in it is only text.
    fn variable_name(&mut self, b: &Buf, r: Range<usize>, expanded: bool) {
        let nested = expanded;
        // The first colon and the first `=` after it, outside of
        // references.
        let mut colon = None;
        let mut equals = None;
        let mut k = r.start;
        while k < r.end {
            match b.b[k] {
                b'$' if nested => {
                    k = dollar(b, k, r.end).1;
                    continue;
                }
                b':' if colon.is_none() => colon = Some(k),
                b'=' if colon.is_some() => {
                    equals = Some(k);
                    break;
                }
                _ => {}
            }
            k += 1;
        }
        let parts = |s: &mut Self, r: Range<usize>, kind: Option<Kind>| {
            if nested {
                let mut k = r.start;
                let mut text = k;
                while k < r.end {
                    if b.b[k] == b'$' {
                        if let Some(kind) = kind {
                            s.emit(b, text..k, kind);
                        }
                        k = s.reference(b, k, r.end);
                        text = k;
                    } else {
                        k += 1;
                    }
                }
                if let Some(kind) = kind {
                    s.emit(b, text..r.end, kind);
                }
            } else if let Some(kind) = kind {
                s.emit(b, r, kind);
            }
        };
        let ident = |b: &Buf, r: &Range<usize>| {
            if b.b[r.clone()].iter().any(|&c| is_space(c)) {
                None
            } else {
                Some(Kind::Identifier)
            }
        };
        match (colon, equals) {
            (Some(c), Some(e)) => {
                let kind = ident(b, &(r.start..c));
                parts(self, r.start..c, kind);
                self.emit(b, c..c + 1, Kind::Operator);
                parts(self, c + 1..e, None);
                self.emit(b, e..e + 1, Kind::Operator);
                parts(self, e + 1..r.end, None);
            }
            _ => {
                let kind = ident(b, &r);
                parts(self, r, kind);
            }
        }
    }

    /// Color a call of a function whose name is at `name`, as
    /// `handle_function` reads it.
    fn call(&mut self, b: &Buf, name: Range<usize>, max: usize, end: usize, open: u8, close: u8) {
        self.emit(b, name.clone(), Kind::Keyword);
        let func = b.b[name.clone()].to_vec();
        let (args, call_end) = call_end(b, name.end, end, open, close);
        let closed = call_end > args && b.b[call_end - 1] == close && call_end <= end;
        let args_end = if closed { call_end - 1 } else { call_end };
        // Split the arguments at commas, as `find_next_argument` does.
        let mut parts = Vec::new();
        let mut p = args;
        loop {
            let mut next = None;
            if max == 0 || parts.len() + 1 < max {
                let mut count = 0usize;
                for (k, &c) in b.b[p..args_end].iter().enumerate() {
                    if c == open {
                        count += 1;
                    } else if c == close {
                        if count == 0 {
                            break;
                        }
                        count -= 1;
                    } else if c == b',' && count == 0 {
                        next = Some(p + k);
                        break;
                    }
                }
            }
            match next {
                Some(n) => {
                    parts.push(p..n);
                    self.emit(b, n..n + 1, Kind::Punctuation);
                    p = n + 1;
                }
                None => {
                    parts.push(p..args_end);
                    break;
                }
            }
        }
        for (n, arg) in parts.into_iter().enumerate() {
            let names = match func.as_slice() {
                b"foreach" | b"let" | b"call" => n == 0,
                b"value" | b"origin" | b"flavor" => true,
                _ => false,
            };
            if names {
                self.names(b, arg);
            } else if func == b"shell" {
                self.shell_refs(b, arg.clone());
                self.commands.push(b.slice(arg));
            } else {
                self.refs(b, arg);
            }
        }
        if closed {
            self.emit(b, call_end - 1..call_end, Kind::Punctuation);
        }
    }

    /// Lex the recipes and other shell commands, now that we know which
    /// shell runs them.
    fn finish(&mut self) {
        let lang = if self.shells.contains(&Shell::Sh) || self.shells.is_empty() {
            Some(Language::Shell)
        } else {
            match self.shells[0] {
                Shell::Other(lang) if self.shells.iter().all(|&s| s == Shell::Other(lang)) => {
                    Some(lang)
                }
                _ => None,
            }
        };
        for recipe in std::mem::take(&mut self.recipes) {
            if self.oneshell {
                let mut all = Buf::default();
                for (n, line) in recipe.lines.iter().enumerate() {
                    if n > 0 {
                        all.push(b'\n', NOWHERE);
                    }
                    all.extend(line, 0..line.len());
                }
                if !all.b.is_empty() {
                    self.recipe_line(&all, lang, recipe.prefix, true);
                }
            } else {
                for line in &recipe.lines {
                    self.recipe_line(line, lang, recipe.prefix, false);
                }
            }
        }
        // Lexing a recipe can find more calls of `shell`.
        while let Some(cmd) = self.commands.pop() {
            if let Some(lang) = lang {
                let script = script(&cmd, 0..cmd.len(), None);
                self.lex_script(&script, lang);
            }
        }
    }

    /// Color a line of a recipe, or all of one when make runs it in one
    /// shell.
    fn recipe_line(&mut self, line: &Buf, lang: Option<Language>, prefix: u8, oneshell: bool) {
        // Make reads `@`, `-` and `+` at the start as flags of its own.
        let mut k = 0;
        while k < line.len() && (is_blank(line.b[k]) || matches!(line.b[k], b'@' | b'-' | b'+')) {
            if !is_blank(line.b[k]) {
                self.emit(line, k..k + 1, Kind::Operator);
            }
            k += 1;
        }
        let mut escapes = Vec::new();
        let line = collapse_in_refs(line, &mut escapes);
        self.emit_src(&escapes, Kind::Escape);
        let Some(lang) = lang else {
            self.refs(&line, 0..line.len());
            return;
        };
        self.shell_refs(&line, 0..line.len());
        // The flags come before any reference, so they're the same in the
        // collapsed line.
        let opts = Opts {
            prefix,
            strip: oneshell && lang == Language::Shell,
        };
        let s = script(&line, k..line.len(), Some(opts));
        // The flags of the lines after the first.
        for &f in &s.flags {
            self.toks.push((f..f + 1, Kind::Operator));
        }
        self.lex_script(&s, lang);
    }

    fn lex_script(&mut self, s: &Script, lang: Language) {
        let toks = lang.lex(&s.text).0;
        for (r, kind) in toks {
            s.map(r, kind, &mut self.toks);
        }
    }
}

/// The range without the blanks at its end.
fn trim_end(b: &Buf, r: Range<usize>) -> Range<usize> {
    let mut e = r.end;
    while e > r.start && is_space(b.b[e - 1]) {
        e -= 1;
    }
    r.start..e
}

/// Whether byte `k` is inside a reference that starts after `from`.
fn inside_reference(b: &Buf, from: usize, k: usize) -> bool {
    let mut i = from;
    while i < k {
        if b.b[i] == b'$' {
            let e = dollar(b, i, b.len()).1;
            if e > k {
                return true;
            }
            i = e;
        } else {
            i += 1;
        }
    }
    false
}

/// The words of `r`, split at spaces. A reference is part of a word even
/// when it has spaces in it.
fn words(b: &Buf, r: Range<usize>) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut k = r.start;
    while k < r.end {
        if is_space(b.b[k]) {
            k += 1;
            continue;
        }
        let start = k;
        while k < r.end && !is_space(b.b[k]) {
            if b.b[k] == b'$' {
                k = dollar(b, k, r.end).1;
            } else {
                k += 1;
            }
        }
        out.push(start..k);
    }
    out
}

/// Join the lines of `b` as `collapse_continuations` does. A line
/// continuation and the blanks around it become one space. Of the
/// backslashes before a line break, make keeps half, and `escapes` gets
/// the places of the others.
fn collapse(b: &Buf, escapes: &mut Vec<usize>) -> Buf {
    let mut out = Buf::default();
    let mut i = 0;
    while let Some(q) = b.b[i..].iter().position(|&c| c == b'\n').map(|n| i + n) {
        let n = backslashes(b, 0, q);
        let drop = n - n / 2;
        out.extend(b, i..q - drop);
        escapes.extend_from_slice(&b.src[q - drop..q]);
        i = q + 1;
        if n % 2 == 1 {
            while i < b.len() && is_blank(b.b[i]) {
                i += 1;
            }
            while out.b.last().is_some_and(|&c| is_blank(c)) {
                out.truncate(out.len() - 1);
            }
            out.push(b' ', NOWHERE);
        } else {
            out.push(b'\n', b.src[q]);
        }
    }
    out.extend(b, i..b.len());
    out
}

/// Find the first of `stops` from `from` on that no backslash quotes, as
/// `find_map_unquote` does. With `vars`, skip over references. Of the
/// backslashes before a stop, make keeps half, and a stop after an odd
/// number of them is quoted. `escapes` gets the places of the
/// backslashes and of the quoted stops.
fn find_map_unquote(
    b: &mut Buf,
    from: usize,
    stops: &[u8],
    vars: bool,
    escapes: &mut Vec<usize>,
) -> Option<usize> {
    let mut p = from;
    loop {
        while p < b.len() && !stops.contains(&b.b[p]) && !(vars && b.b[p] == b'$') {
            p += 1;
        }
        if p >= b.len() {
            return None;
        }
        if b.b[p] == b'$' {
            if p + 1 >= b.len() {
                return None;
            }
            let open = b.b[p + 1];
            p += 2;
            if open == b'(' || open == b'{' {
                let close = if open == b'(' { b')' } else { b'}' };
                let mut count = 1usize;
                while p < b.len() {
                    if b.b[p] == open {
                        count += 1;
                    } else if b.b[p] == close {
                        count -= 1;
                        if count == 0 {
                            p += 1;
                            break;
                        }
                    }
                    p += 1;
                }
            }
            continue;
        }
        let n = backslashes(b, from, p);
        if n == 0 {
            return Some(p);
        }
        escapes.extend_from_slice(&b.src[p - n..p]);
        let drop = n - n / 2;
        b.remove(p - n..p - n + drop);
        p -= drop;
        if n.is_multiple_of(2) {
            return Some(p);
        }
        escapes.push(b.src[p]);
        p += 1;
    }
}

/// `find_map_unquote` for a single byte, without skipping references,
/// which is `find_char_unquote`.
fn find_char_unquote(b: &mut Buf, from: usize, c: u8, escapes: &mut Vec<usize>) -> Option<usize> {
    find_map_unquote(b, from, &[c], false, escapes)
}

/// The text that make expands a word of a rule's line into, with each
/// reference as one byte that means nothing to the rest of `eval`.
fn expand(b: &Buf, r: Range<usize>) -> Buf {
    let mut out = Buf::default();
    let mut k = r.start;
    while k < r.end {
        if b.b[k] != b'$' {
            out.push(b.b[k], b.src[k]);
            k += 1;
            continue;
        }
        let (kind, e) = dollar(b, k, r.end);
        match kind {
            Dollar::Literal => out.push(b'$', b.src[k]),
            Dollar::Escape => out.push(b'$', b.src[k + 1]),
            Dollar::Reference => out.push(b'x', b.src[k]),
        }
        k = e;
    }
    out
}

/// Collapse the line continuations inside references in a line of a
/// recipe, as `new_job` in `job.c` does before it expands the line.
/// Make leaves the others for the shell.
fn collapse_in_refs(b: &Buf, escapes: &mut Vec<usize>) -> Buf {
    let mut out = Buf::default();
    let mut i = 0;
    while let Some(r) = b.b[i..].iter().position(|&c| c == b'$').map(|n| i + n + 1) {
        out.extend(b, i..r);
        i = r;
        let open = b.at(r);
        if open != b'(' && open != b'{' {
            continue;
        }
        let close = if open == b'(' { b')' } else { b'}' };
        out.push(open, b.src[i]);
        i += 1;
        let outref = out.len();
        let mut count = 0usize;
        while i < b.len() {
            let c = b.b[i];
            if c == close {
                if count == 0 {
                    break;
                }
                count -= 1;
                out.push(c, b.src[i]);
                i += 1;
            } else if c == b'\\' && b.at(i + 1) == b'\n' {
                let quoted = backslashes(b, r + 1, i) % 2 == 1;
                if quoted {
                    out.push(c, b.src[i]);
                    i += 1;
                } else {
                    escapes.push(b.src[i]);
                    i += 2;
                    while i < b.len() && is_space(b.b[i]) {
                        i += 1;
                    }
                    while out.len() > outref && out.b.last().is_some_and(|&c| is_blank(c)) {
                        out.truncate(out.len() - 1);
                    }
                    out.push(b' ', NOWHERE);
                }
            } else {
                if c == open {
                    count += 1;
                }
                out.push(c, b.src[i]);
                i += 1;
            }
        }
    }
    out.extend(b, i..b.len());
    out
}

/// A shell command as the shell gets it, with where each piece of it came
/// from in the source.
#[derive(Default)]
struct Script {
    text: String,
    /// Where each piece starts in `text`, its length there, where it
    /// starts in the source and its length there. A piece that came from
    /// nowhere has no length in the source.
    pieces: Vec<(usize, usize, usize, usize)>,
    /// The places of flags such as `@` that make takes out of the lines
    /// of a recipe after the first, in `.ONESHELL`.
    flags: Vec<usize>,
}

impl Script {
    /// Color the source for a range of the text.
    fn map(&self, r: Range<usize>, kind: Kind, out: &mut Vec<(Range<usize>, Kind)>) {
        let first = self.pieces.partition_point(|p| p.0 + p.1 <= r.start);
        for &(at, len, src, src_len) in &self.pieces[first..] {
            if at >= r.end {
                break;
            }
            if src == NOWHERE {
                continue;
            }
            if len == src_len {
                let s = r.start.max(at);
                let e = r.end.min(at + len);
                if s < e {
                    out.push((src + s - at..src + e - at, kind));
                }
            } else {
                out.push((src..src + src_len, kind));
            }
        }
    }
}

/// The shell command in `r` of `b`, as make runs it after it expands it:
/// `$$` is `$`, and each reference is a word. A recipe has `opts`.
fn script(b: &Buf, r: Range<usize>, opts: Option<Opts>) -> Script {
    // Build the bytes first, then the string, so that a character that
    // isn't ASCII stays whole.
    let mut bytes = Vec::new();
    let mut pieces: Vec<(usize, usize, usize, usize)> = Vec::new();
    let mut flags = Vec::new();
    let mut add = |bytes: &mut Vec<u8>, c: &[u8], src: usize, src_len: usize| {
        let at = bytes.len();
        bytes.extend_from_slice(c);
        if let Some(last) = pieces.last_mut()
            && src != NOWHERE
            && last.2 != NOWHERE
            && last.0 + last.1 == at
            && last.1 == last.3
            && src_len == c.len()
            && last.2 + last.3 == src
        {
            last.1 += c.len();
            last.3 += c.len();
            return;
        }
        pieces.push((at, c.len(), src, src_len));
    };
    let mut k = r.start;
    let mut escaped = false;
    while k < r.end {
        let c = b.b[k];
        if c == b'$' {
            let (kind, e) = dollar(b, k, r.end);
            match kind {
                Dollar::Literal => add(&mut bytes, b"$", b.src[k], 1),
                Dollar::Escape => {
                    let src = b.src[k];
                    let len = if src != NOWHERE && b.src[k + 1] == src + 1 {
                        2
                    } else {
                        1
                    };
                    add(&mut bytes, b"$", src, len);
                }
                Dollar::Reference => add(&mut bytes, b"x", NOWHERE, 0),
            }
            k = e;
            escaped = false;
            continue;
        }
        add(&mut bytes, &[c], b.src[k], 1);
        k += 1;
        if c == b'\n'
            && let Some(opts) = opts
        {
            if k < r.end && b.b[k] == opts.prefix {
                k += 1;
            }
            if opts.strip && !escaped {
                while k < r.end && (is_blank(b.b[k]) || matches!(b.b[k], b'@' | b'-' | b'+')) {
                    if !is_blank(b.b[k]) && b.src[k] != NOWHERE {
                        flags.push(b.src[k]);
                    }
                    k += 1;
                }
            }
        }
        escaped = c == b'\\' && !escaped;
    }
    let text = String::from_utf8(bytes)
        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
    Script {
        text,
        pieces,
        flags,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each token but the identifiers, as its text and kind.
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

    #[test]
    fn lexes_a_makefile() {
        use Kind::*;
        let text = "# Build it.\nCC ?= cc\nOBJS := $(SRCS:.c=.o)\n\nall: prog\n\nprog: $(OBJS) | dir\n\t@$(CC) -o $@ $^ # link\n\n.PHONY: all\n";
        assert_eq!(
            tokens(text),
            [
                ("# Build it.", Comment),
                ("?=", Operator),
                (":=", Operator),
                ("$(", Punctuation),
                (":", Operator),
                ("=", Operator),
                (")", Punctuation),
                (":", Operator),
                (":", Operator),
                ("$(", Punctuation),
                (")", Punctuation),
                ("|", Operator),
                ("@", Operator),
                ("$(", Punctuation),
                (")", Punctuation),
                ("$", Punctuation),
                ("$", Punctuation),
                ("# link", Comment),
                (".PHONY", Keyword),
                (":", Operator),
            ]
        );
        assert_eq!(
            identifiers(text),
            [
                "CC", "OBJS", "SRCS", "all", "prog", "prog", "OBJS", "dir", "CC", "@", "^", "all"
            ]
        );
    }

    #[test]
    fn assignments() {
        use Kind::*;
        // Every operator, and the modifiers before them.
        let text = "a = 1\nb := 2\nc ::= 3\nd :::= 4\ne += 5\nf ?= 6\n\
                    export override g = 7\nprivate h=8\n";
        assert_eq!(
            tokens(text),
            [
                ("=", Operator),
                (":=", Operator),
                ("::=", Operator),
                (":::=", Operator),
                ("+=", Operator),
                ("?=", Operator),
                ("export", Keyword),
                ("override", Keyword),
                ("=", Operator),
                ("private", Keyword),
                ("=", Operator),
            ]
        );
        assert_eq!(identifiers(text), ["a", "b", "c", "d", "e", "f", "g", "h"]);
        // make reads an assignment before anything else, so a variable
        // can be named after a directive.
        assert_eq!(
            tokens("ifeq = 1\nexport := 2\n"),
            [("=", Operator), (":=", Operator)]
        );
        assert_eq!(identifiers("ifeq = 1\nexport := 2\n"), ["ifeq", "export"]);
        // A name can have references in it, and its text is an
        // identifier too.
        assert_eq!(
            tokens("obj-$(CONFIG_X) += x.o"),
            [("$(", Punctuation), (")", Punctuation), ("+=", Operator)]
        );
        assert_eq!(identifiers("obj-$(CONFIG_X) += x.o"), ["obj-", "CONFIG_X"]);
        // A name can't have a space in it.
        assert_eq!(tokens("a b = c"), []);
    }

    #[test]
    fn comments_and_continuations() {
        use Kind::*;
        // A backslash at the end of a line goes on to the next, even in a
        // comment.
        assert_eq!(
            tokens("# a \\\nb\nc = 1 \\\n  2 # d\n"),
            [
                ("# a \\\nb", Comment),
                ("=", Operator),
                ("\\", Escape),
                ("# d", Comment)
            ]
        );
        // A backslash quotes a `#`, and make takes out half of those
        // before a `#` that starts a comment.
        assert_eq!(
            tokens("a = \\#b \\\\# c"),
            [
                ("=", Operator),
                ("\\#", Escape),
                ("\\\\", Escape),
                ("# c", Comment)
            ]
        );
        // A `#` in a reference doesn't start a comment.
        assert_eq!(
            tokens("a = $(subst #,x,y)"),
            [
                ("=", Operator),
                ("$(", Punctuation),
                ("subst", Keyword),
                (",", Punctuation),
                (",", Punctuation),
                (")", Punctuation),
            ]
        );
        // A carriage return before a line feed is part of the line break.
        assert_eq!(
            tokens("a = b \\\r\n c # d\r\n"),
            [("=", Operator), ("\\", Escape), ("# d", Comment)]
        );
    }

    #[test]
    fn references() {
        use Kind::*;
        let text = "x = $(a) ${b} $c $@ $$d $(e:.c=.o) $($(f)_g) $(h $(i))";
        assert_eq!(
            tokens(text),
            [
                ("=", Operator),
                ("$(", Punctuation),
                (")", Punctuation),
                ("${", Punctuation),
                ("}", Punctuation),
                ("$", Punctuation),
                ("$", Punctuation),
                ("$$", Escape),
                ("$(", Punctuation),
                (":", Operator),
                ("=", Operator),
                (")", Punctuation),
                ("$($(", Punctuation),
                (")", Punctuation),
                (")", Punctuation),
                ("$(", Punctuation),
                ("$(", Punctuation),
                ("))", Punctuation),
            ]
        );
        // The name with a space in it isn't an identifier.
        assert_eq!(
            identifiers(text),
            ["x", "a", "b", "c", "@", "e", "f", "_g", "i"]
        );
        // Without a `$` before it, the first `)` ends a reference.
        assert_eq!(identifiers("x = $(a(b)c)"), ["x", "a(b"]);
        // When the parentheses don't match, make doesn't expand the name,
        // and the reference takes the rest of the text.
        assert_eq!(
            tokens("x = $(a $(b) c"),
            [("=", Operator), ("$(", Punctuation), (")", Punctuation)]
        );
        // `$` and one byte, or one character, is a reference.
        assert_eq!(identifiers("x = $é"), ["x", "é"]);
    }

    #[test]
    fn functions() {
        use Kind::*;
        // A function's name needs a space after it. The arguments are split
        // at commas, but only as many as the function takes.
        let text = "x = $(if $(a),b,c,d) $(info) $(subst a,b,c,d)";
        assert_eq!(
            tokens(text),
            [
                ("=", Operator),
                ("$(", Punctuation),
                ("if", Keyword),
                ("$(", Punctuation),
                ("),", Punctuation),
                (",", Punctuation),
                (")", Punctuation),
                ("$(", Punctuation),
                (")", Punctuation),
                ("$(", Punctuation),
                ("subst", Keyword),
                (",", Punctuation),
                (",", Punctuation),
                (")", Punctuation),
            ]
        );
        assert_eq!(identifiers(text), ["x", "a", "info"]);
        // Only the kind of parenthesis that the call uses counts.
        assert_eq!(
            tokens("x = ${if a,{b,c},d}"),
            [
                ("=", Operator),
                ("${", Punctuation),
                ("if", Keyword),
                (",", Punctuation),
                (",", Punctuation),
                ("}", Punctuation),
            ]
        );
        // Some arguments are names.
        assert_eq!(
            identifiers("x = $(foreach v,a b,$(v)) $(call f,y) $(origin z)"),
            ["x", "v", "v", "f", "z"]
        );
    }

    #[test]
    fn conditionals() {
        use Kind::*;
        let text = "ifeq ($(a),b)\nelse ifneq \"a\" 'b'\nelse ifdef c\nelse\nendif # x\n";
        assert_eq!(
            tokens(text),
            [
                ("ifeq", Keyword),
                ("($(", Punctuation),
                ("),", Punctuation),
                (")", Punctuation),
                ("else", Keyword),
                ("ifneq", Keyword),
                ("\"a\"", String),
                ("'b'", String),
                ("else", Keyword),
                ("ifdef", Keyword),
                ("else", Keyword),
                ("endif", Keyword),
                ("# x", Comment),
            ]
        );
        assert_eq!(identifiers(text), ["a", "c"]);
        // A conditional needs a space after its word.
        assert_eq!(tokens("ifeq(a,b)\n"), []);
        // In a rule's recipe, a line that starts with a tab is part of the
        // recipe, even a conditional.
        assert_eq!(
            tokens("a:\n\tifeq x\nifeq (a,b)\nendif\n"),
            [
                (":", Operator),
                ("ifeq", Keyword),
                ("(", Punctuation),
                (",", Punctuation),
                (")", Punctuation),
                ("endif", Keyword),
            ]
        );
    }

    #[test]
    fn define() {
        use Kind::*;
        let text = "define a :=\n$(b) # c\ndefine d\nendef\n\tendef\n endef # e\nx = 1\n";
        assert_eq!(
            tokens(text),
            [
                ("define", Keyword),
                (":=", Operator),
                ("$(", Punctuation),
                (")", Punctuation),
                ("define", Keyword),
                ("endef", Keyword),
                ("endef", Keyword),
                ("# e", Comment),
                ("=", Operator),
            ]
        );
        assert_eq!(identifiers(text), ["a", "b", "x"]);
        // A reference in the body can go on to the next line.
        assert_eq!(
            tokens("define a\n$(foreach v,\nb,c)\nendef\n"),
            [
                ("define", Keyword),
                ("$(", Punctuation),
                ("foreach", Keyword),
                (",", Punctuation),
                (",", Punctuation),
                (")", Punctuation),
                ("endef", Keyword),
            ]
        );
        assert_eq!(
            tokens("override undefine a"),
            [("override", Keyword), ("undefine", Keyword)]
        );
    }

    #[test]
    fn directives() {
        use Kind::*;
        assert_eq!(
            tokens("include a.mk $(b)\n-include c\nvpath %.c src\nexport d e\nunexport\n"),
            [
                ("include", Keyword),
                ("$(", Punctuation),
                (")", Punctuation),
                ("-include", Keyword),
                ("vpath", Keyword),
                ("export", Keyword),
                ("unexport", Keyword),
            ]
        );
        assert_eq!(identifiers("export d e\n"), ["d", "e"]);
    }

    #[test]
    fn rules() {
        use Kind::*;
        let text = "a b: c | d .WAIT e\nf:: g\nh i &: j\n%.o: %.c\n$(OBJS): %.o: %.c\n\
                    .PHONY: all\n";
        assert_eq!(
            tokens(text),
            [
                (":", Operator),
                ("|", Operator),
                (".WAIT", Keyword),
                ("::", Operator),
                ("&:", Operator),
                (":", Operator),
                ("$(", Punctuation),
                (")", Punctuation),
                (":", Operator),
                (":", Operator),
                (".PHONY", Keyword),
                (":", Operator),
            ]
        );
        assert_eq!(
            identifiers(text),
            [
                "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "%.o", "%.c", "OBJS", "%.o",
                "%.c", "all"
            ]
        );
        // A word with a reference in it is only colored there.
        assert_eq!(identifiers("$(o)/%.o: x$(y)"), ["o", "y"]);
        // A backslash quotes a colon and a space in a name.
        assert_eq!(identifiers("a\\:b: c\\ d"), ["a\\:b", "c\\ d"]);
        // Colons in a reference aren't the rule's.
        assert_eq!(
            tokens("$(a:b=c): d"),
            [
                ("$(", Punctuation),
                (":", Operator),
                ("=", Operator),
                (")", Punctuation),
                (":", Operator),
            ]
        );
    }

    #[test]
    fn target_specific_variables() {
        use Kind::*;
        // The rest of the line after a `;` is part of the value, and so is
        // a `#` in it.
        let text = "a b: export X += 1; 2 # 3\nc: Y = 1 # 2\n";
        assert_eq!(
            tokens(text),
            [
                (":", Operator),
                ("export", Keyword),
                ("+=", Operator),
                (":", Operator),
                ("=", Operator),
                ("# 2", Comment),
            ]
        );
        assert_eq!(identifiers(text), ["a", "b", "X", "c", "Y"]);
        // A line with a tab after one isn't part of a recipe.
        assert_eq!(
            tokens("a: X = 1\n\tY = 2\n"),
            [(":", Operator), ("=", Operator), ("=", Operator)]
        );
    }

    #[test]
    fn recipes() {
        use Kind::*;
        // Recipes are shell commands, after the flags. A `;` on the rule's
        // line starts one, and a `#` after it is the shell's.
        let text = "a: b ; echo $@ # c\n\t@-if [ -f x ]; then cat \"$<\" >$$out; fi\n";
        assert_eq!(
            tokens(text),
            [
                (":", Operator),
                (";", Punctuation),
                ("$", Punctuation),
                ("# c", Comment),
                ("@-", Operator),
                ("if", Keyword),
                (";", Punctuation),
                ("then", Keyword),
                ("\"", String),
                ("$", Punctuation),
                ("\"", String),
                (">", Operator),
                ("$$", Punctuation),
                (";", Punctuation),
                ("fi", Keyword),
            ]
        );
        assert_eq!(
            identifiers(text),
            ["a", "b", "echo", "@", "cat", "<", "out"]
        );
        // Comment lines and conditionals don't end a recipe, but other
        // lines do, so the line with a tab after an assignment is another
        // assignment.
        let text = "a:\n# x\n\tfoo\nb = 1\n\tc = 2\n";
        assert_eq!(
            tokens(text),
            [
                (":", Operator),
                ("# x", Comment),
                ("=", Operator),
                ("=", Operator)
            ]
        );
        assert_eq!(identifiers(text), ["a", "foo", "b", "c"]);
        // A line continuation in a recipe is the shell's, and so is a quote
        // that goes on to the next line. make takes out the tab after it.
        assert_eq!(
            tokens("a:\n\techo 'x \\\n\ty' \\\n\t$(z)\n"),
            [
                (":", Operator),
                ("'x \\\n", String),
                ("y'", String),
                ("\\\n", Escape),
                ("$(", Punctuation),
                (")", Punctuation),
            ]
        );
    }

    #[test]
    fn recipe_settings() {
        use Kind::*;
        // `.RECIPEPREFIX` changes the prefix, for the rules after it.
        assert_eq!(
            identifiers(".RECIPEPREFIX = >\na:\n>echo\n\tb = 1\n"),
            [".RECIPEPREFIX", "a", "echo", "b"]
        );
        // With `.ONESHELL`, a recipe is one script, and make takes the flags
        // out of each of its lines.
        assert_eq!(
            tokens(".ONESHELL:\na:\n\t@if true; then\n\t-  echo; fi\n"),
            [
                (".ONESHELL", Keyword),
                (":", Operator),
                (":", Operator),
                ("@", Operator),
                ("if", Keyword),
                (";", Punctuation),
                ("then", Keyword),
                ("-", Operator),
                (";", Punctuation),
                ("fi", Keyword),
            ]
        );
        // A SHELL in another language picks its lexer, and one that tergi
        // doesn't know leaves recipes plain.
        assert_eq!(
            tokens("SHELL := python3\na:\n\tprint('x')\n"),
            [
                (":=", Operator),
                (":", Operator),
                ("(", Punctuation),
                ("'x'", String),
                (")", Punctuation),
            ]
        );
        assert_eq!(
            tokens("SHELL := cmd.exe\na:\n\tif x ( echo $(y) )\n"),
            [
                (":=", Operator),
                (":", Operator),
                ("$(", Punctuation),
                (")", Punctuation),
            ]
        );
    }

    #[test]
    fn shell_commands() {
        use Kind::*;
        // `!=` values and the argument of `shell` are shell commands too.
        assert_eq!(
            tokens("a != ls | wc -l\nb = $(shell echo \"$$x\")"),
            [
                ("!=", Operator),
                ("|", Operator),
                ("=", Operator),
                ("$(", Punctuation),
                ("shell", Keyword),
                ("\"", String),
                ("$$", Punctuation),
                ("\"", String),
                (")", Punctuation),
            ]
        );
    }

    #[test]
    fn quoted_semicolons() {
        use Kind::*;
        // find_map_unquote takes the backslash out of `\;`, and make then
        // finds that `;` after it expands the prerequisites. So the recipe
        // starts there. In the targets, it ends the line.
        assert_eq!(tokens(r"a: b\;echo"), [(":", Operator), (";", Punctuation)]);
        assert_eq!(identifiers(r"a: b\;echo"), ["a", "b", "echo"]);
        assert_eq!(identifiers(r"a\;b: c"), ["a"]);
    }

    #[test]
    fn byte_order_mark() {
        assert_eq!(identifiers("\u{feff}a = 1\n"), ["a"]);
    }
}
