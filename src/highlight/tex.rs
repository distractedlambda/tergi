//! A lexer for TeX and LaTeX.
//!
//! It reads a file the way TeX does, following the tokenizer in LuaTeX's
//! `textoken.c`. TeX reads a line at a time, takes the spaces off its
//! end and puts an end-of-line character after it. Then it turns the
//! characters into tokens by their categories, or catcodes: a `\` starts
//! a control sequence, a `%` starts a comment that runs to the end of the
//! line, and `^^` sequences such as `^^M` stand for other characters.
//! Unicode letters are letters, as in LuaLaTeX and XeLaTeX.
//!
//! The catcodes change as TeX reads, and the rest of the file reads
//! differently after they do. So the lexer follows the ways of changing
//! them that LaTeX documents and packages use: `\makeatletter`, expl3's
//! syntax, assignments to `\catcode`, and the commands and environments
//! that read text verbatim, such as `\verb`, `verbatim` and `\url`. Each
//! change lasts until the group it was made in ends, as in TeX.

use std::collections::HashMap;
use std::ops::Range;

use super::{Kind, Language, Tokens};

// The categories of characters.
const ESCAPE: u8 = 0;
const BEGIN_GROUP: u8 = 1;
const END_GROUP: u8 = 2;
const MATH_SHIFT: u8 = 3;
const ALIGNMENT: u8 = 4;
const END_OF_LINE: u8 = 5;
const PARAMETER: u8 = 6;
const SUPERSCRIPT: u8 = 7;
const SUBSCRIPT: u8 = 8;
const IGNORED: u8 = 9;
const SPACE: u8 = 10;
const LETTER: u8 = 11;
const OTHER: u8 = 12;
const ACTIVE: u8 = 13;
const COMMENT: u8 = 14;
const INVALID: u8 = 15;

pub fn lex(text: &str, lang: Language, out: &mut Tokens) {
    let mut cat = Catcodes::latex();
    // LaTeX reads packages and classes with `@` as a letter.
    if lang == Language::LatexPackage {
        cat.set('@', LETTER);
    }
    let mut lexer = Lexer {
        text,
        input: Input::new(text),
        cat,
        out,
        pushed: Vec::new(),
        groups: Vec::new(),
        expl: None,
        naming: 0,
        global: false,
        short_verbs: HashMap::new(),
        skipping: None,
    };
    while let Some(t) = lexer.next() {
        lexer.token(&t);
    }
}

/// The category of each character.
#[derive(Clone)]
struct Catcodes {
    ascii: [u8; 128],
    /// The characters past ASCII whose categories LaTeX sets. The others
    /// are letters if they're Unicode letters and marks, and other
    /// characters if not.
    wide: HashMap<char, u8>,
}

impl Catcodes {
    /// The categories in a LaTeX document, as LuaLaTeX sets them. LaTeX
    /// makes most control characters invalid, the form feed active and
    /// the byte order mark ignored.
    fn latex() -> Self {
        let mut ascii = [OTHER; 128];
        ascii[..32].fill(INVALID);
        for (c, cat) in [
            ('\t', SPACE),
            ('\n', OTHER),
            ('\x0c', ACTIVE),
            ('\r', END_OF_LINE),
            (' ', SPACE),
            ('\\', ESCAPE),
            ('{', BEGIN_GROUP),
            ('}', END_GROUP),
            ('$', MATH_SHIFT),
            ('&', ALIGNMENT),
            ('#', PARAMETER),
            ('^', SUPERSCRIPT),
            ('_', SUBSCRIPT),
            ('~', ACTIVE),
            ('%', COMMENT),
            ('\x7f', INVALID),
        ] {
            ascii[c as usize] = cat;
        }
        for c in b'a'..=b'z' {
            ascii[usize::from(c)] = LETTER;
            ascii[usize::from(c.to_ascii_uppercase())] = LETTER;
        }
        // The soft hyphen is active, and the byte order mark is ignored.
        let wide = HashMap::from([('\u{ad}', ACTIVE), ('\u{feff}', IGNORED)]);
        Catcodes { ascii, wide }
    }

    fn get(&self, c: char) -> u8 {
        match self.ascii.get(c as usize) {
            Some(&cat) => cat,
            None => match self.wide.get(&c) {
                Some(&cat) => cat,
                // LaTeX makes the characters in Unicode's categories L and
                // M letters. Rust's alphabetic property is close to that.
                None if c.is_alphabetic() => LETTER,
                None => OTHER,
            },
        }
    }

    fn set(&mut self, c: char, cat: u8) {
        match self.ascii.get_mut(c as usize) {
            Some(slot) => *slot = cat,
            None => {
                self.wide.insert(c, cat);
            }
        }
    }
}

/// One character of the line that TeX is reading, and the bytes of the
/// text it came from. A `^^` sequence that TeX has replaced with the
/// character it stands for is one unit that covers all of it. The
/// end-of-line character that TeX adds is a unit that covers nothing.
#[derive(Debug, Clone, Copy)]
struct Unit {
    ch: char,
    start: usize,
    end: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    NewLine,
    MidLine,
    SkipBlanks,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum What {
    /// A control sequence. `word` says whether its name starts with a
    /// letter.
    Cs { name: String, word: bool },
    /// A character with its category.
    Char { ch: char, cat: u8 },
    /// A space, from a space or the end of a line.
    Space,
    /// The `\par` that an empty line makes.
    Par,
    /// Text that TeX skips: a comment, or the rest of a line after an
    /// end-of-line character.
    Skipped,
    /// A character that TeX ignores or rejects. It makes a token only
    /// when it's written as a `^^` sequence, so that it can be colored.
    Dropped,
}

#[derive(Debug, Clone)]
struct Tok {
    what: What,
    start: usize,
    end: usize,
    /// Whether a `^^` sequence made the token, as in `^^M`.
    reduced: bool,
}

impl Tok {
    fn is_char(&self, c: char, cat: u8) -> bool {
        self.what == What::Char { ch: c, cat }
    }

    fn cat(&self) -> Option<u8> {
        match self.what {
            What::Char { cat, .. } => Some(cat),
            _ => None,
        }
    }
}

/// TeX's tokenizer over the lines of a text.
struct Input<'a> {
    text: &'a str,
    /// Where the next line starts.
    next: usize,
    /// The units of the current line.
    buf: Vec<Unit>,
    /// The next unit to read.
    loc: usize,
    /// Where the current line starts, and where it ends before its line
    /// break, past the spaces that TeX takes off.
    line_start: usize,
    line_end: usize,
    state: State,
    /// TeX's `\endlinechar`, or `None` when it's out of range.
    end_line_char: Option<char>,
    /// The rest of a line that an end-of-line character in its middle
    /// skips, to give out after the token for that character.
    queued: Option<Tok>,
}

impl<'a> Input<'a> {
    fn new(text: &'a str) -> Self {
        Input {
            text,
            next: 0,
            buf: Vec::new(),
            loc: 0,
            line_start: 0,
            line_end: 0,
            state: State::NewLine,
            end_line_char: Some('\r'),
            queued: None,
        }
    }

    /// Read the next line into the buffer, as `input_line` in web2c and
    /// `next_line` do. A line ends at a line feed, a carriage return or
    /// both. TeX takes the spaces off its end, but not tabs, and adds the
    /// end-of-line character. A text that ends with a line break has no
    /// empty line after it. Returns false at the end of the text.
    fn read_line(&mut self) -> bool {
        if self.next >= self.text.len() {
            return false;
        }
        let start = self.next;
        let rest = &self.text[start..];
        let len = rest.find(['\n', '\r']).unwrap_or(rest.len());
        let content = rest[..len].trim_end_matches(' ');
        self.buf.clear();
        self.buf.extend(content.char_indices().map(|(i, ch)| Unit {
            ch,
            start: start + i,
            end: start + i + ch.len_utf8(),
        }));
        let content_end = start + content.len();
        if let Some(ch) = self.end_line_char {
            self.buf.push(Unit {
                ch,
                start: content_end,
                end: content_end,
            });
        }
        let b = rest.as_bytes();
        self.next = start
            + match b.get(len) {
                Some(b'\r') if b.get(len + 1) == Some(&b'\n') => len + 2,
                Some(_) => len + 1,
                None => len,
            };
        self.line_start = start;
        self.line_end = start + len;
        self.loc = 0;
        true
    }

    /// Whether unit `i` is the end-of-line character that TeX added.
    fn is_line_end(&self, i: usize) -> bool {
        self.buf.get(i).is_some_and(|u| u.start == u.end)
    }

    /// Where unit `i` starts in the text, or where the line's text ends
    /// if it's past the units.
    fn pos(&self, i: usize) -> usize {
        match self.buf.get(i) {
            Some(u) => u.start,
            None => self.buf.last().map_or(self.line_start, |u| u.end),
        }
    }

    /// The next token, as `get_next` reads it from a file, with the
    /// categories in `cat`.
    fn next(&mut self, cat: &Catcodes) -> Option<Tok> {
        if let Some(t) = self.queued.take() {
            return Some(t);
        }
        'outer: loop {
            if self.loc >= self.buf.len() {
                if !self.read_line() {
                    return None;
                }
                self.state = State::NewLine;
                continue;
            }
            let Unit { ch, start, end } = self.buf[self.loc];
            self.loc += 1;
            let mut ch = ch;
            // A unit can be a `^^` sequence that TeX replaced while it
            // read a control sequence's name before it.
            let mut reduced = end - start > ch.len_utf8();
            let what = loop {
                let c = cat.get(ch);
                match c {
                    IGNORED | INVALID => break What::Dropped,
                    SPACE if self.state != State::MidLine => break What::Dropped,
                    ESCAPE => {
                        let (name, word, state) = self.scan_cs(cat);
                        self.state = state;
                        break What::Cs { name, word };
                    }
                    SUPERSCRIPT if self.sup_mark(&mut ch) => reduced = true,
                    SPACE => {
                        self.state = State::SkipBlanks;
                        break What::Space;
                    }
                    END_OF_LINE => {
                        // The rest of the line is skipped.
                        let end = self.buf[self.loc - 1].end;
                        let rest = self.loc < self.buf.len();
                        self.loc = self.buf.len();
                        if rest && end < self.line_end {
                            self.queued = Some(Tok {
                                what: What::Skipped,
                                start: end,
                                end: self.line_end,
                                reduced: false,
                            });
                        }
                        let what = match self.state {
                            State::MidLine => What::Space,
                            State::NewLine => What::Par,
                            State::SkipBlanks if reduced => What::Dropped,
                            State::SkipBlanks => match self.queued.take() {
                                Some(t) => return Some(t),
                                None => continue 'outer,
                            },
                        };
                        return Some(Tok {
                            what,
                            start,
                            end,
                            reduced,
                        });
                    }
                    COMMENT => {
                        self.loc = self.buf.len();
                        return Some(Tok {
                            what: What::Skipped,
                            start,
                            end: self.line_end,
                            reduced: false,
                        });
                    }
                    _ => {
                        self.state = State::MidLine;
                        break What::Char { ch, cat: c };
                    }
                }
            };
            let end = self.buf[self.loc - 1].end;
            if what == What::Dropped && !reduced {
                continue;
            }
            return Some(Tok {
                what,
                start,
                end,
                reduced,
            });
        }
    }

    /// Read the name of a control sequence after its escape character, as
    /// `scan_control_sequence` does, and return it, whether it's a word,
    /// and the state after it. A `^^` sequence in the name, or right
    /// after it, is replaced in the buffer by the character it stands
    /// for, and the name is read again.
    fn scan_cs(&mut self, cat: &Catcodes) -> (String, bool, State) {
        if self.loc >= self.buf.len() {
            return (String::new(), false, State::MidLine);
        }
        loop {
            let mut k = self.loc;
            let mut ch = self.buf[k].ch;
            k += 1;
            let mut c = cat.get(ch);
            let (word, state);
            if c != LETTER || k >= self.buf.len() {
                word = c == LETTER;
                state = if c == SPACE {
                    State::SkipBlanks
                } else {
                    State::MidLine
                };
                if c == SUPERSCRIPT && self.expand_code(k, ch) {
                    continue;
                }
            } else {
                word = true;
                state = State::SkipBlanks;
                loop {
                    ch = self.buf[k].ch;
                    k += 1;
                    c = cat.get(ch);
                    if c != LETTER || k >= self.buf.len() {
                        break;
                    }
                }
                if c == SUPERSCRIPT && self.expand_code(k, ch) {
                    continue;
                }
                if c != LETTER {
                    k -= 1;
                }
            }
            let name = self.buf[self.loc..k].iter().map(|u| u.ch).collect();
            self.loc = k;
            return (name, word, state);
        }
    }

    /// Replace a `^^` sequence in a control sequence's name with the
    /// character it stands for, as `check_expanded_code` does. The first
    /// `^` is unit `k - 1`.
    fn expand_code(&mut self, k: usize, sup: char) -> bool {
        let at = |i: usize| self.buf.get(i).map(|u| u.ch);
        if at(k) != Some(sup) || k + 1 >= self.buf.len() {
            return false;
        }
        // How many hex digits there are, or 1 for a character such as the
        // `M` of `^^M`. After an error, it's 1 and the result is the `^`.
        let mut digits = 1;
        let mut result = sup;
        if at(k + 1) == Some(sup) && at(k + 2) == Some(sup) {
            if at(k + 3) == Some(sup) && at(k + 4) == Some(sup) {
                if let Some(c) = self.hex(k + 5, 6) {
                    (digits, result) = (6, c);
                }
            } else if let Some(c) = self.hex(k + 3, 4) {
                (digits, result) = (4, c);
            }
        } else {
            let c1 = self.buf[k + 1].ch;
            // LuaTeX drops a byte of a character past ASCII here, which
            // breaks its UTF-8, so we leave the `^^` alone instead.
            if !c1.is_ascii() {
                return false;
            }
            match self.hex(k + 1, 2) {
                Some(c) => (digits, result) = (2, c),
                None => result = shift(c1),
            }
        }
        let removed = if digits > 2 {
            2 * digits - 1
        } else {
            digits + 1
        };
        let end = self.buf[k - 1 + removed].end;
        self.buf[k - 1].ch = result;
        self.buf[k - 1].end = end;
        self.buf.drain(k..k + removed);
        true
    }

    /// The character that `n` lowercase hex digits at unit `i` stand for,
    /// if they're all there.
    fn hex(&self, i: usize, n: usize) -> Option<char> {
        let digits = self.buf.get(i..i + n)?;
        let mut v = 0;
        for u in digits {
            if !matches!(u.ch, '0'..='9' | 'a'..='f') {
                return None;
            }
            v = v * 16 + u.ch.to_digit(16)?;
        }
        // Surrogates and numbers past Unicode aren't characters.
        Some(char::from_u32(v).unwrap_or('\u{fffd}'))
    }

    /// Read the rest of a `^^` sequence after its first `^`, as
    /// `process_sup_mark` does, and replace `ch` with the character it
    /// stands for. Returns false if there's no sequence.
    fn sup_mark(&mut self, ch: &mut char) -> bool {
        let sup = *ch;
        let i = self.loc;
        let at = |j: usize| self.buf.get(j).map(|u| u.ch);
        if at(i) != Some(sup) {
            return false;
        }
        if i + 1 < self.buf.len() {
            if at(i + 1) == Some(sup) && at(i + 2) == Some(sup) {
                let (skip, n) = if at(i + 3) == Some(sup) && at(i + 4) == Some(sup) {
                    (5, 6)
                } else {
                    (3, 4)
                };
                if let Some(c) = self.hex(i + skip, n) {
                    self.loc = i + skip + n;
                    *ch = c;
                    return true;
                }
                // TeX reports an error and goes on as below.
            } else if let Some(c) = self.hex(i + 1, 2) {
                self.loc = i + 3;
                *ch = c;
                return true;
            }
        }
        match at(i + 1) {
            Some(c1) if c1.is_ascii() => {
                self.loc = i + 2;
                *ch = shift(c1);
                true
            }
            _ => false,
        }
    }
}

/// The character that `^^c` stands for.
fn shift(c: char) -> char {
    let v = c as u32;
    char::from_u32(if v < 0x40 { v + 0x40 } else { v - 0x40 }).unwrap_or(c)
}

/// What a group saves, to put back when it ends.
#[derive(Debug, Clone)]
enum Saved {
    Cat(char, u8),
    EndLine(Option<char>),
    /// Whether expl3's syntax was on, and what turning it off puts back.
    Expl(Option<Vec<Saved>>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GroupKind {
    /// `{` and `}`, or `\bgroup` and `\egroup`.
    Brace,
    /// `\begingroup` and `\endgroup`.
    Semi,
    /// `\begin` and `\end`.
    Environment,
}

struct Group {
    kind: GroupKind,
    saved: Vec<Saved>,
}

/// How the body of an environment that LaTeX reads verbatim ends.
#[derive(Clone, Copy, PartialEq, Eq)]
enum EndRule {
    /// At the first `\end{name}`, as in the kernel's `verbatim`. The body
    /// starts right after the `\begin{name}`.
    Verbatim,
    /// At the first `\end{name}` from the next line on, as in listings.
    Listings,
    /// At a line whose first `\end{` names the environment, as in
    /// fancyvrb. The rest of that line is dropped.
    FancyVerb,
    /// At a line that holds `\end{name}` and nothing else, as in the
    /// comment package.
    WholeLine,
    /// At the first `\end{name}` in a line, as in `filecontents`. The
    /// text before it is the body's, and the text after it is dropped.
    FileContents,
}

struct Lexer<'a, 'o> {
    text: &'a str,
    input: Input<'a>,
    cat: Catcodes,
    out: &'o mut Tokens,
    /// Tokens that were read ahead and put back, the next one last.
    pushed: Vec<Tok>,
    groups: Vec<Group>,
    /// What `\ExplSyntaxOff` puts back, while expl3's syntax is on.
    expl: Option<Vec<Saved>>,
    /// How many of the next control sequences are named rather than run,
    /// as after `\def` or `\let`.
    naming: u8,
    /// Whether the last control sequence was `\global`.
    global: bool,
    /// The characters that `\MakeShortVerb` made short forms of `\verb`,
    /// with the categories they had before.
    short_verbs: HashMap<char, u8>,
    /// How many conditionals deep we are in the text that an `\iffalse`
    /// skips, while it does.
    skipping: Option<u32>,
}

impl Lexer<'_, '_> {
    fn next(&mut self) -> Option<Tok> {
        self.pushed.pop().or_else(|| self.input.next(&self.cat))
    }

    fn push(&mut self, r: Range<usize>, kind: Kind) {
        self.out.push(r, kind);
    }

    /// Color a token by what it is, without running it.
    fn color(&mut self, t: &Tok) {
        let kind = match t.what {
            What::Cs { word: true, .. } => Kind::Keyword,
            What::Cs { word: false, .. } => Kind::Escape,
            What::Skipped => Kind::Comment,
            _ if t.reduced => Kind::Escape,
            What::Char { cat, .. } => match cat {
                BEGIN_GROUP | END_GROUP => Kind::Punctuation,
                MATH_SHIFT | ALIGNMENT | SUPERSCRIPT | SUBSCRIPT => Kind::Operator,
                PARAMETER => Kind::Lifetime,
                ACTIVE => Kind::Escape,
                _ => return,
            },
            _ => return,
        };
        self.push(t.start..t.end, kind);
    }

    /// Color a token and do what it does to the categories.
    fn token(&mut self, t: &Tok) {
        if let Some(depth) = self.skipping {
            self.color(t);
            self.skip(t, depth);
            return;
        }
        if let What::Char { ch, cat: ACTIVE } = t.what
            && self.naming == 0
            && self.short_verbs.contains_key(&ch)
        {
            // Read the text as `\verb` would, from this delimiter on.
            self.pushed.push(t.clone());
            self.rewind();
            self.delimited(self.input.loc, Kind::String, None);
            return;
        }
        self.color(t);
        let named = self.naming > 0;
        match &t.what {
            What::Cs { name, .. } => {
                let global = std::mem::replace(&mut self.global, name == "global");
                if named {
                    self.naming -= 1;
                } else if name == "iffalse" && self.starts_line(t) {
                    // An `\iffalse` that starts a line comments out what
                    // follows. Elsewhere, it's mostly in a definition or a
                    // trick with braces, as in `\iffalse{\fi`, or names a
                    // conditional's value, as in
                    // `\expandafter\let\csname ifx\endcsname\iffalse`.
                    self.skipping = Some(0);
                } else {
                    self.command(name, global);
                }
            }
            What::Char { cat: ACTIVE, .. } if named => self.naming -= 1,
            What::Char {
                cat: BEGIN_GROUP, ..
            } => self.begin_group(GroupKind::Brace),
            What::Char { cat: END_GROUP, .. } => self.end_group(GroupKind::Brace),
            What::Char { cat: PARAMETER, .. } => self.parameter(t),
            // These can come between a command such as `\newcommand` and
            // the name it defines.
            What::Char { ch: '*' | '=', .. } | What::Space | What::Skipped | What::Dropped => {}
            _ => self.naming = 0,
        }
    }

    /// Whether only spaces and tabs come before a token on its line.
    fn starts_line(&self, t: &Tok) -> bool {
        let start = self.input.line_start;
        start <= t.start
            && self.text[start..t.start]
                .trim_matches([' ', '\t'])
                .is_empty()
    }

    /// Follow the conditionals in the text that an `\iffalse` skips, `depth`
    /// of them deep, as TeX does: it reads the tokens without running
    /// them, braces too, until the `\fi` or `\else` of the `\iffalse`.
    /// Only TeX's own conditionals count, and LaTeX's internal ones from
    /// `\newif`, whose names have an `@`. Other names that start with
    /// `if` can be macros, such as `\ifthenelse`.
    fn skip(&mut self, t: &Tok, depth: u32) {
        let What::Cs { name, .. } = &t.what else {
            return;
        };
        self.skipping = match name.as_str() {
            "fi" | "else" if depth == 0 => None,
            "fi" => Some(depth - 1),
            "if" | "ifcat" | "ifnum" | "ifdim" | "ifodd" | "ifvmode" | "ifhmode" | "ifmmode"
            | "ifinner" | "ifvoid" | "ifhbox" | "ifvbox" | "ifx" | "ifeof" | "iftrue"
            | "iffalse" | "ifcase" | "ifdefined" | "ifcsname" | "iffontchar" | "ifincsname"
            | "ifprimitive" | "ifabsnum" | "ifabsdim" | "ifcondition" => Some(depth + 1),
            n if n.starts_with("if") && n.contains('@') => Some(depth + 1),
            _ => Some(depth),
        };
    }

    /// A parameter such as `#1` in a definition, or `##` for a `#` in
    /// one, is colored as one token.
    fn parameter(&mut self, t: &Tok) {
        let Some(n) = self.next() else {
            return;
        };
        let joins = n.start == t.end
            && !n.reduced
            && match n.what {
                What::Char { ch, cat: OTHER } => ch.is_ascii_digit(),
                What::Char { cat: PARAMETER, .. } => true,
                _ => false,
            };
        if !joins {
            self.pushed.push(n);
            return;
        }
        self.push(n.start..n.end, Kind::Lifetime);
        if n.cat() == Some(PARAMETER) {
            self.parameter(&n);
        }
    }

    /// Do what a control sequence that LaTeX defines does to the way TeX
    /// reads the rest of the text.
    fn command(&mut self, name: &str, global: bool) {
        match name {
            "makeatletter" => self.assign('@', LETTER, false),
            "makeatother" => self.assign('@', OTHER, false),
            "ExplSyntaxOn" => self.expl_on(),
            "ExplSyntaxOff" => self.expl_off(),
            // These read the package's name, date, version and
            // description, and then turn expl3's syntax on.
            "ProvidesExplPackage" | "ProvidesExplClass" | "ProvidesExplFile" => {
                for _ in 0..4 {
                    self.argument();
                }
                self.expl_on();
            }
            "begin" => self.begin_environment(),
            "end" => {
                if self.environment_name().is_some() {
                    self.end_group(GroupKind::Environment);
                }
            }
            "begingroup" => self.begin_group(GroupKind::Semi),
            "endgroup" => self.end_group(GroupKind::Semi),
            "bgroup" => self.begin_group(GroupKind::Brace),
            "egroup" => self.end_group(GroupKind::Brace),
            "catcode" => self.catcode(global),
            "endlinechar" => {
                if let Some(n) = self.value() {
                    let e = u32::try_from(n).ok().and_then(char::from_u32);
                    self.set_end_line_char(e);
                }
            }
            "@makeother" => {
                if let Some(c) = self.token_char() {
                    self.assign(c, OTHER, false);
                }
            }
            "verb" => self.verb(),
            "MakeShortVerb" | "DefineShortVerb" => self.short_verb(true),
            "DeleteShortVerb" | "UndefineShortVerb" => self.short_verb(false),
            "url" | "nolinkurl" => self.url(false),
            "href" => self.url(true),
            "lstinline" => self.inline_code(false),
            "mintinline" | "mint" => self.inline_code(true),
            "def"
            | "gdef"
            | "edef"
            | "xdef"
            | "noexpand"
            | "string"
            | "meaning"
            | "show"
            | "newcommand"
            | "renewcommand"
            | "providecommand"
            | "DeclareRobustCommand"
            | "NewDocumentCommand"
            | "RenewDocumentCommand"
            | "ProvideDocumentCommand"
            | "DeclareDocumentCommand" => self.naming = 1,
            "let" | "ifx" => self.naming = 2,
            "futurelet" => self.naming = 3,
            // expl3's functions that define a control sequence, such as
            // `\cs_new:Npn`, and that copy one, such as `\cs_set_eq:NN`.
            _ if name.starts_with("cs_") && name.contains(':') => {
                self.naming = if name.contains("_eq:") { 2 } else { 1 };
            }
            _ => {}
        }
    }

    fn begin_group(&mut self, kind: GroupKind) {
        self.groups.push(Group {
            kind,
            saved: Vec::new(),
        });
    }

    /// End the innermost group of this kind and any inside it, and put
    /// back what they changed. TeX would complain about groups that
    /// don't match, but the lexer can't tell a definition's braces from a
    /// group, so it takes the nearest one.
    fn end_group(&mut self, kind: GroupKind) {
        let Some(i) = self.groups.iter().rposition(|g| g.kind == kind) else {
            return;
        };
        let groups: Vec<Group> = self.groups.drain(i..).collect();
        for g in groups.into_iter().rev() {
            for s in g.saved.into_iter().rev() {
                match s {
                    Saved::Cat(c, cat) => self.cat.set(c, cat),
                    Saved::EndLine(e) => self.input.end_line_char = e,
                    Saved::Expl(e) => self.expl = e,
                }
            }
        }
    }

    /// Change a character's category, until the group ends unless it's
    /// global.
    ///
    /// TeX doesn't run the assignments in a definition until the macro is
    /// used, but the lexer can't tell a definition's braces from a
    /// group's. An assignment in a definition changes the categories for
    /// the rest of it, which is mostly harmless, since they come back at
    /// its `}`. But one that changes what's an escape or a brace can make
    /// that `}` something else and change the rest of the file, as
    /// ``\def\x{\catcode`\{=12 }`` would. So inside braces, those
    /// assignments change nothing.
    fn assign(&mut self, c: char, cat: u8, global: bool) {
        let old = self.cat.get(c);
        let structural = |cat| matches!(cat, ESCAPE | BEGIN_GROUP | END_GROUP);
        if (structural(old) || structural(cat))
            && self.groups.iter().any(|g| g.kind == GroupKind::Brace)
        {
            return;
        }
        if global {
            for g in &mut self.groups {
                g.saved
                    .retain(|s| !matches!(s, Saved::Cat(d, _) if *d == c));
            }
        } else if let Some(g) = self.groups.last_mut() {
            g.saved.push(Saved::Cat(c, old));
        }
        self.cat.set(c, cat);
    }

    fn set_end_line_char(&mut self, e: Option<char>) {
        if let Some(g) = self.groups.last_mut() {
            g.saved.push(Saved::EndLine(self.input.end_line_char));
        }
        self.input.end_line_char = e;
    }

    /// Set whether expl3's syntax is on, which is local to the group, as
    /// expl3's `\l__kernel_expl_bool` is.
    fn set_expl(&mut self, expl: Option<Vec<Saved>>) {
        let old = std::mem::replace(&mut self.expl, expl);
        if let Some(g) = self.groups.last_mut() {
            g.saved.push(Saved::Expl(old));
        }
    }

    /// Turn on expl3's syntax, as `\ExplSyntaxOn` does: spaces, tabs and
    /// the ends of lines are ignored, `_` and `:` are letters, and `~` is
    /// a space.
    fn expl_on(&mut self) {
        if self.expl.is_some() {
            return;
        }
        let mut saved: Vec<Saved> = ['\t', ' ', '"', ':', '^', '_', '|', '~']
            .iter()
            .map(|&c| Saved::Cat(c, self.cat.get(c)))
            .collect();
        saved.push(Saved::EndLine(self.input.end_line_char));
        self.set_expl(Some(saved));
        for (c, cat) in [
            ('\t', IGNORED),
            (' ', IGNORED),
            ('"', OTHER),
            (':', LETTER),
            ('^', SUPERSCRIPT),
            ('_', LETTER),
            ('|', OTHER),
            ('~', SPACE),
        ] {
            self.assign(c, cat, false);
        }
        self.set_end_line_char(Some(' '));
    }

    /// Put back what `\ExplSyntaxOn` changed.
    fn expl_off(&mut self) {
        let Some(saved) = self.expl.clone() else {
            return;
        };
        self.set_expl(None);
        for s in saved {
            match s {
                Saved::Cat(c, cat) => self.assign(c, cat, false),
                Saved::EndLine(e) => self.set_end_line_char(e),
                Saved::Expl(_) => {}
            }
        }
    }

    /// The next token that isn't a space, as TeX skips spaces before an
    /// argument. Comments on the way get their color.
    fn next_nonspace(&mut self) -> Option<Tok> {
        loop {
            let t = self.next()?;
            match t.what {
                What::Space | What::Skipped | What::Dropped => self.color(&t),
                _ => return Some(t),
            }
        }
    }

    /// Read the next token that isn't a space with `^^M` active, as
    /// LaTeX does when it looks for the options of an environment that
    /// reads its body verbatim, so that they must be on the same line.
    /// Where the end-of-line character isn't `^^M`, as in expl3's syntax,
    /// they needn't.
    fn next_on_line(&mut self) -> Option<Tok> {
        let old = self.cat.get('\r');
        self.cat.set('\r', ACTIVE);
        let t = self.next_nonspace();
        self.cat.set('\r', old);
        t
    }

    /// Color the tokens that were read ahead as they are. A verbatim
    /// environment's `\@ifnextchar[` reads the token after it before it
    /// changes the categories, so TeX reads that one as usual, though the
    /// environment drops it.
    fn keep_read_ahead(&mut self) {
        for t in std::mem::take(&mut self.pushed) {
            self.color(&t);
        }
    }

    /// Read an undelimited argument, a group in braces or a single token,
    /// and color it without running it. Returns the range of the text
    /// inside the braces.
    fn argument(&mut self) -> Option<Range<usize>> {
        let open = self.next_nonspace()?;
        self.color(&open);
        if open.cat() != Some(BEGIN_GROUP) {
            return None;
        }
        let mut depth = 1;
        loop {
            let Some(t) = self.next() else {
                return Some(open.end..self.text.len());
            };
            self.color(&t);
            match t.cat() {
                Some(BEGIN_GROUP) => depth += 1,
                Some(END_GROUP) => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(open.end..t.start);
                    }
                }
                _ => {}
            }
        }
    }

    /// Read an optional argument in brackets, as `\@ifnextchar[` and
    /// LaTeX's `[#1]` do, and color it. Returns the range of the text
    /// inside the brackets. `same_line` makes the end of the line active
    /// while looking for the `[`, as fancyvrb and listings do, so that
    /// the brackets must start on the same line.
    fn optional(&mut self, same_line: bool) -> Option<Range<usize>> {
        let open = if same_line {
            self.next_on_line()
        } else {
            self.next_nonspace()
        };
        let open = open?;
        if !open.is_char('[', OTHER) {
            self.pushed.push(open);
            return None;
        }
        let mut depth = 0;
        loop {
            let Some(t) = self.next() else {
                return Some(open.end..self.text.len());
            };
            match t.cat() {
                Some(BEGIN_GROUP) => depth += 1,
                Some(END_GROUP) => depth -= 1,
                Some(OTHER) if depth <= 0 && t.is_char(']', OTHER) => {
                    return Some(open.end..t.start);
                }
                _ => {}
            }
            self.color(&t);
        }
    }

    /// Read the name of an environment after `\begin` or `\end`, coloring
    /// it as an identifier when it's plain text in braces.
    fn environment_name(&mut self) -> Option<String> {
        let open = self.next_nonspace()?;
        if open.cat() != Some(BEGIN_GROUP) {
            self.pushed.push(open);
            return None;
        }
        let mut toks = vec![open];
        let mut depth = 1;
        while let Some(t) = self.next() {
            match t.cat() {
                Some(BEGIN_GROUP) => depth += 1,
                Some(END_GROUP) => depth -= 1,
                _ => {}
            }
            toks.push(t);
            if depth == 0 {
                break;
            }
        }
        let inner = &toks[1..toks.len().saturating_sub(1).max(1)];
        let simple = depth == 0
            && !inner.is_empty()
            && inner.iter().all(|t| {
                !t.reduced
                    && matches!(
                        t.what,
                        What::Char {
                            cat: LETTER | OTHER,
                            ..
                        }
                    )
            });
        if !simple {
            for t in &toks {
                self.color(t);
            }
            return None;
        }
        let name = inner
            .iter()
            .map(|t| match t.what {
                What::Char { ch, .. } => ch,
                _ => ' ',
            })
            .collect();
        let (open, close) = (&toks[0], &toks[toks.len() - 1]);
        self.push(open.start..open.end, Kind::Punctuation);
        self.push(inner[0].start..inner[inner.len() - 1].end, Kind::Identifier);
        self.push(close.start..close.end, Kind::Punctuation);
        Some(name)
    }

    fn begin_environment(&mut self) {
        let Some(name) = self.environment_name() else {
            return;
        };
        self.begin_group(GroupKind::Environment);
        match name.as_str() {
            "verbatim" | "verbatim*" => self.raw_body(&name, EndRule::Verbatim, None),
            "comment" => self.raw_body(&name, EndRule::WholeLine, None),
            "lstlisting" => {
                // listings reads its options, and the tokens after them
                // and after the `\begin`, with `@` a letter. It looks for a
                // token after the options too.
                let at = self.cat.get('@');
                self.cat.set('@', LETTER);
                let options = self.optional(true);
                if options.is_some()
                    && let Some(t) = self.next_on_line()
                {
                    self.pushed.push(t);
                }
                self.keep_read_ahead();
                self.cat.set('@', at);
                let lang = options.and_then(|r| listings_language(&self.text[r]));
                self.raw_body(&name, EndRule::Listings, lang);
            }
            "Verbatim" | "Verbatim*" | "BVerbatim" | "BVerbatim*" | "LVerbatim" | "LVerbatim*" => {
                if self.optional(true).is_none() {
                    self.keep_read_ahead();
                }
                self.raw_body(&name, EndRule::FancyVerb, None);
            }
            "minted" => {
                self.optional(false);
                let lang = self
                    .argument()
                    .and_then(|r| super::language_for_info(self.text[r].trim()));
                self.raw_body(&name, EndRule::FancyVerb, lang);
            }
            "filecontents" | "filecontents*" => {
                self.optional(false);
                self.argument();
                self.raw_body(&name, EndRule::FileContents, None);
            }
            _ => {}
        }
    }

    /// Stop reading tokens and go back to the text: put back the token
    /// that was read ahead, if there is one, so that the text is read
    /// from where it starts.
    fn rewind(&mut self) {
        if let Some(t) = self.input.queued.take() {
            self.color(&t);
        }
        if let Some(t) = self.pushed.pop()
            && let Some(i) = self.input.buf.iter().position(|u| u.start == t.start)
        {
            self.input.loc = i;
        }
        self.pushed.clear();
    }

    /// Color the rest of the current line as dropped text, and move past
    /// it.
    fn drop_rest_of_line(&mut self) {
        let start = self.input.pos(self.input.loc);
        if !self.text[start..self.input.line_end].trim().is_empty() {
            self.push(start..self.input.line_end, Kind::Comment);
        }
        self.input.loc = self.input.buf.len();
    }

    /// Color the `\end{name}` at unit `i` of the current line, and end the
    /// environment's group. Returns the unit after it.
    fn end_marker(&mut self, i: usize, name: &str) -> usize {
        let b = &self.input.buf;
        let n = name.chars().count();
        let (end, open, close) = (b[i + 3].end, b[i + 4], b[i + 5 + n]);
        let name = b[i + 5].start..b[i + 4 + n].end;
        self.push(b[i].start..end, Kind::Keyword);
        self.push(open.start..open.end, Kind::Punctuation);
        self.push(name, Kind::Identifier);
        self.push(close.start..close.end, Kind::Punctuation);
        self.end_group(GroupKind::Environment);
        i + 6 + n
    }

    /// Color the body of an environment that LaTeX reads verbatim, and
    /// go on after its end. A body in a language we know is lexed in it.
    fn raw_body(&mut self, name: &str, rule: EndRule, lang: Option<Language>) {
        self.rewind();
        let marker: Vec<char> = format!("\\end{{{name}}}").chars().collect();
        let kind = if rule == EndRule::WholeLine {
            Kind::Comment
        } else {
            Kind::String
        };
        let mut body = self.input.pos(self.input.loc);
        if rule == EndRule::Verbatim {
            if let Some(i) = self.find(self.input.loc, &marker) {
                let end = self.input.buf[i].start;
                self.body(body..end, kind, lang);
                self.input.loc = self.end_marker(i, name);
                self.input.state = State::MidLine;
                return;
            }
        } else {
            self.drop_rest_of_line();
            body = self.input.next;
        }
        while self.input.read_line() {
            let line = &self.input.buf;
            let found = match rule {
                EndRule::Verbatim | EndRule::Listings | EndRule::FileContents => {
                    self.find(0, &marker)
                }
                EndRule::FancyVerb => {
                    let at = self.find(0, &marker[..5]);
                    at.filter(|&i| self.find(i, &marker) == Some(i))
                }
                EndRule::WholeLine => {
                    let len = line.iter().filter(|u| u.end > u.start).count();
                    let whole = len == marker.len() && self.find(0, &marker) == Some(0);
                    whole.then_some(0)
                }
            };
            let Some(i) = found else {
                continue;
            };
            let end = match rule {
                EndRule::FancyVerb | EndRule::WholeLine => self.input.line_start,
                _ => self.input.buf[i].start,
            };
            self.body(body..end, kind, lang);
            if rule == EndRule::FancyVerb && i > 0 {
                let start = self.input.line_start;
                let end = self.input.buf[i].start;
                if !self.text[start..end].trim().is_empty() {
                    self.push(start..end, Kind::Comment);
                }
            }
            self.input.loc = self.end_marker(i, name);
            self.input.state = State::MidLine;
            if matches!(rule, EndRule::FancyVerb | EndRule::FileContents) {
                self.drop_rest_of_line();
            }
            return;
        }
        self.body(body..self.text.len(), kind, lang);
        self.input.loc = self.input.buf.len();
    }

    /// Where `marker` first appears in the current line from unit `from`.
    fn find(&self, from: usize, marker: &[char]) -> Option<usize> {
        let b = &self.input.buf;
        (from..b.len()).find(|&i| {
            b.len() - i >= marker.len()
                && b[i..i + marker.len()]
                    .iter()
                    .map(|u| u.ch)
                    .eq(marker.iter().copied())
        })
    }

    /// Color the text in `r` as `kind`, or lex it as `lang`.
    fn body(&mut self, r: Range<usize>, kind: Kind, lang: Option<Language>) {
        if r.is_empty() {
            return;
        }
        match lang {
            Some(lang) => {
                for (t, k) in lang.lex(&self.text[r.clone()]).0 {
                    self.push(r.start + t.start..r.start + t.end, k);
                }
            }
            None => self.push(r, kind),
        }
    }

    /// Read the text of `\verb`, as LaTeX's `\verb` and `\@sverb` do. A
    /// `*` right after `\verb` makes it `\verb*`. Spaces before the
    /// delimiter are skipped, and the text ends at the delimiter again or
    /// at the end of the line. When the line ends before the delimiter,
    /// the end of the line is the delimiter, and the text is all of the
    /// next line. LaTeX reads the `*` verbatim too, so it's part of the
    /// string.
    fn verb(&mut self) {
        self.rewind();
        let inp = &self.input;
        let mut i = inp.loc;
        if inp
            .buf
            .get(i)
            .is_some_and(|u| u.ch == '*' && u.end > u.start)
        {
            let u = inp.buf[i];
            self.push(u.start..u.end, Kind::String);
            i += 1;
        }
        let inp = &self.input;
        while inp
            .buf
            .get(i)
            .is_some_and(|u| u.ch == ' ' && u.end > u.start)
        {
            i += 1;
        }
        if i >= inp.buf.len() {
            self.input.loc = i;
            return;
        }
        if inp.is_line_end(i) {
            if self.input.read_line() {
                let r = self.input.line_start..self.input.pos(self.input.buf.len() - 1);
                self.body(r, Kind::String, None);
                self.input.loc = self.input.buf.len();
            }
            return;
        }
        self.delimited(i, Kind::String, None);
    }

    /// Make a character a short form of `\verb`, as `\MakeShortVerb{\|}`,
    /// `\MakeShortVerb*` and fancyvrb's `\DefineShortVerb` do, or stop
    /// it from being one, as `\DeleteShortVerb` does. The character
    /// becomes active, and its old category comes back when it stops.
    fn short_verb(&mut self, on: bool) {
        let mut t = self.next_nonspace();
        // The `*` of `\MakeShortVerb*` and the options of
        // `\DefineShortVerb` change how the text looks, not where it ends.
        if let Some(star) = t.take_if(|t| t.is_char('*', OTHER)) {
            self.color(&star);
            t = self.next_nonspace();
        }
        if let Some(open) = t.take_if(|t| t.is_char('[', OTHER)) {
            self.pushed.push(open);
            self.optional(false);
            t = self.next_nonspace();
        }
        let Some(mut t) = t else {
            return;
        };
        let braced = t.cat() == Some(BEGIN_GROUP);
        if braced {
            self.color(&t);
            let Some(inner) = self.next_nonspace() else {
                return;
            };
            t = inner;
        }
        let c = match &t.what {
            What::Cs { name, .. } if name.chars().count() == 1 => name.chars().next(),
            _ => None,
        };
        let Some(c) = c else {
            self.pushed.push(t);
            return;
        };
        self.color(&t);
        if braced && let Some(close) = self.next_nonspace() {
            if close.cat() == Some(END_GROUP) {
                self.color(&close);
            } else {
                self.pushed.push(close);
            }
        }
        if on {
            let old = self.cat.get(c);
            if old != ACTIVE {
                self.short_verbs.insert(c, old);
                self.assign(c, ACTIVE, false);
            }
        } else if let Some(old) = self.short_verbs.remove(&c) {
            self.assign(c, old, false);
        }
    }

    /// Color text that starts with the delimiter at unit `i` and ends at
    /// the next one or at the end of the line. Text in a language we know
    /// is lexed in it, and its delimiters are punctuation.
    fn delimited(&mut self, i: usize, kind: Kind, lang: Option<Language>) {
        let inp = &self.input;
        let delim = inp.buf[i].ch;
        let mut j = i + 1;
        while j < inp.buf.len() && inp.buf[j].ch != delim && !inp.is_line_end(j) {
            j += 1;
        }
        let closed = j < inp.buf.len() && !inp.is_line_end(j);
        let open = inp.buf[i].start..inp.buf[i].end;
        let end = if closed { inp.buf[j].end } else { inp.pos(j) };
        if lang.is_some() {
            self.push(open.clone(), Kind::Punctuation);
            let body_end = if closed { self.input.buf[j].start } else { end };
            self.body(open.end..body_end, kind, lang);
            if closed {
                self.push(body_end..end, Kind::Punctuation);
            }
        } else {
            self.push(open.start..end, kind);
        }
        if closed {
            self.input.loc = j + 1;
            self.input.state = State::MidLine;
        } else {
            self.input.loc = self.input.buf.len();
        }
    }

    /// Read the URL of `\url{...}` or `\href{...}{...}` as hyperref does,
    /// with `%`, `#`, `_` and `^^M` active and `&` and `:` other, so that
    /// it can hold them, and give it the attribute color. `\href`'s text
    /// comes after that and is read as usual.
    fn url(&mut self, href: bool) {
        if href {
            self.optional(false);
        }
        let Some(open) = self.next_nonspace() else {
            return;
        };
        if open.cat() != Some(BEGIN_GROUP) {
            self.pushed.push(open);
            return;
        }
        self.push(open.start..open.end, Kind::Punctuation);
        self.begin_group(GroupKind::Semi);
        for c in ['%', '#', '_'] {
            self.assign(c, ACTIVE, false);
        }
        for c in ['&', ':'] {
            self.assign(c, OTHER, false);
        }
        self.assign('\r', ACTIVE, false);
        let mut depth = 1;
        while let Some(t) = self.next() {
            match t.cat() {
                Some(BEGIN_GROUP) => depth += 1,
                Some(END_GROUP) => depth -= 1,
                _ => {}
            }
            if depth == 0 {
                self.push(t.start..t.end, Kind::Punctuation);
                break;
            }
            self.push(t.start..t.end, Kind::Attribute);
        }
        self.end_group(GroupKind::Semi);
    }

    /// Read the code of `\lstinline[...]`, `\mintinline[...]{lang}` or
    /// `\mint[...]{lang}`. The code is in braces or between two of the
    /// same character, and ends at the end of the line. `lang` says
    /// whether the command takes the language as an argument.
    fn inline_code(&mut self, lang: bool) {
        let options = self.optional(false);
        let lang = if lang {
            self.argument()
                .and_then(|r| super::language_for_info(self.text[r].trim()))
        } else {
            options.and_then(|r| listings_language(&self.text[r]))
        };
        let Some(open) = self.next_nonspace() else {
            return;
        };
        if open.cat() != Some(BEGIN_GROUP) {
            self.pushed.push(open);
            self.rewind();
            if self.input.loc < self.input.buf.len() {
                let kind = Kind::String;
                self.delimited(self.input.loc, kind, lang);
            }
            return;
        }
        self.rewind();
        // The code in braces ends at the brace that matches, or at the end
        // of the line.
        let inp = &self.input;
        let mut depth = 1;
        let mut j = inp.loc;
        while j < inp.buf.len() && !inp.is_line_end(j) {
            match inp.buf[j].ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
            j += 1;
        }
        let closed = depth == 0;
        let body = inp.pos(inp.loc)..inp.pos(j);
        self.push(open.start..open.end, Kind::Punctuation);
        self.body(body, Kind::String, lang);
        if closed {
            let u = self.input.buf[j];
            self.push(u.start..u.end, Kind::Punctuation);
            self.input.loc = j + 1;
            self.input.state = State::MidLine;
        } else {
            self.input.loc = self.input.buf.len();
        }
    }

    /// Read an assignment to `\catcode`, such as ``\catcode`\@=11``, and
    /// make it. Numbers that come from macros or registers can't be known,
    /// so an assignment with one changes nothing.
    fn catcode(&mut self, global: bool) {
        let Some(c) = self.number() else {
            return;
        };
        let Some(cat) = self.value() else {
            return;
        };
        let c = u32::try_from(c).ok().and_then(char::from_u32);
        if let (Some(c), Ok(cat @ 0..=15)) = (c, u8::try_from(cat)) {
            self.assign(c, cat, global);
        }
    }

    /// Read the value of an assignment: an optional `=` and a number.
    fn value(&mut self) -> Option<i64> {
        let t = self.next_nonspace()?;
        if t.is_char('=', OTHER) {
            self.color(&t);
        } else {
            self.pushed.push(t);
        }
        self.number()
    }

    /// The character that a macro's argument stands for, as in
    /// `\@makeother\%` or `\@makeother x`.
    fn token_char(&mut self) -> Option<char> {
        let t = self.next_nonspace()?;
        let c = match &t.what {
            What::Cs { name, .. } if name.chars().count() == 1 => name.chars().next(),
            What::Char { ch, cat } if !matches!(*cat, BEGIN_GROUP | END_GROUP) => Some(*ch),
            _ => None,
        };
        if c.is_some() {
            self.color(&t);
        } else {
            self.pushed.push(t);
        }
        c
    }

    /// Read a number as TeX's `scan_int` does, coloring its tokens: an
    /// optional sign, then a character constant such as `` `\@``, digits,
    /// `'` and octal digits, `"` and hex digits, or a constant that LaTeX
    /// defines, such as `\active`. One space after it is part of it. A
    /// token that ends it is put back.
    fn number(&mut self) -> Option<i64> {
        let mut sign = 1;
        let mut t = self.next_nonspace()?;
        while t.is_char('-', OTHER) || t.is_char('+', OTHER) {
            if t.is_char('-', OTHER) {
                sign = -sign;
            }
            t = self.next_nonspace()?;
        }
        let radix = match &t.what {
            What::Char {
                ch: '`',
                cat: OTHER,
            } => {
                let c = self.next()?;
                let code = match &c.what {
                    What::Cs { name, .. } if name.chars().count() == 1 => name.chars().next(),
                    What::Char { ch, .. } => Some(*ch),
                    _ => None,
                };
                self.color(&c);
                let code = code?;
                self.optional_space();
                return Some(sign * i64::from(u32::from(code)));
            }
            What::Char {
                ch: '\'',
                cat: OTHER,
            } => 8,
            What::Char {
                ch: '"',
                cat: OTHER,
            } => 16,
            What::Char {
                ch: '0'..='9',
                cat: OTHER,
            } => {
                self.pushed.push(t);
                10
            }
            What::Cs { name, .. } => {
                let value = match name.as_str() {
                    "m@ne" => -1,
                    "z@" => 0,
                    "@ne" => 1,
                    "tw@" => 2,
                    "thr@@" => 3,
                    "active" => 13,
                    _ => {
                        self.pushed.push(t);
                        return None;
                    }
                };
                self.color(&t);
                return Some(sign * value);
            }
            _ => {
                self.pushed.push(t);
                return None;
            }
        };
        let mut value: Option<i64> = None;
        loop {
            let Some(d) = self.next() else {
                return value;
            };
            let digit = match d.what {
                What::Char { ch, cat: OTHER } => ch.to_digit(radix),
                What::Char {
                    ch: c @ 'A'..='F',
                    cat: LETTER,
                } if radix == 16 => c.to_digit(16),
                _ => None,
            };
            match digit {
                Some(n) => {
                    let v = value.unwrap_or(0) * i64::from(radix) + i64::from(n);
                    value = Some(v.min(1 << 40));
                }
                // TeX skips comments between the digits.
                None if matches!(d.what, What::Skipped | What::Dropped) => self.color(&d),
                None => {
                    if d.what != What::Space {
                        self.pushed.push(d);
                    }
                    return value.map(|v| sign * v);
                }
            }
        }
    }

    /// Read one optional space, as TeX does after some numbers.
    fn optional_space(&mut self) {
        if let Some(t) = self.next()
            && t.what != What::Space
        {
            self.pushed.push(t);
        }
    }
}

/// The language that listings' options name, as in
/// `language=Python` or `language={[Sharp]C}`.
fn listings_language(options: &str) -> Option<Language> {
    let value = options.split(',').find_map(|o| {
        o.trim()
            .strip_prefix("language")?
            .trim_start()
            .strip_prefix('=')
    })?;
    let value = value
        .trim()
        .trim_start_matches('{')
        .trim_end_matches('}')
        .trim();
    // A dialect in brackets comes before the name.
    let value = match value.strip_prefix('[') {
        Some(v) => v.split_once(']')?.1,
        None => value,
    };
    super::language_for_info(&value.trim().to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;
    use Kind::*;

    /// Each token but the identifiers, as its text and kind.
    fn tokens(text: &str) -> Vec<(&str, Kind)> {
        tokens_as(text, Language::Latex)
    }

    fn tokens_as(text: &str, lang: Language) -> Vec<(&str, Kind)> {
        let mut out = Tokens::default();
        lex(text, lang, &mut out);
        out.colored(text)
    }

    fn identifiers(text: &str) -> Vec<&str> {
        let mut out = Tokens::default();
        lex(text, Language::Latex, &mut out);
        out.identifiers(text)
    }

    #[test]
    fn lexes_a_document() {
        let text = "\\documentclass[a4paper]{article}\n% A comment.\n\\begin{document}\n\
                    Hello, $x^2_i$ \\& 50\\% ~ world.\\\\\n\\section*{Intro} A & B \\\\\n\
                    \\end{document}\n";
        assert_eq!(
            tokens(text),
            [
                ("\\documentclass", Keyword),
                ("{", Punctuation),
                ("}", Punctuation),
                ("% A comment.", Comment),
                ("\\begin", Keyword),
                ("{", Punctuation),
                ("}", Punctuation),
                ("$", Operator),
                ("^", Operator),
                ("_", Operator),
                ("$", Operator),
                ("\\&", Escape),
                ("\\%", Escape),
                ("~", Escape),
                ("\\\\", Escape),
                ("\\section", Keyword),
                ("{", Punctuation),
                ("}", Punctuation),
                ("&", Operator),
                ("\\\\", Escape),
                ("\\end", Keyword),
                ("{", Punctuation),
                ("}", Punctuation),
            ]
        );
        assert_eq!(identifiers(text), ["document", "document"]);
    }

    #[test]
    fn control_sequences() {
        // A control word is a run of letters, which takes in Unicode's,
        // and a control symbol is one other character. A `\` at the end
        // of a line is a control symbol too, for the end of the line.
        let text = "\\a\\bc1\\@ \\\\\\ \\ä\\a@b x\\\n";
        assert_eq!(
            tokens(text),
            [
                ("\\a\\bc", Keyword),
                ("\\@", Escape),
                ("\\\\\\ ", Escape),
                ("\\ä\\a", Keyword),
                ("\\", Escape),
            ]
        );
        // In a package, `@` is a letter.
        assert_eq!(
            tokens_as("\\a@b \\@x", Language::LatexPackage),
            [("\\a@b", Keyword), ("\\@x", Keyword)]
        );
    }

    #[test]
    fn comments_and_line_ends() {
        // Lines end at a line feed, a carriage return or both.
        let text = "a % one  \r\nb%two\rc\\\n%\n";
        assert_eq!(
            tokens(text),
            [
                ("% one  ", Comment),
                ("%two", Comment),
                ("\\", Escape),
                ("%", Comment),
            ]
        );
    }

    #[test]
    fn sup_sequences() {
        // `^^M` is the end of a line, which skips the rest of it. A
        // sequence can make a control sequence, or be in its name. `^^`
        // at the end of a line takes the end-of-line character, which
        // makes it `M`.
        let text = "a^^M b\n^^5cfoo ^^41 \\caf^^^^00e9 x^^\ny ^^25 c\n^^7b^^7d\n";
        assert_eq!(
            tokens(text),
            [
                ("^^M", Escape),
                (" b", Comment),
                ("^^5cfoo", Keyword),
                ("^^41", Escape),
                ("\\caf^^^^00e9", Keyword),
                ("^^", Escape),
                ("^^25 c", Comment),
                ("^^7b^^7d", Escape),
            ]
        );
        // Characters that TeX ignores or rejects get a color only when
        // they're written as `^^` sequences.
        assert_eq!(tokens("a\u{1}b^^01c\u{feff}"), [("^^01", Escape)]);
        // A sequence right after a control word's name is replaced while
        // TeX reads the name.
        assert_eq!(
            tokens("\\relax^^J"),
            [("\\relax", Keyword), ("^^J", Escape)]
        );
        // A `^` that doesn't start a sequence is a superscript.
        assert_eq!(tokens("x^^é"), [("^^", Operator)]);
    }

    #[test]
    fn short_verbs() {
        let text = "\\MakeShortVerb{\\|} |a%b| x |c\n\\DeleteShortVerb\\| |x|";
        assert_eq!(
            tokens(text),
            [
                ("\\MakeShortVerb", Keyword),
                ("{", Punctuation),
                ("\\|", Escape),
                ("}", Punctuation),
                ("|a%b|", String),
                ("|c", String),
                ("\\DeleteShortVerb", Keyword),
                ("\\|", Escape),
            ]
        );
        // Only while the character is active.
        assert_eq!(
            tokens("{\\MakeShortVerb*\\+}+x+ {\\MakeShortVerb\\+ +%+}"),
            [
                ("{", Punctuation),
                ("\\MakeShortVerb", Keyword),
                ("\\+", Escape),
                ("}", Punctuation),
                ("{", Punctuation),
                ("\\MakeShortVerb", Keyword),
                ("\\+", Escape),
                ("+%+", String),
                ("}", Punctuation),
            ]
        );
    }

    #[test]
    fn parameters() {
        let text = "\\def\\a#1#2{#1##2 #}";
        assert_eq!(
            tokens(text),
            [
                ("\\def\\a", Keyword),
                ("#1#2", Lifetime),
                ("{", Punctuation),
                ("#1##2", Lifetime),
                ("#", Lifetime),
                ("}", Punctuation),
            ]
        );
    }

    #[test]
    fn verb() {
        // The delimiter can be any character after `\verb` or `\verb*`
        // and the spaces after them. The text ends at the end of the line
        // if the delimiter doesn't come again, and a `\verb` at the end of
        // a line takes the whole next line.
        let text =
            "\\verb|a%b| \\verb*+x y+ \\verb !\\x! \\verb|open\n\\verb\nnext line % all\n\\verb";
        assert_eq!(
            tokens(text),
            [
                ("\\verb", Keyword),
                ("|a%b|", String),
                ("\\verb", Keyword),
                ("*+x y+", String),
                ("\\verb", Keyword),
                ("!\\x!", String),
                ("\\verb", Keyword),
                ("|open", String),
                ("\\verb", Keyword),
                ("next line % all", String),
                ("\\verb", Keyword),
            ]
        );
    }

    #[test]
    fn verbatim() {
        // The body ends at the first `\end{verbatim}`, and the text after
        // it is read as usual.
        let text = "\\begin{verbatim}a\\end{verbatim}\\x\n\\begin{verbatim*}\n\\foo % x\n\\end{verbatim*} \\y";
        assert_eq!(
            tokens(text),
            [
                ("\\begin", Keyword),
                ("{", Punctuation),
                ("}", Punctuation),
                ("a", String),
                ("\\end", Keyword),
                ("{", Punctuation),
                ("}", Punctuation),
                ("\\x", Keyword),
                ("\\begin", Keyword),
                ("{", Punctuation),
                ("}", Punctuation),
                ("\n\\foo % x\n", String),
                ("\\end", Keyword),
                ("{", Punctuation),
                ("}", Punctuation),
                ("\\y", Keyword),
            ]
        );
        assert_eq!(
            identifiers(text),
            ["verbatim", "verbatim", "verbatim*", "verbatim*"]
        );
        // Without an end, the body goes on to the end of the text.
        assert_eq!(
            tokens("\\begin{verbatim}\n\\x"),
            [
                ("\\begin", Keyword),
                ("{", Punctuation),
                ("}", Punctuation),
                ("\n\\x", String),
            ]
        );
    }

    #[test]
    fn comment_environment() {
        // The rest of the first line is dropped, and the body ends at a
        // line that holds `\end{comment}` and nothing else.
        let text = "\\begin{comment} dropped\n\\foo\n \\end{comment}\n\\end{comment} after\n\
                    \\end{comment}\n\\x";
        assert_eq!(
            tokens(text),
            [
                ("\\begin", Keyword),
                ("{", Punctuation),
                ("}", Punctuation),
                (" dropped", Comment),
                ("\\foo\n \\end{comment}\n\\end{comment} after\n", Comment),
                ("\\end", Keyword),
                ("{", Punctuation),
                ("}", Punctuation),
                ("\\x", Keyword),
            ]
        );
    }

    #[test]
    fn listings() {
        // The options must be on the line of the `\begin`, and the rest of
        // it is dropped, but for a token that LaTeX reads before listings
        // changes the categories, after the options or the `\begin`. The
        // body is lexed in the language they name.
        let text = "\\begin{lstlisting}[language=Python] gone\ndef f(): # c\n    pass \\end{lstlisting} \\x";
        assert_eq!(
            tokens(text),
            [
                ("\\begin", Keyword),
                ("{", Punctuation),
                ("}", Punctuation),
                ("one", Comment),
                ("def", Keyword),
                ("():", Punctuation),
                ("# c", Comment),
                ("pass", Keyword),
                ("\\end", Keyword),
                ("{", Punctuation),
                ("}", Punctuation),
                ("\\x", Keyword),
            ]
        );
    }

    #[test]
    fn iffalse() {
        // An `\iffalse` that starts a line skips the text up to its `\fi`
        // without running it, braces included, and counts the
        // conditionals in it. One elsewhere does nothing.
        let text = "\\iffalse { \\makeatletter\n\\ifx\\verb|\\fi|\\a@b\n\\fi}\\a@b \\verb|x|\n\
                    \\let\\y\\iffalse\\verb|x|";
        assert_eq!(
            tokens(text),
            [
                ("\\iffalse", Keyword),
                ("{", Punctuation),
                ("\\makeatletter", Keyword),
                ("\\ifx\\verb", Keyword),
                ("\\fi", Keyword),
                ("\\a", Keyword),
                ("\\fi", Keyword),
                ("}", Punctuation),
                ("\\a", Keyword),
                ("\\verb", Keyword),
                ("|x|", String),
                ("\\let\\y\\iffalse\\verb", Keyword),
                ("|x|", String),
            ]
        );
    }

    #[test]
    fn listings_read_ahead_with_at_as_a_letter() {
        let text = "\\begin{lstlisting}\\a@b\nx\n\\end{lstlisting}\\a@b";
        assert_eq!(
            tokens(text),
            [
                ("\\begin", Keyword),
                ("{", Punctuation),
                ("}", Punctuation),
                ("\\a@b", Keyword),
                ("x\n", String),
                ("\\end", Keyword),
                ("{", Punctuation),
                ("}", Punctuation),
                ("\\a", Keyword),
            ]
        );
    }

    #[test]
    fn comment_after_listings_begin() {
        // A comment takes the end of the line, so the token that LaTeX
        // reads ahead comes from the next line, and the rest of that one
        // is dropped too.
        let text = "\\begin{lstlisting} % c\n$oo\nbar\n\\end{lstlisting}\n\
                    \\begin{Verbatim}[frame=single] % c\nfoo\n\\end{Verbatim}";
        assert_eq!(
            tokens(text),
            [
                ("\\begin", Keyword),
                ("{", Punctuation),
                ("}", Punctuation),
                ("% c", Comment),
                ("$", Operator),
                ("oo", Comment),
                ("bar\n", String),
                ("\\end", Keyword),
                ("{", Punctuation),
                ("}", Punctuation),
                ("\\begin", Keyword),
                ("{", Punctuation),
                ("}", Punctuation),
                (" % c", Comment),
                ("foo\n", String),
                ("\\end", Keyword),
                ("{", Punctuation),
                ("}", Punctuation),
            ]
        );
    }

    #[test]
    fn fancyvrb_and_minted() {
        // A `[` on the next line isn't Verbatim's options. Its body ends
        // at a line whose first `\end{` is `\end{Verbatim}`, and the rest
        // of that line is dropped.
        let text = "\\begin{minted}[linenos]{rust}\nfn main() {}\n\\end{minted}\n\
                    \\begin{Verbatim}\n[not options]\nx \\end{Verbatim} y\n\\end{Verbatim} z";
        assert_eq!(
            tokens(text),
            [
                ("\\begin", Keyword),
                ("{", Punctuation),
                ("}", Punctuation),
                ("{", Punctuation),
                ("}", Punctuation),
                ("fn", Keyword),
                ("()", Punctuation),
                ("{}", Punctuation),
                ("\\end", Keyword),
                ("{", Punctuation),
                ("}", Punctuation),
                ("\\begin", Keyword),
                ("{", Punctuation),
                ("}", Punctuation),
                ("[not options]\n", String),
                ("x ", Comment),
                ("\\end", Keyword),
                ("{", Punctuation),
                ("}", Punctuation),
                (" y", Comment),
                ("\\end", Keyword),
                ("{", Punctuation),
                ("}", Punctuation),
            ]
        );
    }

    #[test]
    fn filecontents() {
        let text =
            "\\begin{filecontents}[force]{a.txt} gone\n\\x % y\nz\\end{filecontents} after\n\\x";
        assert_eq!(
            tokens(text),
            [
                ("\\begin", Keyword),
                ("{", Punctuation),
                ("}", Punctuation),
                ("{", Punctuation),
                ("}", Punctuation),
                (" gone", Comment),
                ("\\x % y\nz", String),
                ("\\end", Keyword),
                ("{", Punctuation),
                ("}", Punctuation),
                (" after", Comment),
                ("\\x", Keyword),
            ]
        );
    }

    #[test]
    fn catcodes() {
        assert_eq!(
            tokens("\\catcode`\\%=12 a%b"),
            [("\\catcode", Keyword), ("\\%", Escape)]
        );
        // An assignment lasts until the end of its group.
        assert_eq!(
            tokens("{\\catcode`\\%=12 %}%x"),
            [
                ("{", Punctuation),
                ("\\catcode", Keyword),
                ("\\%", Escape),
                ("}", Punctuation),
                ("%x", Comment),
            ]
        );
        // Unless it's global.
        assert_eq!(
            tokens("{\\global\\catcode`\\%=12 }%x"),
            [
                ("{", Punctuation),
                ("\\global\\catcode", Keyword),
                ("\\%", Escape),
                ("}", Punctuation),
            ]
        );
        // Numbers in decimal, hex and octal, and LaTeX's constants.
        let text = "\\catcode 64=11 \\a@b\\catcode\"40=12 \\a@b\\catcode'100=\\active @";
        assert_eq!(
            tokens(text),
            [
                ("\\catcode", Keyword),
                ("\\a@b\\catcode", Keyword),
                ("\\a", Keyword),
                ("\\catcode", Keyword),
                ("\\active", Keyword),
                ("@", Escape),
            ]
        );
        assert_eq!(
            tokens("\\makeatletter\\a@b\\makeatother\\a@b"),
            [("\\makeatletter\\a@b\\makeatother\\a", Keyword)]
        );
        assert_eq!(
            tokens_as("\\@makeother\\%%", Language::LatexPackage),
            [("\\@makeother", Keyword), ("\\%", Escape)]
        );
        assert_eq!(
            tokens("{\\makeatletter\\a@b}\\a@b"),
            [
                ("{", Punctuation),
                ("\\makeatletter\\a@b", Keyword),
                ("}", Punctuation),
                ("\\a", Keyword),
            ]
        );
        // And an environment is a group.
        assert_eq!(
            tokens("\\begin{x}\\makeatletter\\a@b\\end{x}\\a@b"),
            [
                ("\\begin", Keyword),
                ("{", Punctuation),
                ("}", Punctuation),
                ("\\makeatletter\\a@b\\end", Keyword),
                ("{", Punctuation),
                ("}", Punctuation),
                ("\\a", Keyword),
            ]
        );
    }

    #[test]
    fn number_reads_past_a_comment() {
        // TeX reads the `%` while it reads the number, before the
        // assignment, so it's a comment. The digits can go on in the next
        // line.
        assert_eq!(
            tokens("\\catcode`\\%=12%\na%b"),
            [("\\catcode", Keyword), ("\\%", Escape), ("%", Comment)]
        );
        assert_eq!(
            tokens("\\catcode`\\%=1%\n2 %"),
            [("\\catcode", Keyword), ("\\%", Escape), ("%", Comment)]
        );
        // With no end-of-line character, the number goes on in the next
        // line.
        assert_eq!(
            tokens("\\endlinechar=-1\n\\catcode`\\%=1\n2 %"),
            [
                ("\\endlinechar", Keyword),
                ("\\catcode", Keyword),
                ("\\%", Escape),
            ]
        );
    }

    #[test]
    fn braces_in_definitions_stay_braces() {
        // The lexer can't tell a definition's braces from a group, so
        // assignments to the categories of braces and escapes there don't
        // count.
        assert_eq!(
            tokens("\\def\\x{\\catcode`\\{=12 }{}"),
            [
                ("\\def\\x", Keyword),
                ("{", Punctuation),
                ("\\catcode", Keyword),
                ("\\{", Escape),
                ("}{}", Punctuation),
            ]
        );
        assert_eq!(
            tokens("\\catcode`\\{=12 {"),
            [("\\catcode", Keyword), ("\\{", Escape)]
        );
    }

    #[test]
    fn expl3() {
        let text = "\\ExplSyntaxOn\n\\cs_new:Npn \\foo_bar:n #1 { a~b^c }\n\\ExplSyntaxOff\na_b";
        assert_eq!(
            tokens(text),
            [
                ("\\ExplSyntaxOn", Keyword),
                ("\\cs_new:Npn", Keyword),
                ("\\foo_bar:n", Keyword),
                ("#1", Lifetime),
                ("{", Punctuation),
                ("^", Operator),
                ("}", Punctuation),
                ("\\ExplSyntaxOff", Keyword),
                ("_", Operator),
            ]
        );
        // It's local to a group.
        assert_eq!(
            tokens("{\\ExplSyntaxOn}a_b"),
            [
                ("{", Punctuation),
                ("\\ExplSyntaxOn", Keyword),
                ("}", Punctuation),
                ("_", Operator),
            ]
        );
        let text = "\\ProvidesExplPackage{pkg}{2024-01-01}{1.0}{A package}\n\\tl_new:N \\l_pkg_tl";
        assert_eq!(
            tokens_as(text, Language::LatexPackage),
            [
                ("\\ProvidesExplPackage", Keyword),
                ("{", Punctuation),
                ("}{", Punctuation),
                ("}{", Punctuation),
                ("}{", Punctuation),
                ("}", Punctuation),
                ("\\tl_new:N", Keyword),
                ("\\l_pkg_tl", Keyword),
            ]
        );
    }

    #[test]
    fn urls() {
        // A URL can hold `%`, `#`, `_` and `&`, but `\href`'s text is read
        // as usual.
        let text = "\\url{http://a.b/c%20d#e_f&g}%x\n\\href{http://x.y/?a=1&b=2}{50% off_now}%y";
        assert_eq!(
            tokens(text),
            [
                ("\\url", Keyword),
                ("{", Punctuation),
                ("http://a.b/c%20d#e_f&g", Attribute),
                ("}", Punctuation),
                ("%x", Comment),
                ("\\href", Keyword),
                ("{", Punctuation),
                ("http://x.y/?a=1&b=2", Attribute),
                ("}{", Punctuation),
                ("% off_now}%y", Comment),
            ]
        );
    }

    #[test]
    fn inline_code() {
        let text = "\\lstinline[language=Python]|x = 1| \\lstinline{a{b}c} \
                    \\mintinline{rust}{let x} \\mint{python}+y+";
        assert_eq!(
            tokens(text),
            [
                ("\\lstinline", Keyword),
                ("|", Punctuation),
                ("=", Operator),
                ("1", Number),
                ("|", Punctuation),
                ("\\lstinline", Keyword),
                ("{", Punctuation),
                ("a{b}c", String),
                ("}", Punctuation),
                ("\\mintinline", Keyword),
                ("{", Punctuation),
                ("}{", Punctuation),
                ("let", Keyword),
                ("}", Punctuation),
                ("\\mint", Keyword),
                ("{", Punctuation),
                ("}+", Punctuation),
                ("+", Punctuation),
            ]
        );
    }

    #[test]
    fn names_are_not_run() {
        // A control sequence that `\def`, `\let` or `\newcommand` names
        // doesn't do what it does when it's run.
        let text = "\\def\\verb{x}\\let\\a\\url \\newcommand*{\\begin}{} \\verb|y|";
        assert_eq!(
            tokens(text),
            [
                ("\\def\\verb", Keyword),
                ("{", Punctuation),
                ("}", Punctuation),
                ("\\let\\a\\url", Keyword),
                ("\\newcommand", Keyword),
                ("{", Punctuation),
                ("\\begin", Keyword),
                ("}{}", Punctuation),
                ("\\verb", Keyword),
                ("|y|", String),
            ]
        );
    }

    #[test]
    fn languages_of_listings() {
        assert_eq!(
            listings_language("language={[Sharp]C}, basicstyle=x"),
            Some(Language::C)
        );
        assert_eq!(listings_language("language=C++"), Some(Language::Cpp));
        assert_eq!(
            listings_language("numbers=left, language = Python"),
            Some(Language::Python)
        );
        assert_eq!(listings_language("language=Fortran"), None);
        assert_eq!(listings_language("numbers=left"), None);
    }
}
