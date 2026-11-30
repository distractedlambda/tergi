//! A lexer for HTML.
//!
//! It follows the tokenizer of the WHATWG HTML Living Standard, section
//! 13.2.5, state by state. The tokenizer's state also depends on the tree
//! builder: a `title` start tag makes it read RCDATA, a `style` start tag
//! RAWTEXT, and so on, but not in foreign content such as SVG. So `Tree`
//! follows the tree builder of section 13.2.6 as far as it takes to know
//! when those switches happen, with a stack of open elements and the
//! insertion modes.
//!
//! The contents of a `script` element are lexed as JavaScript or JSON,
//! depending on its `type`, and so are the values of event handler
//! attributes such as `onclick`.

use std::ops::Range;

use super::{Kind, Language, Tokens};

pub fn lex(text: &str, out: &mut Tokens) {
    let mut lexer = Lexer {
        text,
        b: text.as_bytes(),
        out,
        tree: Tree::default(),
        text_seen: None,
    };
    lexer.run();
}

/// White space as the tokenizer sees it. The input stream turns carriage
/// returns into line feeds before the tokenizer reads it.
fn is_ws(c: u8) -> bool {
    matches!(c, b'\t' | b'\n' | b'\x0C' | b'\r' | b' ')
}

/// A start or end tag that the tokenizer emitted. The names are in lower
/// case, as the tokenizer gives them to the tree builder. Each attribute
/// has the byte range of its value, without quotes and with its
/// character references as they are in the text. Attributes whose name
/// came before on the same tag aren't here, because the tokenizer drops
/// them.
#[derive(Debug, Default)]
struct Tag {
    name: String,
    attrs: Vec<(String, Range<usize>)>,
    self_closing: bool,
}

impl Tag {
    fn attr<'t>(&self, text: &'t str, name: &str) -> Option<&'t str> {
        self.attrs
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, r)| &text[r.clone()])
    }
}

/// What the tree builder switches the tokenizer to after a start tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Switch {
    Data,
    Rcdata,
    Rawtext,
    ScriptData,
    Plaintext,
}

struct Lexer<'a, 'o> {
    text: &'a str,
    b: &'a [u8],
    out: &'o mut Tokens,
    tree: Tree,
    /// Whether character tokens came since the tree builder last saw a
    /// token, and if so, whether any of them isn't white space.
    text_seen: Option<bool>,
}

impl Lexer<'_, '_> {
    fn push(&mut self, r: Range<usize>, kind: Kind) {
        self.out.push(r, kind);
    }

    /// Character tokens, which the tree builder sees before the next
    /// token. `solid` says whether any of them isn't white space.
    fn chars(&mut self, solid: bool) {
        self.text_seen = Some(solid || self.text_seen == Some(true));
    }

    /// Give the tree builder the text that came before the next token.
    fn flush_text(&mut self) {
        if let Some(solid) = self.text_seen.take() {
            self.tree.text(solid);
        }
    }

    /// The data state, with the states it switches to.
    fn run(&mut self) {
        let n = self.b.len();
        let mut i = 0;
        while i < n {
            match self.b[i] {
                b'<' => i = self.less_than(i),
                b'&' => i = self.text_reference(i),
                _ => {
                    let end = self.b[i..]
                        .iter()
                        .position(|&c| c == b'<' || c == b'&')
                        .map_or(n, |k| i + k);
                    self.chars(self.b[i..end].iter().any(|&c| !is_ws(c)));
                    i = end;
                }
            }
        }
    }

    /// A character reference in text, at the `&` at `i`. Returns where the
    /// text after it starts.
    fn text_reference(&mut self, i: usize) -> usize {
        let (end, decoded) = self.reference(i, false);
        match decoded {
            Some(ws) => {
                self.push(i..end, Kind::Escape);
                self.chars(!ws);
            }
            None => self.chars(true),
        }
        end
    }

    /// The tag open state, at the `<` at `i`.
    fn less_than(&mut self, i: usize) -> usize {
        let b = self.b;
        match b.get(i + 1) {
            Some(c) if c.is_ascii_alphabetic() => self.start_tag(i),
            Some(b'/') => match b.get(i + 2) {
                Some(c) if c.is_ascii_alphabetic() => self.end_tag(i),
                // A missing end tag name. The tokenizer drops `</>`, so
                // it shows as a comment.
                Some(b'>') => {
                    self.push(i..i + 3, Kind::Comment);
                    i + 3
                }
                Some(_) => self.bogus_comment(i, i + 2),
                None => {
                    self.chars(true);
                    i + 2
                }
            },
            Some(b'!') => self.markup_declaration(i),
            Some(b'?') => self.processing_instruction(i),
            _ => {
                self.chars(true);
                i + 1
            }
        }
    }

    /// The end of a tag name that starts at `i`.
    fn name_end(&self, mut i: usize) -> usize {
        let b = self.b;
        while i < b.len() && !is_ws(b[i]) && b[i] != b'/' && b[i] != b'>' {
            i += 1;
        }
        i
    }

    fn start_tag(&mut self, i: usize) -> usize {
        let end = self.name_end(i + 1);
        self.push(i..i + 1, Kind::Punctuation);
        self.push(i + 1..end, Kind::Keyword);
        let name = self.text[i + 1..end].to_ascii_lowercase();
        let Some((tag, end)) = self.tag_rest(end, name, false) else {
            return self.b.len();
        };
        self.flush_text();
        match self.tree.start(&tag, self.text) {
            Switch::Data => end,
            Switch::Rcdata => self.raw_text(end, &tag.name, true),
            Switch::Rawtext => self.raw_text(end, &tag.name, false),
            Switch::ScriptData => self.script(end, &tag),
            Switch::Plaintext => self.b.len(),
        }
    }

    fn end_tag(&mut self, i: usize) -> usize {
        let end = self.name_end(i + 2);
        self.close_tag(i, end)
    }

    /// An end tag from the `<` at `i`, whose name ends at `end`.
    fn close_tag(&mut self, i: usize, end: usize) -> usize {
        self.push(i..i + 2, Kind::Punctuation);
        self.push(i + 2..end, Kind::Keyword);
        let name = self.text[i + 2..end].to_ascii_lowercase();
        let Some((tag, end)) = self.tag_rest(end, name, true) else {
            return self.b.len();
        };
        self.flush_text();
        self.tree.end(&tag.name);
        end
    }

    /// The rest of a tag, from the character after its name, through the
    /// attribute states and the self-closing start tag state. Returns the
    /// tag and where it ends, or `None` if the text ends first, which
    /// drops the tag.
    fn tag_rest(&mut self, mut i: usize, name: String, end: bool) -> Option<(Tag, usize)> {
        #[derive(Clone, Copy)]
        enum State {
            BeforeName,
            Name,
            AfterName,
            BeforeValue,
            AfterQuotedValue,
            SelfClosing,
        }
        let b = self.b;
        let mut tag = Tag {
            name,
            ..Tag::default()
        };
        // The terminator of the tag name, consumed in the tag name state.
        let mut state = match b.get(i) {
            None => return None,
            Some(b'/') => {
                i += 1;
                State::SelfClosing
            }
            Some(b'>') => {
                self.push(i..i + 1, Kind::Punctuation);
                return Some((tag, i + 1));
            }
            Some(_) => {
                i += 1;
                State::BeforeName
            }
        };
        // The current attribute: where its name starts and ends, and
        // whether an attribute with that name came before.
        let mut name_start = i;
        let mut current = (String::new(), false);
        loop {
            let c = b.get(i).copied();
            match state {
                State::BeforeName => match c {
                    Some(c) if is_ws(c) => i += 1,
                    Some(b'/' | b'>') | None => state = State::AfterName,
                    Some(c) => {
                        name_start = i;
                        if c == b'=' {
                            i += 1;
                        }
                        state = State::Name;
                    }
                },
                State::Name => match c {
                    Some(b'=') => {
                        current = self.attribute_name(&mut tag, name_start, i);
                        self.push(i..i + 1, Kind::Punctuation);
                        i += 1;
                        state = State::BeforeValue;
                    }
                    Some(c) if !is_ws(c) && c != b'/' && c != b'>' => i += 1,
                    _ => {
                        current = self.attribute_name(&mut tag, name_start, i);
                        state = State::AfterName;
                    }
                },
                State::AfterName => match c {
                    Some(c) if is_ws(c) => i += 1,
                    Some(b'/') => {
                        i += 1;
                        state = State::SelfClosing;
                    }
                    Some(b'=') => {
                        self.push(i..i + 1, Kind::Punctuation);
                        i += 1;
                        state = State::BeforeValue;
                    }
                    Some(b'>') => {
                        self.push(i..i + 1, Kind::Punctuation);
                        return Some((tag, i + 1));
                    }
                    None => return None,
                    Some(_) => {
                        name_start = i;
                        state = State::Name;
                    }
                },
                State::BeforeValue => match c {
                    Some(c) if is_ws(c) => i += 1,
                    Some(b'>') => {
                        self.push(i..i + 1, Kind::Punctuation);
                        return Some((tag, i + 1));
                    }
                    Some(q @ (b'"' | b'\'')) => {
                        let close = b[i + 1..].iter().position(|&c| c == q);
                        let value = i + 1..close.map_or(b.len(), |k| i + 1 + k);
                        let after = value.end + usize::from(close.is_some());
                        self.attribute_value(&mut tag, &current, &value, i..after, end);
                        // The text ends in the value.
                        close?;
                        i = after;
                        state = State::AfterQuotedValue;
                    }
                    _ => {
                        let stop = b[i..]
                            .iter()
                            .position(|&c| is_ws(c) || c == b'>')
                            .map_or(b.len(), |k| i + k);
                        self.attribute_value(&mut tag, &current, &(i..stop), i..stop, end);
                        // The unquoted value state leaves at white space,
                        // which it consumes, at `>` or at the end.
                        match b.get(stop) {
                            None => return None,
                            Some(b'>') => {
                                self.push(stop..stop + 1, Kind::Punctuation);
                                return Some((tag, stop + 1));
                            }
                            Some(_) => {
                                i = stop + 1;
                                state = State::BeforeName;
                            }
                        }
                    }
                },
                State::AfterQuotedValue => match c {
                    Some(c) if is_ws(c) => {
                        i += 1;
                        state = State::BeforeName;
                    }
                    Some(b'/') => {
                        i += 1;
                        state = State::SelfClosing;
                    }
                    Some(b'>') => {
                        self.push(i..i + 1, Kind::Punctuation);
                        return Some((tag, i + 1));
                    }
                    None => return None,
                    Some(_) => state = State::BeforeName,
                },
                State::SelfClosing => match c {
                    Some(b'>') => {
                        self.push(i - 1..i + 1, Kind::Punctuation);
                        tag.self_closing = true;
                        return Some((tag, i + 1));
                    }
                    None => return None,
                    Some(_) => state = State::BeforeName,
                },
            }
        }
    }

    /// Color the name of an attribute in `start..end`, and add it to the
    /// tag unless it has it already. Returns the name, and whether the tag
    /// had it already.
    fn attribute_name(&mut self, tag: &mut Tag, start: usize, end: usize) -> (String, bool) {
        self.push(start..end, Kind::Attribute);
        let name = self.text[start..end].to_ascii_lowercase();
        let dup = tag.attrs.iter().any(|(n, _)| *n == name);
        if !dup {
            tag.attrs.push((name.clone(), end..end));
        }
        (name, dup)
    }

    /// Color the value of the attribute `current`, which is `value`
    /// without its quotes and `all` with them, and record it on the tag.
    /// The value of an event handler, such as `onclick`, is JavaScript,
    /// unless it has character references in it, which the script would
    /// see decoded.
    fn attribute_value(
        &mut self,
        tag: &mut Tag,
        current: &(String, bool),
        value: &Range<usize>,
        all: Range<usize>,
        end: bool,
    ) {
        let (name, dup) = current;
        if !dup && let Some(a) = tag.attrs.iter_mut().rev().find(|(n, _)| n == name) {
            a.1 = value.clone();
        }
        let mut refs = Vec::new();
        let mut j = value.start;
        while let Some(k) = self.b[j..value.end].iter().position(|&c| c == b'&') {
            let (e, decoded) = self.reference(j + k, true);
            if decoded.is_some() {
                refs.push(j + k..e);
            }
            j = e.min(value.end);
        }
        let handler = !end
            && !dup
            && name.len() > 2
            && name.starts_with("on")
            && name[2..].bytes().all(|c| c.is_ascii_lowercase());
        if handler && refs.is_empty() {
            self.push(all.start..value.start, Kind::String);
            self.embed(value.clone(), Language::JavaScript);
            self.push(value.end..all.end, Kind::String);
            return;
        }
        let mut from = all.start;
        for r in refs {
            self.push(from..r.start, Kind::String);
            from = r.end;
            self.push(r, Kind::Escape);
        }
        self.push(from..all.end, Kind::String);
    }

    /// Lex `r` in another language.
    fn embed(&mut self, r: Range<usize>, lang: Language) {
        for (t, kind) in lang.lex(&self.text[r.clone()]).0 {
            self.push(r.start + t.start..r.start + t.end, kind);
        }
    }

    /// The character reference state, at the `&` at `i`. Returns where the
    /// reference ends and, if it is one, whether it stands for white
    /// space. If it isn't one, the tokenizer reads the characters up to
    /// the end as text, as it would in the state it returns to.
    fn reference(&self, i: usize, in_attribute: bool) -> (usize, Option<bool>) {
        let b = self.b;
        match b.get(i + 1) {
            Some(c) if c.is_ascii_alphanumeric() => {
                // The named character reference state takes the longest
                // name in the table. Names are letters and digits, with a
                // `;` at the end of most.
                let mut j = i + 1;
                while j < b.len() && j - i <= 32 && b[j].is_ascii_alphanumeric() {
                    j += 1;
                }
                let end = if b.get(j) == Some(&b';') && entity(&self.text[i + 1..j + 1]) {
                    Some(j + 1)
                } else {
                    (i + 2..=j).rev().find(|&k| entity(&self.text[i + 1..k]))
                };
                let Some(end) = end else {
                    // The ambiguous ampersand state reads the letters
                    // and digits after it as text.
                    return (i + 1, None);
                };
                // For historical reasons, a name without its `;` in an
                // attribute isn't a reference when a letter, a digit or
                // `=` follows it.
                if in_attribute
                    && b[end - 1] != b';'
                    && b.get(end)
                        .is_some_and(|&c| c == b'=' || c.is_ascii_alphanumeric())
                {
                    return (end, None);
                }
                let ws = matches!(&self.text[i + 1..end], "Tab;" | "NewLine;");
                (end, Some(ws))
            }
            Some(b'#') => {
                let hex = matches!(b.get(i + 2), Some(b'x' | b'X'));
                let start = if hex { i + 3 } else { i + 2 };
                let digit = |c: &u8| {
                    if hex {
                        c.is_ascii_hexdigit()
                    } else {
                        c.is_ascii_digit()
                    }
                };
                let digits = b[start.min(b.len())..]
                    .iter()
                    .take_while(|c| digit(c))
                    .count();
                if digits == 0 {
                    return (start, None);
                }
                let mut code: u32 = 0;
                for &c in &b[start..start + digits] {
                    let d = char::from(c).to_digit(16).unwrap_or(0);
                    code = (code * if hex { 16 } else { 10 } + d).min(0x11_0000);
                }
                let mut end = start + digits;
                if b.get(end) == Some(&b';') {
                    end += 1;
                }
                (end, Some(matches!(code, 0x09 | 0x0A | 0x0C | 0x0D | 0x20)))
            }
            _ => (i + 1, None),
        }
    }

    /// The markup declaration open state, at the `<` of `<!`.
    fn markup_declaration(&mut self, i: usize) -> usize {
        let rest = &self.b[i + 2..];
        if rest.starts_with(b"--") {
            self.comment(i)
        } else if rest.len() >= 7 && rest[..7].eq_ignore_ascii_case(b"doctype") {
            self.doctype(i)
        } else if rest.starts_with(b"[CDATA[") {
            if self.tree.cdata_allowed() {
                let close = self.text[i + 9..].find("]]>").map(|k| i + 9 + k);
                let contents = &self.b[i + 9..close.unwrap_or(self.b.len())];
                if !contents.is_empty() {
                    self.chars(contents.iter().any(|&c| !is_ws(c)));
                }
                let end = close.map_or(self.b.len(), |k| k + 3);
                self.push(i..end, Kind::String);
                end
            } else {
                self.bogus_comment(i, i + 9)
            }
        } else {
            self.bogus_comment(i, i + 2)
        }
    }

    /// A bogus comment from `start`, whose bogus comment state starts at
    /// `from`. It ends at the next `>`.
    fn bogus_comment(&mut self, start: usize, from: usize) -> usize {
        let end = self.b[from..]
            .iter()
            .position(|&c| c == b'>')
            .map_or(self.b.len(), |k| from + k + 1);
        self.push(start..end, Kind::Comment);
        end
    }

    /// A comment from the `<` of `<!--`, through the comment states.
    fn comment(&mut self, i: usize) -> usize {
        #[derive(Clone, Copy)]
        enum State {
            Start,
            StartDash,
            Comment,
            LessThan,
            Bang,
            BangDash,
            BangDashDash,
            EndDash,
            End,
            EndBang,
        }
        let b = self.b;
        let mut j = i + 4;
        let mut state = State::Start;
        let end = loop {
            let c = b.get(j).copied();
            // Whether the state consumes the character, rather than
            // leaving it for the next state.
            let mut consume = true;
            state = match (state, c) {
                (State::Start | State::StartDash | State::End | State::EndBang, Some(b'>')) => {
                    break j + 1;
                }
                (_, None) => break b.len(),
                (State::Start, Some(b'-')) => State::StartDash,
                (State::StartDash, Some(b'-')) => State::End,
                (State::Start | State::StartDash, _) => {
                    consume = false;
                    State::Comment
                }
                (State::Comment, Some(b'<')) => State::LessThan,
                (State::Comment, Some(b'-')) => State::EndDash,
                (State::Comment, _) => State::Comment,
                (State::LessThan, Some(b'!')) => State::Bang,
                (State::LessThan, Some(b'<')) => State::LessThan,
                (State::Bang, Some(b'-')) => State::BangDash,
                (State::BangDash, Some(b'-')) => State::BangDashDash,
                (State::BangDash, _) => {
                    consume = false;
                    State::EndDash
                }
                (State::BangDashDash, _) => {
                    consume = false;
                    State::End
                }
                (State::LessThan | State::Bang, _) => {
                    consume = false;
                    State::Comment
                }
                (State::EndDash, Some(b'-')) => State::End,
                (State::End, Some(b'!')) => State::EndBang,
                (State::End, Some(b'-')) => State::End,
                (State::EndBang, Some(b'-')) => State::EndDash,
                (State::EndDash | State::End | State::EndBang, _) => {
                    consume = false;
                    State::Comment
                }
            };
            if consume {
                j += 1;
            }
        };
        self.push(i..end, Kind::Comment);
        end
    }

    /// A processing instruction, or a bogus comment, from the `<` of
    /// `<?`. A processing instruction ends at the next `>`, whose `?`
    /// before it is part of the delimiter.
    fn processing_instruction(&mut self, i: usize) -> usize {
        let b = self.b;
        match b.get(i + 2) {
            Some(&c) if c.is_ascii_alphabetic() || c == b'_' => {}
            Some(_) => return self.bogus_comment(i, i + 2),
            None => {
                self.push(i..i + 2, Kind::Punctuation);
                return b.len();
            }
        }
        let target = i
            + 2
            + b[i + 2..]
                .iter()
                .take_while(|&&c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
                .count();
        match b.get(target) {
            Some(&c) if is_ws(c) || c == b'?' || c == b'>' => {}
            Some(_) => return self.bogus_comment(i, target),
            None => {}
        }
        let name = &self.text[i + 2..target];
        if name.eq_ignore_ascii_case("xml") || name.eq_ignore_ascii_case("xml-stylesheet") {
            return self.bogus_comment(i, target);
        }
        self.push(i..i + 2, Kind::Punctuation);
        self.push(i + 2..target, Kind::Keyword);
        let Some(k) = b[target..].iter().position(|&c| c == b'>') else {
            return b.len();
        };
        let close = target + k;
        let delimiter = if k > 0 && b[close - 1] == b'?' {
            close - 1
        } else {
            close
        };
        self.push(delimiter..close + 1, Kind::Punctuation);
        close + 1
    }

    /// A DOCTYPE, from the `<` of `<!DOCTYPE`, through the DOCTYPE
    /// states. Its name and the keywords `PUBLIC` and `SYSTEM` get the
    /// keyword color, and its identifiers the string color. What the bogus
    /// DOCTYPE state skips is plain.
    fn doctype(&mut self, i: usize) -> usize {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum State {
            Doctype,
            BeforeName,
            Name,
            AfterName,
            /// After `PUBLIC` or `SYSTEM`, which the flag tells apart,
            /// before any white space.
            AfterKeyword(bool),
            BeforeId(bool),
            /// In a quoted identifier, with its quote.
            Id(bool, u8),
            AfterPublicId,
            BetweenIds,
            AfterSystemId,
            Bogus,
        }
        let b = self.b;
        self.push(i..i + 2, Kind::Punctuation);
        self.push(i + 2..i + 9, Kind::Keyword);
        let mut j = i + 9;
        let mut start = j;
        let mut state = State::Doctype;
        let end = loop {
            let Some(c) = b.get(j).copied() else {
                match state {
                    State::Name => self.push(start..j, Kind::Keyword),
                    State::Id(..) => self.push(start..j, Kind::String),
                    _ => {}
                }
                break j;
            };
            let ws = is_ws(c);
            if c == b'>' {
                match state {
                    State::Name => self.push(start..j, Kind::Keyword),
                    State::Id(..) => self.push(start..j, Kind::String),
                    _ => {}
                }
                if state != State::Doctype {
                    self.push(j..j + 1, Kind::Punctuation);
                    break j + 1;
                }
                // Reconsumed in the before DOCTYPE name state.
                state = State::BeforeName;
                continue;
            }
            let quote = c == b'"' || c == b'\'';
            let mut consume = true;
            state = match state {
                State::Doctype => {
                    consume = ws;
                    State::BeforeName
                }
                State::BeforeName if ws => State::BeforeName,
                State::BeforeName => {
                    start = j;
                    State::Name
                }
                State::Name if ws => {
                    self.push(start..j, Kind::Keyword);
                    State::AfterName
                }
                State::Name => State::Name,
                State::AfterName if ws => State::AfterName,
                State::AfterName => {
                    let word = b.get(j..j + 6);
                    let public = word.is_some_and(|w| w.eq_ignore_ascii_case(b"public"));
                    let system = word.is_some_and(|w| w.eq_ignore_ascii_case(b"system"));
                    if public || system {
                        self.push(j..j + 6, Kind::Keyword);
                        j += 5;
                        State::AfterKeyword(system)
                    } else {
                        consume = false;
                        State::Bogus
                    }
                }
                State::AfterKeyword(system) if ws => State::BeforeId(system),
                State::AfterKeyword(system) | State::BeforeId(system) if quote => {
                    start = j;
                    State::Id(system, c)
                }
                State::BeforeId(system) if ws => State::BeforeId(system),
                State::Id(system, q) if c == q => {
                    self.push(start..j + 1, Kind::String);
                    if system {
                        State::AfterSystemId
                    } else {
                        State::AfterPublicId
                    }
                }
                State::Id(system, q) => State::Id(system, q),
                State::AfterPublicId if ws => State::BetweenIds,
                State::AfterPublicId | State::BetweenIds if quote => {
                    start = j;
                    State::Id(true, c)
                }
                State::BetweenIds if ws => State::BetweenIds,
                State::AfterSystemId if ws => State::AfterSystemId,
                State::Bogus => State::Bogus,
                State::AfterKeyword(_)
                | State::BeforeId(_)
                | State::AfterPublicId
                | State::BetweenIds
                | State::AfterSystemId => {
                    consume = false;
                    State::Bogus
                }
            };
            if consume {
                j += 1;
            }
        };
        self.flush_text();
        self.tree.doctype();
        end
    }

    /// RCDATA, or RAWTEXT if not `references`, from `i` up to the end tag
    /// of the element `name`. Only that end tag ends it, which the
    /// tokenizer calls an appropriate end tag.
    fn raw_text(&mut self, mut i: usize, name: &str, references: bool) -> usize {
        let b = self.b;
        while i < b.len() {
            match b[i] {
                b'&' if references => {
                    let (end, decoded) = self.reference(i, false);
                    if decoded.is_some() {
                        self.push(i..end, Kind::Escape);
                    }
                    i = end;
                }
                b'<' => {
                    if let Some(end) = self.appropriate_end_tag(i, name) {
                        return self.close_tag(i, end);
                    }
                    i += 1;
                }
                _ => i += 1,
            }
        }
        i
    }

    /// Whether the `<` at `i` starts an end tag for `name` that ends the
    /// text of its element. If it does, returns where the name ends. The
    /// end tag name states only take ASCII letters, and an end tag for
    /// another element is text.
    fn appropriate_end_tag(&self, i: usize, name: &str) -> Option<usize> {
        let b = self.b;
        if b.get(i + 1) != Some(&b'/') {
            return None;
        }
        let start = i + 2;
        let end = start
            + b[start..]
                .iter()
                .take_while(|c| c.is_ascii_alphabetic())
                .count();
        let next = *b.get(end)?;
        let ends = is_ws(next) || next == b'/' || next == b'>';
        (ends && end > start && self.text[start..end].eq_ignore_ascii_case(name)).then_some(end)
    }

    /// The contents of a `script` element from `i`, through the script
    /// data states, lexed in the language that its type says, and its end
    /// tag.
    fn script(&mut self, i: usize, tag: &Tag) -> usize {
        #[derive(Clone, Copy)]
        enum State {
            Data,
            LessThan,
            EscapeStart,
            EscapeStartDash,
            Escaped,
            EscapedDash,
            EscapedDashDash,
            EscapedLessThan,
            DoubleEscapeStart(usize),
            DoubleEscaped,
            DoubleEscapedDash,
            DoubleEscapedDashDash,
            DoubleEscapedLessThan,
            DoubleEscapeEnd(usize),
        }
        let b = self.b;
        let mut j = i;
        let mut state = State::Data;
        // Where the end tag starts and where its name ends.
        let close = loop {
            let Some(c) = b.get(j).copied() else {
                break None;
            };
            let mut consume = true;
            state = match state {
                State::Data if c == b'<' => State::LessThan,
                State::Data => State::Data,
                State::LessThan if c == b'/' => match self.appropriate_end_tag(j - 1, "script") {
                    Some(end) => break Some((j - 1, end)),
                    None => State::Data,
                },
                State::LessThan if c == b'!' => State::EscapeStart,
                State::LessThan => {
                    consume = false;
                    State::Data
                }
                State::EscapeStart if c == b'-' => State::EscapeStartDash,
                State::EscapeStartDash if c == b'-' => State::EscapedDashDash,
                State::EscapeStart | State::EscapeStartDash => {
                    consume = false;
                    State::Data
                }
                State::Escaped | State::EscapedDash | State::EscapedDashDash if c == b'<' => {
                    State::EscapedLessThan
                }
                State::Escaped if c == b'-' => State::EscapedDash,
                State::EscapedDash | State::EscapedDashDash if c == b'-' => State::EscapedDashDash,
                State::EscapedDashDash if c == b'>' => State::Data,
                State::Escaped | State::EscapedDash | State::EscapedDashDash => State::Escaped,
                State::EscapedLessThan if c == b'/' => {
                    match self.appropriate_end_tag(j - 1, "script") {
                        Some(end) => break Some((j - 1, end)),
                        None => State::Escaped,
                    }
                }
                State::EscapedLessThan if c.is_ascii_alphabetic() => {
                    consume = false;
                    State::DoubleEscapeStart(j)
                }
                State::EscapedLessThan => {
                    consume = false;
                    State::Escaped
                }
                State::DoubleEscapeStart(start) if is_ws(c) || c == b'/' || c == b'>' => {
                    if b[start..j].eq_ignore_ascii_case(b"script") {
                        State::DoubleEscaped
                    } else {
                        State::Escaped
                    }
                }
                State::DoubleEscapeStart(start) if c.is_ascii_alphabetic() => {
                    State::DoubleEscapeStart(start)
                }
                State::DoubleEscapeStart(_) => {
                    consume = false;
                    State::Escaped
                }
                State::DoubleEscaped | State::DoubleEscapedDash | State::DoubleEscapedDashDash
                    if c == b'<' =>
                {
                    State::DoubleEscapedLessThan
                }
                State::DoubleEscaped if c == b'-' => State::DoubleEscapedDash,
                State::DoubleEscapedDash | State::DoubleEscapedDashDash if c == b'-' => {
                    State::DoubleEscapedDashDash
                }
                State::DoubleEscapedDashDash if c == b'>' => State::Data,
                State::DoubleEscaped | State::DoubleEscapedDash | State::DoubleEscapedDashDash => {
                    State::DoubleEscaped
                }
                State::DoubleEscapedLessThan if c == b'/' => State::DoubleEscapeEnd(j + 1),
                State::DoubleEscapedLessThan => {
                    consume = false;
                    State::DoubleEscaped
                }
                State::DoubleEscapeEnd(start) if is_ws(c) || c == b'/' || c == b'>' => {
                    if b[start..j].eq_ignore_ascii_case(b"script") {
                        State::Escaped
                    } else {
                        State::DoubleEscaped
                    }
                }
                State::DoubleEscapeEnd(start) if c.is_ascii_alphabetic() => {
                    State::DoubleEscapeEnd(start)
                }
                State::DoubleEscapeEnd(_) => {
                    consume = false;
                    State::DoubleEscaped
                }
            };
            if consume {
                j += 1;
            }
        };
        let contents = i..close.map_or(b.len(), |(start, _)| start);
        if let Some(lang) = script_language(tag, self.text) {
            self.embed(contents, lang);
        }
        match close {
            Some((start, end)) => self.close_tag(start, end),
            None => b.len(),
        }
    }
}

/// The JavaScript MIME types that the HTML standard lists, which make a
/// script a classic script.
const JAVASCRIPT_TYPES: &[&str] = &[
    "application/ecmascript",
    "application/javascript",
    "application/x-ecmascript",
    "application/x-javascript",
    "text/ecmascript",
    "text/javascript",
    "text/javascript1.0",
    "text/javascript1.1",
    "text/javascript1.2",
    "text/javascript1.3",
    "text/javascript1.4",
    "text/javascript1.5",
    "text/jscript",
    "text/livescript",
    "text/x-ecmascript",
    "text/x-javascript",
];

/// The language of a `script` element's contents, from its `type`
/// attribute, or its old `language` attribute, as the standard decides
/// what kind of script it is. Import maps and speculation rules are
/// JSON, and so are data blocks with a JSON type. Other data blocks get
/// no colors.
fn script_language(tag: &Tag, text: &str) -> Option<Language> {
    let ty = match (tag.attr(text, "type"), tag.attr(text, "language")) {
        (Some(""), _) | (None, None | Some("")) => return Some(Language::JavaScript),
        (Some(ty), _) => ty
            .trim_matches(|c: char| c.is_ascii() && is_ws(c as u8))
            .to_string(),
        (None, Some(language)) => format!("text/{language}"),
    }
    .to_ascii_lowercase();
    if ty == "module" || JAVASCRIPT_TYPES.contains(&ty.as_str()) {
        return Some(Language::JavaScript);
    }
    if ty == "importmap" || ty == "speculationrules" {
        return Some(Language::Json);
    }
    let essence = ty.split(';').next().unwrap_or("").trim();
    let json = matches!(essence, "application/json" | "text/json")
        || essence
            .split_once('/')
            .is_some_and(|(_, sub)| sub.ends_with("+json"));
    json.then_some(Language::Json)
}

/// Whether a named character reference has this name, without its `&`.
fn entity(name: &str) -> bool {
    ENTITIES.binary_search(&name).is_ok()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Namespace {
    Html,
    Svg,
    MathMl,
}

/// What kind of integration point an element in foreign content is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Point {
    None,
    /// An HTML integration point, such as SVG's `foreignObject`.
    Html,
    /// A MathML text integration point, such as `mi`.
    MathText,
}

/// An element on the stack of open elements. Its name is the one in the
/// tag, in lower case. The list of active formatting elements finds it by
/// its id.
#[derive(Debug)]
struct Element {
    name: Box<str>,
    ns: Namespace,
    point: Point,
    id: u32,
}

/// An entry in the list of active formatting elements: a marker, or an
/// element with the name and attributes of its tag.
#[derive(Debug)]
enum Entry {
    Marker,
    Element {
        id: u32,
        name: Box<str>,
        attrs: Vec<(String, String)>,
    },
}

impl Entry {
    fn id(&self) -> Option<u32> {
        match self {
            Entry::Marker => None,
            Entry::Element { id, .. } => Some(*id),
        }
    }
}

impl Element {
    fn is(&self, name: &str) -> bool {
        self.ns == Namespace::Html && &*self.name == name
    }

    fn is_any(&self, names: &[&str]) -> bool {
        self.ns == Namespace::Html && names.contains(&&*self.name)
    }

    fn is_special(&self) -> bool {
        match self.ns {
            Namespace::Html => SPECIAL.contains(&&*self.name),
            _ => self.point != Point::None,
        }
    }

    /// Whether the element ends a search for an element in scope.
    fn bounds(&self, scope: Scope) -> bool {
        match (self.ns, scope) {
            (Namespace::Html, Scope::Table) => self.is_any(&["html", "table", "template"]),
            (Namespace::Html, _) => {
                self.is_any(&[
                    "applet", "caption", "html", "table", "td", "th", "marquee", "object",
                    "select", "template",
                ]) || (scope == Scope::ListItem && self.is_any(&["ol", "ul"]))
                    || (scope == Scope::Button && self.is("button"))
            }
            (_, Scope::Table) => false,
            _ => self.point != Point::None,
        }
    }
}

/// The HTML elements in the special category.
const SPECIAL: &[&str] = &[
    "address",
    "applet",
    "area",
    "article",
    "aside",
    "base",
    "basefont",
    "bgsound",
    "blockquote",
    "body",
    "br",
    "button",
    "caption",
    "center",
    "col",
    "colgroup",
    "dd",
    "details",
    "dir",
    "div",
    "dl",
    "dt",
    "embed",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "frame",
    "frameset",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "head",
    "header",
    "hgroup",
    "hr",
    "html",
    "iframe",
    "img",
    "input",
    "keygen",
    "li",
    "link",
    "listing",
    "main",
    "marquee",
    "menu",
    "meta",
    "nav",
    "noembed",
    "noframes",
    "noscript",
    "object",
    "ol",
    "p",
    "param",
    "plaintext",
    "pre",
    "script",
    "search",
    "section",
    "select",
    "source",
    "style",
    "summary",
    "table",
    "tbody",
    "td",
    "template",
    "textarea",
    "tfoot",
    "th",
    "thead",
    "title",
    "tr",
    "track",
    "ul",
    "wbr",
    "xmp",
];

/// The elements that the tree builder closes when it generates implied
/// end tags.
const IMPLIED: &[&str] = &[
    "dd", "dt", "li", "optgroup", "option", "p", "rb", "rp", "rt", "rtc",
];

const HEADINGS: &[&str] = &["h1", "h2", "h3", "h4", "h5", "h6"];

const FORMATTING: &[&str] = &[
    "a", "b", "big", "code", "em", "font", "i", "nobr", "s", "small", "strike", "strong", "tt", "u",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    Default,
    ListItem,
    Button,
    Table,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Mode {
    #[default]
    Initial,
    BeforeHtml,
    BeforeHead,
    InHead,
    AfterHead,
    InBody,
    Text,
    InTable,
    InCaption,
    InColumnGroup,
    InTableBody,
    InRow,
    InCell,
    InTemplate,
    AfterBody,
    InFrameset,
    AfterFrameset,
    AfterAfterBody,
    AfterAfterFrameset,
}

/// The parts of the tree builder that decide when the tokenizer switches
/// states: the stack of open elements, with the namespace of each, the
/// list of active formatting elements and the insertion modes. It builds
/// no tree. It follows the standard's rules for each insertion mode as far
/// as they push and pop elements, except that it reads every document in
/// no-quirks mode, so a `table` start tag always closes a `p`.
#[derive(Debug)]
struct Tree {
    stack: Vec<Element>,
    formatting: Vec<Entry>,
    next_id: u32,
    mode: Mode,
    /// The insertion mode to go back to after the text of an element.
    original: Mode,
    templates: Vec<Mode>,
    frameset_ok: bool,
    /// Whether the head element pointer and the form element pointer are
    /// set.
    head: bool,
    form: bool,
}

impl Default for Tree {
    fn default() -> Self {
        Tree {
            stack: Vec::new(),
            formatting: Vec::new(),
            next_id: 0,
            mode: Mode::Initial,
            original: Mode::Initial,
            templates: Vec::new(),
            frameset_ok: true,
            head: false,
            form: false,
        }
    }
}

impl Tree {
    fn current(&self) -> Option<&Element> {
        self.stack.last()
    }

    fn current_is(&self, name: &str) -> bool {
        self.current().is_some_and(|e| e.is(name))
    }

    fn push(&mut self, name: &str) -> u32 {
        self.next_id += 1;
        self.stack.push(Element {
            name: name.into(),
            ns: Namespace::Html,
            point: Point::None,
            id: self.next_id,
        });
        self.next_id
    }

    fn on_stack(&self, id: u32) -> Option<usize> {
        self.stack.iter().rposition(|e| e.id == id)
    }

    /// Where the entries after the last marker start in the list of active
    /// formatting elements.
    fn last_marker(&self) -> usize {
        self.formatting
            .iter()
            .rposition(|e| matches!(e, Entry::Marker))
            .map_or(0, |k| k + 1)
    }

    /// The last entry after the last marker for an element named `name`.
    fn formatting_element(&self, name: &str) -> Option<usize> {
        let marker = self.last_marker();
        self.formatting[marker..]
            .iter()
            .rposition(|e| matches!(e, Entry::Element { name: n, .. } if &**n == name))
            .map(|k| marker + k)
    }

    /// Push a formatting element onto the stack and the list of active
    /// formatting elements. The list keeps at most three elements with the
    /// same tag after its last marker, which the standard calls the Noah's
    /// Ark clause.
    fn push_formatting(&mut self, tag: &Tag, text: &str) {
        let id = self.push(&tag.name);
        let mut attrs: Vec<(String, String)> = tag
            .attrs
            .iter()
            .map(|(n, r)| (n.clone(), text[r.clone()].to_string()))
            .collect();
        attrs.sort();
        let marker = self.last_marker();
        let same: Vec<usize> = (marker..self.formatting.len())
            .filter(|&k| {
                matches!(&self.formatting[k], Entry::Element { name, attrs: a, .. }
                    if **name == *tag.name && *a == attrs)
            })
            .collect();
        if same.len() >= 3 {
            self.formatting.remove(same[0]);
        }
        self.formatting.push(Entry::Element {
            id,
            name: tag.name.as_str().into(),
            attrs,
        });
    }

    fn insert_marker(&mut self) {
        self.formatting.push(Entry::Marker);
    }

    fn clear_to_marker(&mut self) {
        while let Some(e) = self.formatting.pop() {
            if matches!(e, Entry::Marker) {
                break;
            }
        }
    }

    /// Reconstruct the active formatting elements: open again those after
    /// the last marker that have come off the stack.
    fn reconstruct(&mut self) {
        let open = |tree: &Self, e: &Entry| e.id().is_none_or(|id| tree.on_stack(id).is_some());
        match self.formatting.last() {
            Some(e) if !open(self, e) => {}
            _ => return,
        }
        let mut k = self.formatting.len() - 1;
        while k > 0 && !open(self, &self.formatting[k - 1]) {
            k -= 1;
        }
        for j in k..self.formatting.len() {
            if let Entry::Element { name, .. } = &self.formatting[j] {
                let name = name.clone();
                let new = self.push(&name);
                if let Entry::Element { id, .. } = &mut self.formatting[j] {
                    *id = new;
                }
            }
        }
    }

    fn push_foreign(&mut self, tag: &Tag, text: &str, ns: Namespace) {
        let name = tag.name.as_str();
        let point = match ns {
            Namespace::Svg if matches!(name, "foreignobject" | "desc" | "title") => Point::Html,
            Namespace::MathMl if matches!(name, "mi" | "mo" | "mn" | "ms" | "mtext") => {
                Point::MathText
            }
            Namespace::MathMl
                if name == "annotation-xml"
                    && tag.attr(text, "encoding").is_some_and(|e| {
                        e.eq_ignore_ascii_case("text/html")
                            || e.eq_ignore_ascii_case("application/xhtml+xml")
                    }) =>
            {
                Point::Html
            }
            _ => Point::None,
        };
        self.next_id += 1;
        self.stack.push(Element {
            name: name.into(),
            ns,
            point,
            id: self.next_id,
        });
        if tag.self_closing {
            self.stack.pop();
        }
    }

    fn has(&self, name: &str) -> bool {
        self.stack.iter().any(|e| e.is(name))
    }

    fn in_scope(&self, names: &[&str], scope: Scope) -> bool {
        for e in self.stack.iter().rev() {
            if e.is_any(names) {
                return true;
            }
            if e.bounds(scope) {
                return false;
            }
        }
        false
    }

    /// Pop elements until one of `names` has been popped.
    fn pop_until(&mut self, names: &[&str]) {
        if let Some(k) = self.stack.iter().rposition(|e| e.is_any(names)) {
            self.stack.truncate(k);
        }
    }

    /// Pop elements until the current node is one of `names`.
    fn clear_to(&mut self, names: &[&str]) {
        while self.current().is_some_and(|e| !e.is_any(names)) {
            self.stack.pop();
        }
    }

    fn generate_implied_end_tags(&mut self, except: &str) {
        while self
            .current()
            .is_some_and(|e| e.is_any(IMPLIED) && &*e.name != except)
        {
            self.stack.pop();
        }
    }

    fn close_p(&mut self) {
        if self.in_scope(&["p"], Scope::Button) {
            self.generate_implied_end_tags("p");
            self.pop_until(&["p"]);
        }
    }

    fn text_mode(&mut self, name: &str, switch: Switch) -> Switch {
        self.push(name);
        self.original = self.mode;
        self.mode = Mode::Text;
        switch
    }

    fn cdata_allowed(&self) -> bool {
        self.current().is_some_and(|e| e.ns != Namespace::Html)
    }

    fn doctype(&mut self) {
        if self.mode == Mode::Initial {
            self.mode = Mode::BeforeHtml;
        }
    }

    /// Character tokens, and whether any of them isn't white space.
    fn text(&mut self, solid: bool) {
        if self
            .current()
            .is_some_and(|e| e.ns != Namespace::Html && e.point == Point::None)
        {
            self.frameset_ok &= !solid;
            return;
        }
        loop {
            match self.mode {
                // White space is ignored, or inserted where it is.
                Mode::Initial
                | Mode::BeforeHtml
                | Mode::BeforeHead
                | Mode::InHead
                | Mode::AfterHead
                | Mode::InColumnGroup
                    if !solid =>
                {
                    return;
                }
                Mode::Initial => self.mode = Mode::BeforeHtml,
                Mode::BeforeHtml => {
                    self.push("html");
                    self.mode = Mode::BeforeHead;
                }
                Mode::BeforeHead => {
                    self.push("head");
                    self.head = true;
                    self.mode = Mode::InHead;
                }
                Mode::InHead => {
                    self.stack.pop();
                    self.mode = Mode::AfterHead;
                }
                Mode::AfterHead => {
                    self.push("body");
                    self.mode = Mode::InBody;
                }
                Mode::InColumnGroup if self.current_is("colgroup") => {
                    self.stack.pop();
                    self.mode = Mode::InTable;
                }
                Mode::AfterBody | Mode::AfterAfterBody if solid => self.mode = Mode::InBody,
                Mode::InColumnGroup
                | Mode::Text
                | Mode::InFrameset
                | Mode::AfterFrameset
                | Mode::AfterAfterFrameset => return,
                // The table's own elements take white space as it is, and
                // other text goes to the rules for "in body".
                Mode::InTable | Mode::InTableBody | Mode::InRow
                    if !solid
                        && self.current().is_some_and(|e| {
                            e.is_any(&["table", "tbody", "template", "tfoot", "thead", "tr"])
                        }) =>
                {
                    return;
                }
                _ => {
                    self.reconstruct();
                    self.frameset_ok &= !solid;
                    return;
                }
            }
        }
    }

    /// The tree construction dispatcher, for a start tag.
    fn start(&mut self, tag: &Tag, text: &str) -> Switch {
        let name = tag.name.as_str();
        let foreign = self.current().is_some_and(|e| match (e.ns, e.point) {
            (Namespace::Html, _) | (_, Point::Html) => false,
            (_, Point::MathText) => name == "mglyph" || name == "malignmark",
            _ => !(e.ns == Namespace::MathMl && &*e.name == "annotation-xml" && name == "svg"),
        });
        if !foreign {
            return self.html_start(tag, text);
        }
        let breakout = matches!(
            name,
            "b" | "big"
                | "blockquote"
                | "body"
                | "br"
                | "center"
                | "code"
                | "dd"
                | "div"
                | "dl"
                | "dt"
                | "em"
                | "embed"
                | "h1"
                | "h2"
                | "h3"
                | "h4"
                | "h5"
                | "h6"
                | "head"
                | "hr"
                | "i"
                | "img"
                | "li"
                | "listing"
                | "menu"
                | "meta"
                | "nobr"
                | "ol"
                | "p"
                | "pre"
                | "ruby"
                | "s"
                | "small"
                | "span"
                | "strong"
                | "strike"
                | "sub"
                | "sup"
                | "table"
                | "tt"
                | "u"
                | "ul"
                | "var"
        ) || (name == "font"
            && tag
                .attrs
                .iter()
                .any(|(a, _)| matches!(a.as_str(), "color" | "face" | "size")));
        if breakout {
            self.pop_to_html();
            return self.html_start(tag, text);
        }
        let ns = self.current().map_or(Namespace::Html, |e| e.ns);
        self.push_foreign(tag, text, ns);
        Switch::Data
    }

    /// Pop elements until the current node is an HTML element or an
    /// integration point.
    fn pop_to_html(&mut self) {
        while self
            .current()
            .is_some_and(|e| e.ns != Namespace::Html && e.point == Point::None)
        {
            self.stack.pop();
        }
    }

    /// The tree construction dispatcher, for an end tag.
    fn end(&mut self, name: &str) {
        if self.current().is_none_or(|e| e.ns == Namespace::Html) {
            return self.html_end(name);
        }
        if name == "br" || name == "p" {
            self.pop_to_html();
            return self.html_end(name);
        }
        let mut k = self.stack.len() - 1;
        loop {
            if k == 0 {
                return;
            }
            if &*self.stack[k].name == name {
                self.stack.truncate(k);
                return;
            }
            k -= 1;
            if self.stack[k].ns == Namespace::Html {
                return self.html_end(name);
            }
        }
    }

    /// A start tag in HTML content, by the current insertion mode.
    fn html_start(&mut self, tag: &Tag, text: &str) -> Switch {
        let name = tag.name.as_str();
        match self.mode {
            Mode::Initial => {
                self.mode = Mode::BeforeHtml;
                self.html_start(tag, text)
            }
            Mode::BeforeHtml => {
                self.push("html");
                self.mode = Mode::BeforeHead;
                if name == "html" {
                    return Switch::Data;
                }
                self.html_start(tag, text)
            }
            Mode::BeforeHead => {
                if name == "html" {
                    return Switch::Data;
                }
                self.push("head");
                self.head = true;
                self.mode = Mode::InHead;
                if name == "head" {
                    return Switch::Data;
                }
                self.html_start(tag, text)
            }
            Mode::InHead => self.in_head_start(tag, text),
            Mode::AfterHead => match name {
                "html" | "head" => Switch::Data,
                "body" => {
                    self.push("body");
                    self.frameset_ok = false;
                    self.mode = Mode::InBody;
                    Switch::Data
                }
                "frameset" => {
                    self.push("frameset");
                    self.mode = Mode::InFrameset;
                    Switch::Data
                }
                "base" | "basefont" | "bgsound" | "link" | "meta" | "noframes" | "script"
                | "style" | "template" | "title" => {
                    // The head element goes back on the stack while the
                    // tag is processed, and comes off it after.
                    self.push("head");
                    let at = self.stack.len() - 1;
                    let switch = self.in_head_start(tag, text);
                    if at < self.stack.len() {
                        self.stack.remove(at);
                    }
                    switch
                }
                _ => {
                    self.push("body");
                    self.mode = Mode::InBody;
                    self.html_start(tag, text)
                }
            },
            Mode::InBody => self.in_body_start(tag, text),
            Mode::Text => Switch::Data,
            Mode::InTable => self.in_table_start(tag, text),
            Mode::InCaption => match name {
                "caption" | "col" | "colgroup" | "tbody" | "td" | "tfoot" | "th" | "thead"
                | "tr" => {
                    if !self.in_scope(&["caption"], Scope::Table) {
                        return Switch::Data;
                    }
                    self.pop_until(&["caption"]);
                    self.clear_to_marker();
                    self.mode = Mode::InTable;
                    self.html_start(tag, text)
                }
                _ => self.in_body_start(tag, text),
            },
            Mode::InColumnGroup => match name {
                "html" | "col" => Switch::Data,
                "template" => self.in_head_start(tag, text),
                _ if self.current_is("colgroup") => {
                    self.stack.pop();
                    self.mode = Mode::InTable;
                    self.html_start(tag, text)
                }
                _ => Switch::Data,
            },
            Mode::InTableBody => match name {
                "tr" | "th" | "td" => {
                    self.clear_to(&["tbody", "tfoot", "thead", "template", "html"]);
                    self.push("tr");
                    self.mode = Mode::InRow;
                    if name == "tr" {
                        return Switch::Data;
                    }
                    self.html_start(tag, text)
                }
                "caption" | "col" | "colgroup" | "tbody" | "tfoot" | "thead" => {
                    if !self.in_scope(&["tbody", "thead", "tfoot"], Scope::Table) {
                        return Switch::Data;
                    }
                    self.clear_to(&["tbody", "tfoot", "thead", "template", "html"]);
                    self.stack.pop();
                    self.mode = Mode::InTable;
                    self.html_start(tag, text)
                }
                _ => self.in_table_start(tag, text),
            },
            Mode::InRow => match name {
                "th" | "td" => {
                    self.clear_to(&["tr", "template", "html"]);
                    self.push(name);
                    self.insert_marker();
                    self.mode = Mode::InCell;
                    Switch::Data
                }
                "caption" | "col" | "colgroup" | "tbody" | "tfoot" | "thead" | "tr" => {
                    if !self.in_scope(&["tr"], Scope::Table) {
                        return Switch::Data;
                    }
                    self.clear_to(&["tr", "template", "html"]);
                    self.stack.pop();
                    self.mode = Mode::InTableBody;
                    self.html_start(tag, text)
                }
                _ => self.in_table_start(tag, text),
            },
            Mode::InCell => match name {
                "caption" | "col" | "colgroup" | "tbody" | "td" | "tfoot" | "th" | "thead"
                | "tr" => {
                    if !self.in_scope(&["td", "th"], Scope::Table) {
                        return Switch::Data;
                    }
                    self.close_cell();
                    self.html_start(tag, text)
                }
                _ => self.in_body_start(tag, text),
            },
            Mode::InTemplate => {
                let mode = match name {
                    "base" | "basefont" | "bgsound" | "link" | "meta" | "noframes" | "script"
                    | "style" | "template" | "title" => return self.in_head_start(tag, text),
                    "caption" | "colgroup" | "tbody" | "tfoot" | "thead" => Mode::InTable,
                    "col" => Mode::InColumnGroup,
                    "tr" => Mode::InTableBody,
                    "td" | "th" => Mode::InRow,
                    _ => Mode::InBody,
                };
                self.templates.pop();
                self.templates.push(mode);
                self.mode = mode;
                self.html_start(tag, text)
            }
            Mode::AfterBody | Mode::AfterAfterBody => {
                if name != "html" {
                    self.mode = Mode::InBody;
                }
                self.in_body_start(tag, text)
            }
            Mode::InFrameset => match name {
                "frameset" => {
                    self.push("frameset");
                    Switch::Data
                }
                "noframes" => self.in_head_start(tag, text),
                _ => Switch::Data,
            },
            Mode::AfterFrameset | Mode::AfterAfterFrameset => match name {
                "noframes" => self.in_head_start(tag, text),
                _ => Switch::Data,
            },
        }
    }

    fn in_head_start(&mut self, tag: &Tag, text: &str) -> Switch {
        let name = tag.name.as_str();
        match name {
            "html" | "head" | "base" | "basefont" | "bgsound" | "link" | "meta" => Switch::Data,
            "title" => self.text_mode(name, Switch::Rcdata),
            // The noscript element holds raw text because scripting is
            // on, as it is in browsers.
            "noscript" | "noframes" | "style" => self.text_mode(name, Switch::Rawtext),
            "script" => self.text_mode(name, Switch::ScriptData),
            "template" => {
                self.push(name);
                self.insert_marker();
                self.frameset_ok = false;
                self.mode = Mode::InTemplate;
                self.templates.push(Mode::InTemplate);
                Switch::Data
            }
            _ => {
                if self.current_is("head") {
                    self.stack.pop();
                }
                self.mode = Mode::AfterHead;
                self.html_start(tag, text)
            }
        }
    }

    fn in_body_start(&mut self, tag: &Tag, text: &str) -> Switch {
        let name = tag.name.as_str();
        match name {
            "html" | "base" | "basefont" | "bgsound" | "link" | "meta" | "caption" | "col"
            | "colgroup" | "frame" | "head" | "tbody" | "td" | "tfoot" | "th" | "thead" | "tr"
            | "param" | "source" | "track" => {}
            "noframes" | "script" | "style" | "template" | "title" => {
                return self.in_head_start(tag, text);
            }
            "body" => self.frameset_ok = false,
            "frameset" => {
                if self.frameset_ok && self.stack.get(1).is_some_and(|e| e.is("body")) {
                    self.stack.truncate(1);
                    self.push(name);
                    self.mode = Mode::InFrameset;
                }
            }
            "address" | "article" | "aside" | "blockquote" | "center" | "details" | "dialog"
            | "dir" | "div" | "dl" | "fieldset" | "figcaption" | "figure" | "footer" | "header"
            | "hgroup" | "main" | "menu" | "nav" | "ol" | "p" | "search" | "section"
            | "summary" | "ul" => {
                self.close_p();
                self.push(name);
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.close_p();
                if self.current().is_some_and(|e| e.is_any(HEADINGS)) {
                    self.stack.pop();
                }
                self.push(name);
            }
            "pre" | "listing" => {
                self.close_p();
                self.push(name);
                self.frameset_ok = false;
            }
            "form" => {
                let template = self.has("template");
                if !self.form || template {
                    self.close_p();
                    self.push(name);
                    self.form |= !template;
                }
            }
            "li" | "dd" | "dt" => {
                self.frameset_ok = false;
                let closes: &[&str] = if name == "li" { &["li"] } else { &["dd", "dt"] };
                for k in (0..self.stack.len()).rev() {
                    let e = &self.stack[k];
                    if e.is_any(closes) {
                        self.stack.truncate(k);
                        break;
                    }
                    if e.is_special() && !e.is_any(&["address", "div", "p"]) {
                        break;
                    }
                }
                self.close_p();
                self.push(name);
            }
            "plaintext" => {
                self.close_p();
                self.push(name);
                return Switch::Plaintext;
            }
            "button" => {
                if self.in_scope(&["button"], Scope::Default) {
                    self.generate_implied_end_tags("");
                    self.pop_until(&["button"]);
                }
                self.reconstruct();
                self.push(name);
                self.frameset_ok = false;
            }
            "a" => {
                // An `a` element after the last marker goes, even if the
                // adoption agency algorithm leaves it.
                if let Some(k) = self.formatting_element(name)
                    && let Some(id) = self.formatting[k].id()
                {
                    self.adoption_agency(name);
                    self.formatting.retain(|e| e.id() != Some(id));
                    if let Some(k) = self.on_stack(id) {
                        self.stack.remove(k);
                    }
                }
                self.reconstruct();
                self.push_formatting(tag, text);
            }
            "nobr" => {
                self.reconstruct();
                if self.in_scope(&[name], Scope::Default) {
                    self.adoption_agency(name);
                    self.reconstruct();
                }
                self.push_formatting(tag, text);
            }
            "b" | "big" | "code" | "em" | "font" | "i" | "s" | "small" | "strike" | "strong"
            | "tt" | "u" => {
                self.reconstruct();
                self.push_formatting(tag, text);
            }
            "applet" | "marquee" | "object" => {
                self.reconstruct();
                self.push(name);
                self.insert_marker();
                self.frameset_ok = false;
            }
            "table" => {
                self.close_p();
                self.push(name);
                self.frameset_ok = false;
                self.mode = Mode::InTable;
            }
            "area" | "br" | "embed" | "img" | "keygen" | "wbr" | "image" => {
                self.reconstruct();
                self.frameset_ok = false;
            }
            "input" => {
                if self.in_scope(&["select"], Scope::Default) {
                    self.pop_until(&["select"]);
                }
                self.reconstruct();
                if !tag
                    .attr(text, "type")
                    .is_some_and(|t| t.eq_ignore_ascii_case("hidden"))
                {
                    self.frameset_ok = false;
                }
            }
            "hr" => {
                self.close_p();
                if self.in_scope(&["select"], Scope::Default) {
                    self.generate_implied_end_tags("");
                }
                self.frameset_ok = false;
            }
            "textarea" => {
                self.frameset_ok = false;
                return self.text_mode(name, Switch::Rcdata);
            }
            "xmp" => {
                self.close_p();
                self.reconstruct();
                self.frameset_ok = false;
                return self.text_mode(name, Switch::Rawtext);
            }
            "iframe" => {
                self.frameset_ok = false;
                return self.text_mode(name, Switch::Rawtext);
            }
            "noembed" | "noscript" => return self.text_mode(name, Switch::Rawtext),
            "select" => {
                if self.in_scope(&["select"], Scope::Default) {
                    self.pop_until(&["select"]);
                } else {
                    self.reconstruct();
                    self.push(name);
                    self.frameset_ok = false;
                }
            }
            "option" | "optgroup" => {
                if self.in_scope(&["select"], Scope::Default) {
                    let except = if name == "option" { "optgroup" } else { "" };
                    self.generate_implied_end_tags(except);
                } else if self.current_is("option") {
                    self.stack.pop();
                }
                self.reconstruct();
                self.push(name);
            }
            "rb" | "rtc" | "rp" | "rt" => {
                if self.in_scope(&["ruby"], Scope::Default) {
                    let except = if matches!(name, "rp" | "rt") {
                        "rtc"
                    } else {
                        ""
                    };
                    self.generate_implied_end_tags(except);
                }
                self.push(name);
            }
            "math" => {
                self.reconstruct();
                self.push_foreign(tag, text, Namespace::MathMl);
            }
            "svg" => {
                self.reconstruct();
                self.push_foreign(tag, text, Namespace::Svg);
            }
            _ => {
                self.reconstruct();
                self.push(name);
            }
        }
        Switch::Data
    }

    fn in_table_start(&mut self, tag: &Tag, text: &str) -> Switch {
        let name = tag.name.as_str();
        let table = ["table", "template", "html"];
        match name {
            "caption" | "colgroup" | "tbody" | "tfoot" | "thead" => {
                self.clear_to(&table);
                self.push(name);
                if name == "caption" {
                    self.insert_marker();
                }
                self.mode = match name {
                    "caption" => Mode::InCaption,
                    "colgroup" => Mode::InColumnGroup,
                    _ => Mode::InTableBody,
                };
                Switch::Data
            }
            "col" | "td" | "th" | "tr" => {
                self.clear_to(&table);
                if name == "col" {
                    self.push("colgroup");
                    self.mode = Mode::InColumnGroup;
                } else {
                    self.push("tbody");
                    self.mode = Mode::InTableBody;
                }
                self.html_start(tag, text)
            }
            "table" => {
                if !self.in_scope(&["table"], Scope::Table) {
                    return Switch::Data;
                }
                self.pop_until(&["table"]);
                self.reset_mode();
                self.html_start(tag, text)
            }
            "style" | "script" | "template" => self.in_head_start(tag, text),
            "input"
                if tag
                    .attr(text, "type")
                    .is_some_and(|t| t.eq_ignore_ascii_case("hidden")) =>
            {
                Switch::Data
            }
            "form" => {
                self.form |= !self.has("template");
                Switch::Data
            }
            // Anything else goes to the rules for "in body", with foster
            // parenting, which puts the element somewhere else in the
            // tree, but on the stack as usual.
            _ => self.in_body_start(tag, text),
        }
    }

    fn close_cell(&mut self) {
        self.generate_implied_end_tags("");
        self.pop_until(&["td", "th"]);
        self.clear_to_marker();
        self.mode = Mode::InRow;
    }

    fn reset_mode(&mut self) {
        for (k, e) in self.stack.iter().enumerate().rev() {
            let last = k == 0;
            if e.ns != Namespace::Html {
                continue;
            }
            self.mode = match &*e.name {
                "td" | "th" if !last => Mode::InCell,
                "tr" => Mode::InRow,
                "tbody" | "thead" | "tfoot" => Mode::InTableBody,
                "caption" => Mode::InCaption,
                "colgroup" => Mode::InColumnGroup,
                "table" => Mode::InTable,
                "template" => *self.templates.last().unwrap_or(&Mode::InTemplate),
                "head" if !last => Mode::InHead,
                "body" => Mode::InBody,
                "frameset" => Mode::InFrameset,
                "html" if self.head => Mode::AfterHead,
                "html" => Mode::BeforeHead,
                _ => continue,
            };
            return;
        }
        self.mode = Mode::InBody;
    }

    /// An end tag in HTML content, by the current insertion mode.
    fn html_end(&mut self, name: &str) {
        match self.mode {
            Mode::Initial => {
                self.mode = Mode::BeforeHtml;
                self.html_end(name);
            }
            Mode::BeforeHtml => {
                if matches!(name, "head" | "body" | "html" | "br") {
                    self.push("html");
                    self.mode = Mode::BeforeHead;
                    self.html_end(name);
                }
            }
            Mode::BeforeHead => {
                if matches!(name, "head" | "body" | "html" | "br") {
                    self.push("head");
                    self.head = true;
                    self.mode = Mode::InHead;
                    self.html_end(name);
                }
            }
            Mode::InHead => match name {
                "head" | "body" | "html" | "br" => {
                    if self.current_is("head") {
                        self.stack.pop();
                    }
                    self.mode = Mode::AfterHead;
                    if name != "head" {
                        self.html_end(name);
                    }
                }
                "template" => self.template_end(),
                _ => {}
            },
            Mode::AfterHead => match name {
                "template" => self.template_end(),
                "body" | "html" | "br" => {
                    self.push("body");
                    self.mode = Mode::InBody;
                    self.html_end(name);
                }
                _ => {}
            },
            Mode::InBody => self.in_body_end(name),
            Mode::Text => {
                self.stack.pop();
                self.mode = self.original;
            }
            Mode::InTable => self.in_table_end(name),
            Mode::InCaption => match name {
                "caption" | "table" => {
                    if self.in_scope(&["caption"], Scope::Table) {
                        self.generate_implied_end_tags("");
                        self.pop_until(&["caption"]);
                        self.clear_to_marker();
                        self.mode = Mode::InTable;
                        if name == "table" {
                            self.html_end(name);
                        }
                    }
                }
                "body" | "col" | "colgroup" | "html" | "tbody" | "td" | "tfoot" | "th"
                | "thead" | "tr" => {}
                _ => self.in_body_end(name),
            },
            Mode::InColumnGroup => match name {
                "col" => {}
                "template" => self.template_end(),
                _ if self.current_is("colgroup") => {
                    self.stack.pop();
                    self.mode = Mode::InTable;
                    if name != "colgroup" {
                        self.html_end(name);
                    }
                }
                _ => {}
            },
            Mode::InTableBody => match name {
                "tbody" | "tfoot" | "thead" | "table" => {
                    let names: &[&str] = if name == "table" {
                        &["tbody", "thead", "tfoot"]
                    } else {
                        &[name]
                    };
                    if self.in_scope(names, Scope::Table) {
                        self.clear_to(&["tbody", "tfoot", "thead", "template", "html"]);
                        self.stack.pop();
                        self.mode = Mode::InTable;
                        if name == "table" {
                            self.html_end(name);
                        }
                    }
                }
                "body" | "caption" | "col" | "colgroup" | "html" | "td" | "th" | "tr" => {}
                _ => self.in_table_end(name),
            },
            Mode::InRow => match name {
                "tr" | "table" | "tbody" | "tfoot" | "thead" => {
                    let section = matches!(name, "tbody" | "tfoot" | "thead");
                    if (section && !self.in_scope(&[name], Scope::Table))
                        || !self.in_scope(&["tr"], Scope::Table)
                    {
                        return;
                    }
                    self.clear_to(&["tr", "template", "html"]);
                    self.stack.pop();
                    self.mode = Mode::InTableBody;
                    if name != "tr" {
                        self.html_end(name);
                    }
                }
                "body" | "caption" | "col" | "colgroup" | "html" | "td" | "th" => {}
                _ => self.in_table_end(name),
            },
            Mode::InCell => match name {
                "td" | "th" => {
                    if self.in_scope(&[name], Scope::Table) {
                        self.generate_implied_end_tags("");
                        self.pop_until(&[name]);
                        self.clear_to_marker();
                        self.mode = Mode::InRow;
                    }
                }
                "body" | "caption" | "col" | "colgroup" | "html" => {}
                "table" | "tbody" | "tfoot" | "thead" | "tr" => {
                    if self.in_scope(&[name], Scope::Table) {
                        self.close_cell();
                        self.html_end(name);
                    }
                }
                _ => self.in_body_end(name),
            },
            Mode::InTemplate => {
                if name == "template" {
                    self.template_end();
                }
            }
            Mode::AfterBody => {
                if name == "html" {
                    self.mode = Mode::AfterAfterBody;
                } else {
                    self.mode = Mode::InBody;
                    self.in_body_end(name);
                }
            }
            Mode::InFrameset => {
                if name == "frameset" && !self.current_is("html") {
                    self.stack.pop();
                    if !self.current_is("frameset") {
                        self.mode = Mode::AfterFrameset;
                    }
                }
            }
            Mode::AfterFrameset => {
                if name == "html" {
                    self.mode = Mode::AfterAfterFrameset;
                }
            }
            Mode::AfterAfterBody => {
                self.mode = Mode::InBody;
                self.in_body_end(name);
            }
            Mode::AfterAfterFrameset => {}
        }
    }

    fn template_end(&mut self) {
        if !self.has("template") {
            return;
        }
        self.pop_until(&["template"]);
        self.clear_to_marker();
        self.templates.pop();
        self.reset_mode();
    }

    fn in_body_end(&mut self, name: &str) {
        match name {
            "template" => self.template_end(),
            "body" | "html" => {
                if self.in_scope(&["body"], Scope::Default) {
                    self.mode = Mode::AfterBody;
                    if name == "html" {
                        self.html_end(name);
                    }
                }
            }
            "address" | "article" | "aside" | "blockquote" | "button" | "center" | "details"
            | "dialog" | "dir" | "div" | "dl" | "fieldset" | "figcaption" | "figure" | "footer"
            | "header" | "hgroup" | "listing" | "main" | "menu" | "nav" | "ol" | "pre"
            | "search" | "section" | "select" | "summary" | "ul" => {
                if self.in_scope(&[name], Scope::Default) {
                    self.pop_until(&[name]);
                }
            }
            "applet" | "marquee" | "object" => {
                if self.in_scope(&[name], Scope::Default) {
                    self.pop_until(&[name]);
                    self.clear_to_marker();
                }
            }
            "form" => {
                if self.has("template") {
                    if self.in_scope(&["form"], Scope::Default) {
                        self.pop_until(&["form"]);
                    }
                } else if std::mem::take(&mut self.form)
                    && self.in_scope(&["form"], Scope::Default)
                    && let Some(k) = self.stack.iter().rposition(|e| e.is("form"))
                {
                    // The form element comes off the stack, but the
                    // elements after it stay.
                    self.stack.remove(k);
                }
            }
            "p" => self.close_p(),
            "li" => {
                if self.in_scope(&["li"], Scope::ListItem) {
                    self.pop_until(&["li"]);
                }
            }
            "dd" | "dt" => {
                if self.in_scope(&[name], Scope::Default) {
                    self.pop_until(&[name]);
                }
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                if self.in_scope(HEADINGS, Scope::Default) {
                    self.pop_until(HEADINGS);
                }
            }
            _ if FORMATTING.contains(&name) => self.adoption_agency(name),
            "br" => {
                self.reconstruct();
                self.frameset_ok = false;
            }
            _ => self.any_other_end(name),
        }
    }

    fn any_other_end(&mut self, name: &str) {
        for k in (0..self.stack.len()).rev() {
            let e = &self.stack[k];
            if e.is(name) {
                self.stack.truncate(k);
                return;
            }
            if e.is_special() {
                return;
            }
        }
    }

    /// The adoption agency algorithm, as far as it changes the stack of
    /// open elements and the list of active formatting elements.
    fn adoption_agency(&mut self, subject: &str) {
        let afe = |tree: &Self, id: u32| tree.formatting.iter().position(|e| e.id() == Some(id));
        if let Some(e) = self.current()
            && e.is(subject)
            && afe(self, e.id).is_none()
        {
            self.stack.pop();
            return;
        }
        for _ in 0..8 {
            let Some(mut fi) = self.formatting_element(subject) else {
                return self.any_other_end(subject);
            };
            let Entry::Element { id: fid, .. } = self.formatting[fi] else {
                return;
            };
            let Some(fk) = self.on_stack(fid) else {
                self.formatting.remove(fi);
                return;
            };
            if !self.in_scope_id(fid) {
                return;
            }
            let Some(mut block) = (fk + 1..self.stack.len()).find(|&j| self.stack[j].is_special())
            else {
                self.stack.truncate(fk);
                self.formatting.remove(fi);
                return;
            };
            // Where the new formatting element goes in the list, as an
            // index before which it's inserted while the old one is still
            // there.
            let mut bookmark = fi;
            let mut moved = false;
            let mut node = block;
            let mut inner = 0;
            loop {
                inner += 1;
                node -= 1;
                if node == fk {
                    break;
                }
                let mut entry = afe(self, self.stack[node].id);
                if inner > 3
                    && let Some(k) = entry.take()
                {
                    self.formatting.remove(k);
                    fi -= usize::from(k < fi);
                    bookmark -= usize::from(k < bookmark);
                }
                let Some(k) = entry else {
                    self.stack.remove(node);
                    block -= 1;
                    continue;
                };
                self.next_id += 1;
                self.stack[node].id = self.next_id;
                if let Entry::Element { id, .. } = &mut self.formatting[k] {
                    *id = self.next_id;
                }
                if !moved {
                    bookmark = k + 1;
                    moved = true;
                }
            }
            self.next_id += 1;
            let Entry::Element { name, attrs, .. } = self.formatting.remove(fi) else {
                return;
            };
            bookmark -= usize::from(fi < bookmark);
            self.stack.remove(fk);
            block -= 1;
            self.stack.insert(
                block + 1,
                Element {
                    name: name.clone(),
                    ns: Namespace::Html,
                    point: Point::None,
                    id: self.next_id,
                },
            );
            self.formatting.insert(
                bookmark,
                Entry::Element {
                    id: self.next_id,
                    name,
                    attrs,
                },
            );
        }
    }

    /// Whether the element with this id is in scope.
    fn in_scope_id(&self, id: u32) -> bool {
        for e in self.stack.iter().rev() {
            if e.id == id {
                return true;
            }
            if e.bounds(Scope::Default) {
                return false;
            }
        }
        false
    }

    fn in_table_end(&mut self, name: &str) {
        match name {
            "table" => {
                if self.in_scope(&["table"], Scope::Table) {
                    self.pop_until(&["table"]);
                    self.reset_mode();
                }
            }
            "body" | "caption" | "col" | "colgroup" | "html" | "tbody" | "td" | "tfoot" | "th"
            | "thead" | "tr" => {}
            "template" => self.template_end(),
            _ => self.in_body_end(name),
        }
    }
}

/// The names of the named character references, from the table in the
/// standard, without their `&`. Those without a `;` are the legacy
/// ones that also match without it. They're sorted, so that `entity`
/// can look them up by binary search.
#[rustfmt::skip]
const ENTITIES: &[&str] = &[
    "AElig", "AElig;", "AMP", "AMP;", "Aacute", "Aacute;", "Abreve;", "Acirc", "Acirc;", "Acy;",
    "Afr;", "Agrave", "Agrave;", "Alpha;", "Amacr;", "And;", "Aogon;", "Aopf;", "ApplyFunction;",
    "Aring", "Aring;", "Ascr;", "Assign;", "Atilde", "Atilde;", "Auml", "Auml;", "Backslash;",
    "Barv;", "Barwed;", "Bcy;", "Because;", "Bernoullis;", "Beta;", "Bfr;", "Bopf;", "Breve;",
    "Bscr;", "Bumpeq;", "CHcy;", "COPY", "COPY;", "Cacute;", "Cap;", "CapitalDifferentialD;",
    "Cayleys;", "Ccaron;", "Ccedil", "Ccedil;", "Ccirc;", "Cconint;", "Cdot;", "Cedilla;",
    "CenterDot;", "Cfr;", "Chi;", "CircleDot;", "CircleMinus;", "CirclePlus;", "CircleTimes;",
    "ClockwiseContourIntegral;", "CloseCurlyDoubleQuote;", "CloseCurlyQuote;", "Colon;", "Colone;",
    "Congruent;", "Conint;", "ContourIntegral;", "Copf;", "Coproduct;",
    "CounterClockwiseContourIntegral;", "Cross;", "Cscr;", "Cup;", "CupCap;", "DD;", "DDotrahd;",
    "DJcy;", "DScy;", "DZcy;", "Dagger;", "Darr;", "Dashv;", "Dcaron;", "Dcy;", "Del;", "Delta;",
    "Dfr;", "DiacriticalAcute;", "DiacriticalDot;", "DiacriticalDoubleAcute;", "DiacriticalGrave;",
    "DiacriticalTilde;", "Diamond;", "DifferentialD;", "Dopf;", "Dot;", "DotDot;", "DotEqual;",
    "DoubleContourIntegral;", "DoubleDot;", "DoubleDownArrow;", "DoubleLeftArrow;",
    "DoubleLeftRightArrow;", "DoubleLeftTee;", "DoubleLongLeftArrow;", "DoubleLongLeftRightArrow;",
    "DoubleLongRightArrow;", "DoubleRightArrow;", "DoubleRightTee;", "DoubleUpArrow;",
    "DoubleUpDownArrow;", "DoubleVerticalBar;", "DownArrow;", "DownArrowBar;", "DownArrowUpArrow;",
    "DownBreve;", "DownLeftRightVector;", "DownLeftTeeVector;", "DownLeftVector;",
    "DownLeftVectorBar;", "DownRightTeeVector;", "DownRightVector;", "DownRightVectorBar;",
    "DownTee;", "DownTeeArrow;", "Downarrow;", "Dscr;", "Dstrok;", "ENG;", "ETH", "ETH;", "Eacute",
    "Eacute;", "Ecaron;", "Ecirc", "Ecirc;", "Ecy;", "Edot;", "Efr;", "Egrave", "Egrave;",
    "Element;", "Emacr;", "EmptySmallSquare;", "EmptyVerySmallSquare;", "Eogon;", "Eopf;",
    "Epsilon;", "Equal;", "EqualTilde;", "Equilibrium;", "Escr;", "Esim;", "Eta;", "Euml", "Euml;",
    "Exists;", "ExponentialE;", "Fcy;", "Ffr;", "FilledSmallSquare;", "FilledVerySmallSquare;",
    "Fopf;", "ForAll;", "Fouriertrf;", "Fscr;", "GJcy;", "GT", "GT;", "Gamma;", "Gammad;",
    "Gbreve;", "Gcedil;", "Gcirc;", "Gcy;", "Gdot;", "Gfr;", "Gg;", "Gopf;", "GreaterEqual;",
    "GreaterEqualLess;", "GreaterFullEqual;", "GreaterGreater;", "GreaterLess;",
    "GreaterSlantEqual;", "GreaterTilde;", "Gscr;", "Gt;", "HARDcy;", "Hacek;", "Hat;", "Hcirc;",
    "Hfr;", "HilbertSpace;", "Hopf;", "HorizontalLine;", "Hscr;", "Hstrok;", "HumpDownHump;",
    "HumpEqual;", "IEcy;", "IJlig;", "IOcy;", "Iacute", "Iacute;", "Icirc", "Icirc;", "Icy;",
    "Idot;", "Ifr;", "Igrave", "Igrave;", "Im;", "Imacr;", "ImaginaryI;", "Implies;", "Int;",
    "Integral;", "Intersection;", "InvisibleComma;", "InvisibleTimes;", "Iogon;", "Iopf;", "Iota;",
    "Iscr;", "Itilde;", "Iukcy;", "Iuml", "Iuml;", "Jcirc;", "Jcy;", "Jfr;", "Jopf;", "Jscr;",
    "Jsercy;", "Jukcy;", "KHcy;", "KJcy;", "Kappa;", "Kcedil;", "Kcy;", "Kfr;", "Kopf;", "Kscr;",
    "LJcy;", "LT", "LT;", "Lacute;", "Lambda;", "Lang;", "Laplacetrf;", "Larr;", "Lcaron;",
    "Lcedil;", "Lcy;", "LeftAngleBracket;", "LeftArrow;", "LeftArrowBar;", "LeftArrowRightArrow;",
    "LeftCeiling;", "LeftDoubleBracket;", "LeftDownTeeVector;", "LeftDownVector;",
    "LeftDownVectorBar;", "LeftFloor;", "LeftRightArrow;", "LeftRightVector;", "LeftTee;",
    "LeftTeeArrow;", "LeftTeeVector;", "LeftTriangle;", "LeftTriangleBar;", "LeftTriangleEqual;",
    "LeftUpDownVector;", "LeftUpTeeVector;", "LeftUpVector;", "LeftUpVectorBar;", "LeftVector;",
    "LeftVectorBar;", "Leftarrow;", "Leftrightarrow;", "LessEqualGreater;", "LessFullEqual;",
    "LessGreater;", "LessLess;", "LessSlantEqual;", "LessTilde;", "Lfr;", "Ll;", "Lleftarrow;",
    "Lmidot;", "LongLeftArrow;", "LongLeftRightArrow;", "LongRightArrow;", "Longleftarrow;",
    "Longleftrightarrow;", "Longrightarrow;", "Lopf;", "LowerLeftArrow;", "LowerRightArrow;",
    "Lscr;", "Lsh;", "Lstrok;", "Lt;", "Map;", "Mcy;", "MediumSpace;", "Mellintrf;", "Mfr;",
    "MinusPlus;", "Mopf;", "Mscr;", "Mu;", "NJcy;", "Nacute;", "Ncaron;", "Ncedil;", "Ncy;",
    "NegativeMediumSpace;", "NegativeThickSpace;", "NegativeThinSpace;", "NegativeVeryThinSpace;",
    "NestedGreaterGreater;", "NestedLessLess;", "NewLine;", "Nfr;", "NoBreak;",
    "NonBreakingSpace;", "Nopf;", "Not;", "NotCongruent;", "NotCupCap;", "NotDoubleVerticalBar;",
    "NotElement;", "NotEqual;", "NotEqualTilde;", "NotExists;", "NotGreater;", "NotGreaterEqual;",
    "NotGreaterFullEqual;", "NotGreaterGreater;", "NotGreaterLess;", "NotGreaterSlantEqual;",
    "NotGreaterTilde;", "NotHumpDownHump;", "NotHumpEqual;", "NotLeftTriangle;",
    "NotLeftTriangleBar;", "NotLeftTriangleEqual;", "NotLess;", "NotLessEqual;", "NotLessGreater;",
    "NotLessLess;", "NotLessSlantEqual;", "NotLessTilde;", "NotNestedGreaterGreater;",
    "NotNestedLessLess;", "NotPrecedes;", "NotPrecedesEqual;", "NotPrecedesSlantEqual;",
    "NotReverseElement;", "NotRightTriangle;", "NotRightTriangleBar;", "NotRightTriangleEqual;",
    "NotSquareSubset;", "NotSquareSubsetEqual;", "NotSquareSuperset;", "NotSquareSupersetEqual;",
    "NotSubset;", "NotSubsetEqual;", "NotSucceeds;", "NotSucceedsEqual;", "NotSucceedsSlantEqual;",
    "NotSucceedsTilde;", "NotSuperset;", "NotSupersetEqual;", "NotTilde;", "NotTildeEqual;",
    "NotTildeFullEqual;", "NotTildeTilde;", "NotVerticalBar;", "Nscr;", "Ntilde", "Ntilde;", "Nu;",
    "OElig;", "Oacute", "Oacute;", "Ocirc", "Ocirc;", "Ocy;", "Odblac;", "Ofr;", "Ograve",
    "Ograve;", "Omacr;", "Omega;", "Omicron;", "Oopf;", "OpenCurlyDoubleQuote;", "OpenCurlyQuote;",
    "Or;", "Oscr;", "Oslash", "Oslash;", "Otilde", "Otilde;", "Otimes;", "Ouml", "Ouml;",
    "OverBar;", "OverBrace;", "OverBracket;", "OverParenthesis;", "PartialD;", "Pcy;", "Pfr;",
    "Phi;", "Pi;", "PlusMinus;", "Poincareplane;", "Popf;", "Pr;", "Precedes;", "PrecedesEqual;",
    "PrecedesSlantEqual;", "PrecedesTilde;", "Prime;", "Product;", "Proportion;", "Proportional;",
    "Pscr;", "Psi;", "QUOT", "QUOT;", "Qfr;", "Qopf;", "Qscr;", "RBarr;", "REG", "REG;", "Racute;",
    "Rang;", "Rarr;", "Rarrtl;", "Rcaron;", "Rcedil;", "Rcy;", "Re;", "ReverseElement;",
    "ReverseEquilibrium;", "ReverseUpEquilibrium;", "Rfr;", "Rho;", "RightAngleBracket;",
    "RightArrow;", "RightArrowBar;", "RightArrowLeftArrow;", "RightCeiling;",
    "RightDoubleBracket;", "RightDownTeeVector;", "RightDownVector;", "RightDownVectorBar;",
    "RightFloor;", "RightTee;", "RightTeeArrow;", "RightTeeVector;", "RightTriangle;",
    "RightTriangleBar;", "RightTriangleEqual;", "RightUpDownVector;", "RightUpTeeVector;",
    "RightUpVector;", "RightUpVectorBar;", "RightVector;", "RightVectorBar;", "Rightarrow;",
    "Ropf;", "RoundImplies;", "Rrightarrow;", "Rscr;", "Rsh;", "RuleDelayed;", "SHCHcy;", "SHcy;",
    "SOFTcy;", "Sacute;", "Sc;", "Scaron;", "Scedil;", "Scirc;", "Scy;", "Sfr;", "ShortDownArrow;",
    "ShortLeftArrow;", "ShortRightArrow;", "ShortUpArrow;", "Sigma;", "SmallCircle;", "Sopf;",
    "Sqrt;", "Square;", "SquareIntersection;", "SquareSubset;", "SquareSubsetEqual;",
    "SquareSuperset;", "SquareSupersetEqual;", "SquareUnion;", "Sscr;", "Star;", "Sub;", "Subset;",
    "SubsetEqual;", "Succeeds;", "SucceedsEqual;", "SucceedsSlantEqual;", "SucceedsTilde;",
    "SuchThat;", "Sum;", "Sup;", "Superset;", "SupersetEqual;", "Supset;", "THORN", "THORN;",
    "TRADE;", "TSHcy;", "TScy;", "Tab;", "Tau;", "Tcaron;", "Tcedil;", "Tcy;", "Tfr;",
    "Therefore;", "Theta;", "ThickSpace;", "ThinSpace;", "Tilde;", "TildeEqual;",
    "TildeFullEqual;", "TildeTilde;", "Topf;", "TripleDot;", "Tscr;", "Tstrok;", "Uacute",
    "Uacute;", "Uarr;", "Uarrocir;", "Ubrcy;", "Ubreve;", "Ucirc", "Ucirc;", "Ucy;", "Udblac;",
    "Ufr;", "Ugrave", "Ugrave;", "Umacr;", "UnderBar;", "UnderBrace;", "UnderBracket;",
    "UnderParenthesis;", "Union;", "UnionPlus;", "Uogon;", "Uopf;", "UpArrow;", "UpArrowBar;",
    "UpArrowDownArrow;", "UpDownArrow;", "UpEquilibrium;", "UpTee;", "UpTeeArrow;", "Uparrow;",
    "Updownarrow;", "UpperLeftArrow;", "UpperRightArrow;", "Upsi;", "Upsilon;", "Uring;", "Uscr;",
    "Utilde;", "Uuml", "Uuml;", "VDash;", "Vbar;", "Vcy;", "Vdash;", "Vdashl;", "Vee;", "Verbar;",
    "Vert;", "VerticalBar;", "VerticalLine;", "VerticalSeparator;", "VerticalTilde;",
    "VeryThinSpace;", "Vfr;", "Vopf;", "Vscr;", "Vvdash;", "Wcirc;", "Wedge;", "Wfr;", "Wopf;",
    "Wscr;", "Xfr;", "Xi;", "Xopf;", "Xscr;", "YAcy;", "YIcy;", "YUcy;", "Yacute", "Yacute;",
    "Ycirc;", "Ycy;", "Yfr;", "Yopf;", "Yscr;", "Yuml;", "ZHcy;", "Zacute;", "Zcaron;", "Zcy;",
    "Zdot;", "ZeroWidthSpace;", "Zeta;", "Zfr;", "Zopf;", "Zscr;", "aacute", "aacute;", "abreve;",
    "ac;", "acE;", "acd;", "acirc", "acirc;", "acute", "acute;", "acy;", "aelig", "aelig;", "af;",
    "afr;", "agrave", "agrave;", "alefsym;", "aleph;", "alpha;", "amacr;", "amalg;", "amp", "amp;",
    "and;", "andand;", "andd;", "andslope;", "andv;", "ang;", "ange;", "angle;", "angmsd;",
    "angmsdaa;", "angmsdab;", "angmsdac;", "angmsdad;", "angmsdae;", "angmsdaf;", "angmsdag;",
    "angmsdah;", "angrt;", "angrtvb;", "angrtvbd;", "angsph;", "angst;", "angzarr;", "aogon;",
    "aopf;", "ap;", "apE;", "apacir;", "ape;", "apid;", "apos;", "approx;", "approxeq;", "aring",
    "aring;", "ascr;", "ast;", "asymp;", "asympeq;", "atilde", "atilde;", "auml", "auml;",
    "awconint;", "awint;", "bNot;", "backcong;", "backepsilon;", "backprime;", "backsim;",
    "backsimeq;", "barvee;", "barwed;", "barwedge;", "bbrk;", "bbrktbrk;", "bcong;", "bcy;",
    "bdquo;", "becaus;", "because;", "bemptyv;", "bepsi;", "bernou;", "beta;", "beth;", "between;",
    "bfr;", "bigcap;", "bigcirc;", "bigcup;", "bigodot;", "bigoplus;", "bigotimes;", "bigsqcup;",
    "bigstar;", "bigtriangledown;", "bigtriangleup;", "biguplus;", "bigvee;", "bigwedge;",
    "bkarow;", "blacklozenge;", "blacksquare;", "blacktriangle;", "blacktriangledown;",
    "blacktriangleleft;", "blacktriangleright;", "blank;", "blk12;", "blk14;", "blk34;", "block;",
    "bne;", "bnequiv;", "bnot;", "bopf;", "bot;", "bottom;", "bowtie;", "boxDL;", "boxDR;",
    "boxDl;", "boxDr;", "boxH;", "boxHD;", "boxHU;", "boxHd;", "boxHu;", "boxUL;", "boxUR;",
    "boxUl;", "boxUr;", "boxV;", "boxVH;", "boxVL;", "boxVR;", "boxVh;", "boxVl;", "boxVr;",
    "boxbox;", "boxdL;", "boxdR;", "boxdl;", "boxdr;", "boxh;", "boxhD;", "boxhU;", "boxhd;",
    "boxhu;", "boxminus;", "boxplus;", "boxtimes;", "boxuL;", "boxuR;", "boxul;", "boxur;",
    "boxv;", "boxvH;", "boxvL;", "boxvR;", "boxvh;", "boxvl;", "boxvr;", "bprime;", "breve;",
    "brvbar", "brvbar;", "bscr;", "bsemi;", "bsim;", "bsime;", "bsol;", "bsolb;", "bsolhsub;",
    "bull;", "bullet;", "bump;", "bumpE;", "bumpe;", "bumpeq;", "cacute;", "cap;", "capand;",
    "capbrcup;", "capcap;", "capcup;", "capdot;", "caps;", "caret;", "caron;", "ccaps;", "ccaron;",
    "ccedil", "ccedil;", "ccirc;", "ccups;", "ccupssm;", "cdot;", "cedil", "cedil;", "cemptyv;",
    "cent", "cent;", "centerdot;", "cfr;", "chcy;", "check;", "checkmark;", "chi;", "cir;",
    "cirE;", "circ;", "circeq;", "circlearrowleft;", "circlearrowright;", "circledR;", "circledS;",
    "circledast;", "circledcirc;", "circleddash;", "cire;", "cirfnint;", "cirmid;", "cirscir;",
    "clubs;", "clubsuit;", "colon;", "colone;", "coloneq;", "comma;", "commat;", "comp;",
    "compfn;", "complement;", "complexes;", "cong;", "congdot;", "conint;", "copf;", "coprod;",
    "copy", "copy;", "copysr;", "crarr;", "cross;", "cscr;", "csub;", "csube;", "csup;", "csupe;",
    "ctdot;", "cudarrl;", "cudarrr;", "cuepr;", "cuesc;", "cularr;", "cularrp;", "cup;",
    "cupbrcap;", "cupcap;", "cupcup;", "cupdot;", "cupor;", "cups;", "curarr;", "curarrm;",
    "curlyeqprec;", "curlyeqsucc;", "curlyvee;", "curlywedge;", "curren", "curren;",
    "curvearrowleft;", "curvearrowright;", "cuvee;", "cuwed;", "cwconint;", "cwint;", "cylcty;",
    "dArr;", "dHar;", "dagger;", "daleth;", "darr;", "dash;", "dashv;", "dbkarow;", "dblac;",
    "dcaron;", "dcy;", "dd;", "ddagger;", "ddarr;", "ddotseq;", "deg", "deg;", "delta;",
    "demptyv;", "dfisht;", "dfr;", "dharl;", "dharr;", "diam;", "diamond;", "diamondsuit;",
    "diams;", "die;", "digamma;", "disin;", "div;", "divide", "divide;", "divideontimes;",
    "divonx;", "djcy;", "dlcorn;", "dlcrop;", "dollar;", "dopf;", "dot;", "doteq;", "doteqdot;",
    "dotminus;", "dotplus;", "dotsquare;", "doublebarwedge;", "downarrow;", "downdownarrows;",
    "downharpoonleft;", "downharpoonright;", "drbkarow;", "drcorn;", "drcrop;", "dscr;", "dscy;",
    "dsol;", "dstrok;", "dtdot;", "dtri;", "dtrif;", "duarr;", "duhar;", "dwangle;", "dzcy;",
    "dzigrarr;", "eDDot;", "eDot;", "eacute", "eacute;", "easter;", "ecaron;", "ecir;", "ecirc",
    "ecirc;", "ecolon;", "ecy;", "edot;", "ee;", "efDot;", "efr;", "eg;", "egrave", "egrave;",
    "egs;", "egsdot;", "el;", "elinters;", "ell;", "els;", "elsdot;", "emacr;", "empty;",
    "emptyset;", "emptyv;", "emsp13;", "emsp14;", "emsp;", "eng;", "ensp;", "eogon;", "eopf;",
    "epar;", "eparsl;", "eplus;", "epsi;", "epsilon;", "epsiv;", "eqcirc;", "eqcolon;", "eqsim;",
    "eqslantgtr;", "eqslantless;", "equals;", "equest;", "equiv;", "equivDD;", "eqvparsl;",
    "erDot;", "erarr;", "escr;", "esdot;", "esim;", "eta;", "eth", "eth;", "euml", "euml;",
    "euro;", "excl;", "exist;", "expectation;", "exponentiale;", "fallingdotseq;", "fcy;",
    "female;", "ffilig;", "fflig;", "ffllig;", "ffr;", "filig;", "fjlig;", "flat;", "fllig;",
    "fltns;", "fnof;", "fopf;", "forall;", "fork;", "forkv;", "fpartint;", "frac12", "frac12;",
    "frac13;", "frac14", "frac14;", "frac15;", "frac16;", "frac18;", "frac23;", "frac25;",
    "frac34", "frac34;", "frac35;", "frac38;", "frac45;", "frac56;", "frac58;", "frac78;",
    "frasl;", "frown;", "fscr;", "gE;", "gEl;", "gacute;", "gamma;", "gammad;", "gap;", "gbreve;",
    "gcirc;", "gcy;", "gdot;", "ge;", "gel;", "geq;", "geqq;", "geqslant;", "ges;", "gescc;",
    "gesdot;", "gesdoto;", "gesdotol;", "gesl;", "gesles;", "gfr;", "gg;", "ggg;", "gimel;",
    "gjcy;", "gl;", "glE;", "gla;", "glj;", "gnE;", "gnap;", "gnapprox;", "gne;", "gneq;",
    "gneqq;", "gnsim;", "gopf;", "grave;", "gscr;", "gsim;", "gsime;", "gsiml;", "gt", "gt;",
    "gtcc;", "gtcir;", "gtdot;", "gtlPar;", "gtquest;", "gtrapprox;", "gtrarr;", "gtrdot;",
    "gtreqless;", "gtreqqless;", "gtrless;", "gtrsim;", "gvertneqq;", "gvnE;", "hArr;", "hairsp;",
    "half;", "hamilt;", "hardcy;", "harr;", "harrcir;", "harrw;", "hbar;", "hcirc;", "hearts;",
    "heartsuit;", "hellip;", "hercon;", "hfr;", "hksearow;", "hkswarow;", "hoarr;", "homtht;",
    "hookleftarrow;", "hookrightarrow;", "hopf;", "horbar;", "hscr;", "hslash;", "hstrok;",
    "hybull;", "hyphen;", "iacute", "iacute;", "ic;", "icirc", "icirc;", "icy;", "iecy;", "iexcl",
    "iexcl;", "iff;", "ifr;", "igrave", "igrave;", "ii;", "iiiint;", "iiint;", "iinfin;", "iiota;",
    "ijlig;", "imacr;", "image;", "imagline;", "imagpart;", "imath;", "imof;", "imped;", "in;",
    "incare;", "infin;", "infintie;", "inodot;", "int;", "intcal;", "integers;", "intercal;",
    "intlarhk;", "intprod;", "iocy;", "iogon;", "iopf;", "iota;", "iprod;", "iquest", "iquest;",
    "iscr;", "isin;", "isinE;", "isindot;", "isins;", "isinsv;", "isinv;", "it;", "itilde;",
    "iukcy;", "iuml", "iuml;", "jcirc;", "jcy;", "jfr;", "jmath;", "jopf;", "jscr;", "jsercy;",
    "jukcy;", "kappa;", "kappav;", "kcedil;", "kcy;", "kfr;", "kgreen;", "khcy;", "kjcy;", "kopf;",
    "kscr;", "lAarr;", "lArr;", "lAtail;", "lBarr;", "lE;", "lEg;", "lHar;", "lacute;",
    "laemptyv;", "lagran;", "lambda;", "lang;", "langd;", "langle;", "lap;", "laquo", "laquo;",
    "larr;", "larrb;", "larrbfs;", "larrfs;", "larrhk;", "larrlp;", "larrpl;", "larrsim;",
    "larrtl;", "lat;", "latail;", "late;", "lates;", "lbarr;", "lbbrk;", "lbrace;", "lbrack;",
    "lbrke;", "lbrksld;", "lbrkslu;", "lcaron;", "lcedil;", "lceil;", "lcub;", "lcy;", "ldca;",
    "ldquo;", "ldquor;", "ldrdhar;", "ldrushar;", "ldsh;", "le;", "leftarrow;", "leftarrowtail;",
    "leftharpoondown;", "leftharpoonup;", "leftleftarrows;", "leftrightarrow;", "leftrightarrows;",
    "leftrightharpoons;", "leftrightsquigarrow;", "leftthreetimes;", "leg;", "leq;", "leqq;",
    "leqslant;", "les;", "lescc;", "lesdot;", "lesdoto;", "lesdotor;", "lesg;", "lesges;",
    "lessapprox;", "lessdot;", "lesseqgtr;", "lesseqqgtr;", "lessgtr;", "lesssim;", "lfisht;",
    "lfloor;", "lfr;", "lg;", "lgE;", "lhard;", "lharu;", "lharul;", "lhblk;", "ljcy;", "ll;",
    "llarr;", "llcorner;", "llhard;", "lltri;", "lmidot;", "lmoust;", "lmoustache;", "lnE;",
    "lnap;", "lnapprox;", "lne;", "lneq;", "lneqq;", "lnsim;", "loang;", "loarr;", "lobrk;",
    "longleftarrow;", "longleftrightarrow;", "longmapsto;", "longrightarrow;", "looparrowleft;",
    "looparrowright;", "lopar;", "lopf;", "loplus;", "lotimes;", "lowast;", "lowbar;", "loz;",
    "lozenge;", "lozf;", "lpar;", "lparlt;", "lrarr;", "lrcorner;", "lrhar;", "lrhard;", "lrm;",
    "lrtri;", "lsaquo;", "lscr;", "lsh;", "lsim;", "lsime;", "lsimg;", "lsqb;", "lsquo;",
    "lsquor;", "lstrok;", "lt", "lt;", "ltcc;", "ltcir;", "ltdot;", "lthree;", "ltimes;",
    "ltlarr;", "ltquest;", "ltrPar;", "ltri;", "ltrie;", "ltrif;", "lurdshar;", "luruhar;",
    "lvertneqq;", "lvnE;", "mDDot;", "macr", "macr;", "male;", "malt;", "maltese;", "map;",
    "mapsto;", "mapstodown;", "mapstoleft;", "mapstoup;", "marker;", "mcomma;", "mcy;", "mdash;",
    "measuredangle;", "mfr;", "mho;", "micro", "micro;", "mid;", "midast;", "midcir;", "middot",
    "middot;", "minus;", "minusb;", "minusd;", "minusdu;", "mlcp;", "mldr;", "mnplus;", "models;",
    "mopf;", "mp;", "mscr;", "mstpos;", "mu;", "multimap;", "mumap;", "nGg;", "nGt;", "nGtv;",
    "nLeftarrow;", "nLeftrightarrow;", "nLl;", "nLt;", "nLtv;", "nRightarrow;", "nVDash;",
    "nVdash;", "nabla;", "nacute;", "nang;", "nap;", "napE;", "napid;", "napos;", "napprox;",
    "natur;", "natural;", "naturals;", "nbsp", "nbsp;", "nbump;", "nbumpe;", "ncap;", "ncaron;",
    "ncedil;", "ncong;", "ncongdot;", "ncup;", "ncy;", "ndash;", "ne;", "neArr;", "nearhk;",
    "nearr;", "nearrow;", "nedot;", "nequiv;", "nesear;", "nesim;", "nexist;", "nexists;", "nfr;",
    "ngE;", "nge;", "ngeq;", "ngeqq;", "ngeqslant;", "nges;", "ngsim;", "ngt;", "ngtr;", "nhArr;",
    "nharr;", "nhpar;", "ni;", "nis;", "nisd;", "niv;", "njcy;", "nlArr;", "nlE;", "nlarr;",
    "nldr;", "nle;", "nleftarrow;", "nleftrightarrow;", "nleq;", "nleqq;", "nleqslant;", "nles;",
    "nless;", "nlsim;", "nlt;", "nltri;", "nltrie;", "nmid;", "nopf;", "not", "not;", "notin;",
    "notinE;", "notindot;", "notinva;", "notinvb;", "notinvc;", "notni;", "notniva;", "notnivb;",
    "notnivc;", "npar;", "nparallel;", "nparsl;", "npart;", "npolint;", "npr;", "nprcue;", "npre;",
    "nprec;", "npreceq;", "nrArr;", "nrarr;", "nrarrc;", "nrarrw;", "nrightarrow;", "nrtri;",
    "nrtrie;", "nsc;", "nsccue;", "nsce;", "nscr;", "nshortmid;", "nshortparallel;", "nsim;",
    "nsime;", "nsimeq;", "nsmid;", "nspar;", "nsqsube;", "nsqsupe;", "nsub;", "nsubE;", "nsube;",
    "nsubset;", "nsubseteq;", "nsubseteqq;", "nsucc;", "nsucceq;", "nsup;", "nsupE;", "nsupe;",
    "nsupset;", "nsupseteq;", "nsupseteqq;", "ntgl;", "ntilde", "ntilde;", "ntlg;",
    "ntriangleleft;", "ntrianglelefteq;", "ntriangleright;", "ntrianglerighteq;", "nu;", "num;",
    "numero;", "numsp;", "nvDash;", "nvHarr;", "nvap;", "nvdash;", "nvge;", "nvgt;", "nvinfin;",
    "nvlArr;", "nvle;", "nvlt;", "nvltrie;", "nvrArr;", "nvrtrie;", "nvsim;", "nwArr;", "nwarhk;",
    "nwarr;", "nwarrow;", "nwnear;", "oS;", "oacute", "oacute;", "oast;", "ocir;", "ocirc",
    "ocirc;", "ocy;", "odash;", "odblac;", "odiv;", "odot;", "odsold;", "oelig;", "ofcir;", "ofr;",
    "ogon;", "ograve", "ograve;", "ogt;", "ohbar;", "ohm;", "oint;", "olarr;", "olcir;",
    "olcross;", "oline;", "olt;", "omacr;", "omega;", "omicron;", "omid;", "ominus;", "oopf;",
    "opar;", "operp;", "oplus;", "or;", "orarr;", "ord;", "order;", "orderof;", "ordf", "ordf;",
    "ordm", "ordm;", "origof;", "oror;", "orslope;", "orv;", "oscr;", "oslash", "oslash;", "osol;",
    "otilde", "otilde;", "otimes;", "otimesas;", "ouml", "ouml;", "ovbar;", "par;", "para",
    "para;", "parallel;", "parsim;", "parsl;", "part;", "pcy;", "percnt;", "period;", "permil;",
    "perp;", "pertenk;", "pfr;", "phi;", "phiv;", "phmmat;", "phone;", "pi;", "pitchfork;", "piv;",
    "planck;", "planckh;", "plankv;", "plus;", "plusacir;", "plusb;", "pluscir;", "plusdo;",
    "plusdu;", "pluse;", "plusmn", "plusmn;", "plussim;", "plustwo;", "pm;", "pointint;", "popf;",
    "pound", "pound;", "pr;", "prE;", "prap;", "prcue;", "pre;", "prec;", "precapprox;",
    "preccurlyeq;", "preceq;", "precnapprox;", "precneqq;", "precnsim;", "precsim;", "prime;",
    "primes;", "prnE;", "prnap;", "prnsim;", "prod;", "profalar;", "profline;", "profsurf;",
    "prop;", "propto;", "prsim;", "prurel;", "pscr;", "psi;", "puncsp;", "qfr;", "qint;", "qopf;",
    "qprime;", "qscr;", "quaternions;", "quatint;", "quest;", "questeq;", "quot", "quot;",
    "rAarr;", "rArr;", "rAtail;", "rBarr;", "rHar;", "race;", "racute;", "radic;", "raemptyv;",
    "rang;", "rangd;", "range;", "rangle;", "raquo", "raquo;", "rarr;", "rarrap;", "rarrb;",
    "rarrbfs;", "rarrc;", "rarrfs;", "rarrhk;", "rarrlp;", "rarrpl;", "rarrsim;", "rarrtl;",
    "rarrw;", "ratail;", "ratio;", "rationals;", "rbarr;", "rbbrk;", "rbrace;", "rbrack;",
    "rbrke;", "rbrksld;", "rbrkslu;", "rcaron;", "rcedil;", "rceil;", "rcub;", "rcy;", "rdca;",
    "rdldhar;", "rdquo;", "rdquor;", "rdsh;", "real;", "realine;", "realpart;", "reals;", "rect;",
    "reg", "reg;", "rfisht;", "rfloor;", "rfr;", "rhard;", "rharu;", "rharul;", "rho;", "rhov;",
    "rightarrow;", "rightarrowtail;", "rightharpoondown;", "rightharpoonup;", "rightleftarrows;",
    "rightleftharpoons;", "rightrightarrows;", "rightsquigarrow;", "rightthreetimes;", "ring;",
    "risingdotseq;", "rlarr;", "rlhar;", "rlm;", "rmoust;", "rmoustache;", "rnmid;", "roang;",
    "roarr;", "robrk;", "ropar;", "ropf;", "roplus;", "rotimes;", "rpar;", "rpargt;", "rppolint;",
    "rrarr;", "rsaquo;", "rscr;", "rsh;", "rsqb;", "rsquo;", "rsquor;", "rthree;", "rtimes;",
    "rtri;", "rtrie;", "rtrif;", "rtriltri;", "ruluhar;", "rx;", "sacute;", "sbquo;", "sc;",
    "scE;", "scap;", "scaron;", "sccue;", "sce;", "scedil;", "scirc;", "scnE;", "scnap;",
    "scnsim;", "scpolint;", "scsim;", "scy;", "sdot;", "sdotb;", "sdote;", "seArr;", "searhk;",
    "searr;", "searrow;", "sect", "sect;", "semi;", "seswar;", "setminus;", "setmn;", "sext;",
    "sfr;", "sfrown;", "sharp;", "shchcy;", "shcy;", "shortmid;", "shortparallel;", "shy", "shy;",
    "sigma;", "sigmaf;", "sigmav;", "sim;", "simdot;", "sime;", "simeq;", "simg;", "simgE;",
    "siml;", "simlE;", "simne;", "simplus;", "simrarr;", "slarr;", "smallsetminus;", "smashp;",
    "smeparsl;", "smid;", "smile;", "smt;", "smte;", "smtes;", "softcy;", "sol;", "solb;",
    "solbar;", "sopf;", "spades;", "spadesuit;", "spar;", "sqcap;", "sqcaps;", "sqcup;", "sqcups;",
    "sqsub;", "sqsube;", "sqsubset;", "sqsubseteq;", "sqsup;", "sqsupe;", "sqsupset;",
    "sqsupseteq;", "squ;", "square;", "squarf;", "squf;", "srarr;", "sscr;", "ssetmn;", "ssmile;",
    "sstarf;", "star;", "starf;", "straightepsilon;", "straightphi;", "strns;", "sub;", "subE;",
    "subdot;", "sube;", "subedot;", "submult;", "subnE;", "subne;", "subplus;", "subrarr;",
    "subset;", "subseteq;", "subseteqq;", "subsetneq;", "subsetneqq;", "subsim;", "subsub;",
    "subsup;", "succ;", "succapprox;", "succcurlyeq;", "succeq;", "succnapprox;", "succneqq;",
    "succnsim;", "succsim;", "sum;", "sung;", "sup1", "sup1;", "sup2", "sup2;", "sup3", "sup3;",
    "sup;", "supE;", "supdot;", "supdsub;", "supe;", "supedot;", "suphsol;", "suphsub;",
    "suplarr;", "supmult;", "supnE;", "supne;", "supplus;", "supset;", "supseteq;", "supseteqq;",
    "supsetneq;", "supsetneqq;", "supsim;", "supsub;", "supsup;", "swArr;", "swarhk;", "swarr;",
    "swarrow;", "swnwar;", "szlig", "szlig;", "target;", "tau;", "tbrk;", "tcaron;", "tcedil;",
    "tcy;", "tdot;", "telrec;", "tfr;", "there4;", "therefore;", "theta;", "thetasym;", "thetav;",
    "thickapprox;", "thicksim;", "thinsp;", "thkap;", "thksim;", "thorn", "thorn;", "tilde;",
    "times", "times;", "timesb;", "timesbar;", "timesd;", "tint;", "toea;", "top;", "topbot;",
    "topcir;", "topf;", "topfork;", "tosa;", "tprime;", "trade;", "triangle;", "triangledown;",
    "triangleleft;", "trianglelefteq;", "triangleq;", "triangleright;", "trianglerighteq;",
    "tridot;", "trie;", "triminus;", "triplus;", "trisb;", "tritime;", "trpezium;", "tscr;",
    "tscy;", "tshcy;", "tstrok;", "twixt;", "twoheadleftarrow;", "twoheadrightarrow;", "uArr;",
    "uHar;", "uacute", "uacute;", "uarr;", "ubrcy;", "ubreve;", "ucirc", "ucirc;", "ucy;",
    "udarr;", "udblac;", "udhar;", "ufisht;", "ufr;", "ugrave", "ugrave;", "uharl;", "uharr;",
    "uhblk;", "ulcorn;", "ulcorner;", "ulcrop;", "ultri;", "umacr;", "uml", "uml;", "uogon;",
    "uopf;", "uparrow;", "updownarrow;", "upharpoonleft;", "upharpoonright;", "uplus;", "upsi;",
    "upsih;", "upsilon;", "upuparrows;", "urcorn;", "urcorner;", "urcrop;", "uring;", "urtri;",
    "uscr;", "utdot;", "utilde;", "utri;", "utrif;", "uuarr;", "uuml", "uuml;", "uwangle;",
    "vArr;", "vBar;", "vBarv;", "vDash;", "vangrt;", "varepsilon;", "varkappa;", "varnothing;",
    "varphi;", "varpi;", "varpropto;", "varr;", "varrho;", "varsigma;", "varsubsetneq;",
    "varsubsetneqq;", "varsupsetneq;", "varsupsetneqq;", "vartheta;", "vartriangleleft;",
    "vartriangleright;", "vcy;", "vdash;", "vee;", "veebar;", "veeeq;", "vellip;", "verbar;",
    "vert;", "vfr;", "vltri;", "vnsub;", "vnsup;", "vopf;", "vprop;", "vrtri;", "vscr;", "vsubnE;",
    "vsubne;", "vsupnE;", "vsupne;", "vzigzag;", "wcirc;", "wedbar;", "wedge;", "wedgeq;",
    "weierp;", "wfr;", "wopf;", "wp;", "wr;", "wreath;", "wscr;", "xcap;", "xcirc;", "xcup;",
    "xdtri;", "xfr;", "xhArr;", "xharr;", "xi;", "xlArr;", "xlarr;", "xmap;", "xnis;", "xodot;",
    "xopf;", "xoplus;", "xotime;", "xrArr;", "xrarr;", "xscr;", "xsqcup;", "xuplus;", "xutri;",
    "xvee;", "xwedge;", "yacute", "yacute;", "yacy;", "ycirc;", "ycy;", "yen", "yen;", "yfr;",
    "yicy;", "yopf;", "yscr;", "yucy;", "yuml", "yuml;", "zacute;", "zcaron;", "zcy;", "zdot;",
    "zeetrf;", "zeta;", "zfr;", "zhcy;", "zigrarr;", "zopf;", "zscr;", "zwj;", "zwnj;",
];

#[cfg(test)]
mod tests {
    use super::*;
    use Kind::*;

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

    /// Whether a `style` start tag after `text` starts raw text, which
    /// it doesn't in foreign content or where the tree builder drops it.
    fn rawtext_after(text: &str) -> bool {
        let all = format!("{text}<style><x-y></style>");
        !kinds_of(&all, Keyword).contains(&"x-y")
    }

    #[test]
    fn lexes_a_document() {
        let text =
            "<!DOCTYPE html>\n<html lang=en>\n<!-- a -->\n<p class=\"x\" hidden>a &amp; b</p>\n";
        assert_eq!(
            tokens(text),
            [
                ("<!", Punctuation),
                ("DOCTYPE", Keyword),
                ("html", Keyword),
                (">", Punctuation),
                ("<", Punctuation),
                ("html", Keyword),
                ("lang", Attribute),
                ("=", Punctuation),
                ("en", String),
                (">", Punctuation),
                ("<!-- a -->", Comment),
                ("<", Punctuation),
                ("p", Keyword),
                ("class", Attribute),
                ("=", Punctuation),
                ("\"x\"", String),
                ("hidden", Attribute),
                (">", Punctuation),
                ("&amp;", Escape),
                ("</", Punctuation),
                ("p", Keyword),
                (">", Punctuation),
            ]
        );
    }

    #[test]
    fn reads_tags_as_the_tokenizer_does() {
        // A tag name takes everything up to white space, `/` or `>`.
        assert_eq!(
            tokens("<a<b>"),
            [("<", Punctuation), ("a<b", Keyword), (">", Punctuation)]
        );
        // `/>` closes a tag, but a `/` anywhere else is nothing.
        assert_eq!(
            tokens("<br/><a / b/>"),
            [
                ("<", Punctuation),
                ("br", Keyword),
                ("/><", Punctuation),
                ("a", Keyword),
                ("b", Attribute),
                ("/>", Punctuation),
            ]
        );
        // An attribute name can start with `=`, and has quotes and `<` in
        // it.
        assert_eq!(
            kinds_of("<a =b c\"d e<f==g>", Attribute),
            ["=b", "c\"d", "e<f"]
        );
        assert_eq!(kinds_of("<a e<f==g>", String), ["=g"]);
        // Values without quotes end at white space or `>`, and take
        // quotes and `=` in.
        assert_eq!(kinds_of("<a b=c\"d'e=f g = h>", String), ["c\"d'e=f", "h"]);
        // A quoted value runs into the next attribute's name.
        assert_eq!(kinds_of("<a b='c'd=\"e\">", Attribute), ["b", "d"]);
        // End tags can have attributes too.
        assert_eq!(
            tokens("</a b=c>"),
            [
                ("</", Punctuation),
                ("a", Keyword),
                ("b", Attribute),
                ("=", Punctuation),
                ("c", String),
                (">", Punctuation),
            ]
        );
        // `<` without a letter after it is text.
        assert_eq!(tokens("a < b <1 <"), []);
        assert_eq!(tokens("</"), []);
    }

    #[test]
    fn colors_tags_that_the_text_ends() {
        assert_eq!(
            tokens("<a href=\"x"),
            [
                ("<", Punctuation),
                ("a", Keyword),
                ("href", Attribute),
                ("=", Punctuation),
                ("\"x", String),
            ]
        );
        assert_eq!(tokens("<a"), [("<", Punctuation), ("a", Keyword)]);
        assert_eq!(
            tokens("<a b/"),
            [("<", Punctuation), ("a", Keyword), ("b", Attribute)]
        );
        assert_eq!(kinds_of("<!-- a", Comment), ["<!-- a"]);
        assert_eq!(kinds_of("<!x", Comment), ["<!x"]);
        assert_eq!(kinds_of("<!-", Comment), ["<!-"]);
        assert_eq!(
            tokens("<!DOCTYPE"),
            [("<!", Punctuation), ("DOCTYPE", Keyword)]
        );
    }

    #[test]
    fn finds_where_comments_end() {
        let comments = |text| kinds_of(text, Comment);
        assert_eq!(comments("<!-->a"), ["<!-->"]);
        assert_eq!(comments("<!--->a"), ["<!--->"]);
        assert_eq!(comments("<!---->a"), ["<!---->"]);
        assert_eq!(comments("<!-- a -- b -->c"), ["<!-- a -- b -->"]);
        assert_eq!(comments("<!-- a --!>b"), ["<!-- a --!>"]);
        assert_eq!(comments("<!-- a --!->b-->c"), ["<!-- a --!->b-->"]);
        assert_eq!(comments("<!-- <!-- a -->b"), ["<!-- <!-- a -->"]);
        assert_eq!(comments("<!--<!---->a"), ["<!--<!---->"]);
        assert_eq!(comments("<!-- a ->b"), ["<!-- a ->b"]);
        assert_eq!(comments("<!--a--->b"), ["<!--a--->"]);
    }

    #[test]
    fn reads_bogus_comments() {
        let comments = |text| kinds_of(text, Comment);
        assert_eq!(comments("<!x>a"), ["<!x>"]);
        assert_eq!(comments("<!>a"), ["<!>"]);
        assert_eq!(comments("</ x>a"), ["</ x>"]);
        assert_eq!(comments("</1>a"), ["</1>"]);
        // `</>` is dropped, so it shows as a comment.
        assert_eq!(comments("a</>b"), ["</>"]);
        assert_eq!(comments("<!-x-->a"), ["<!-x-->"]);
        // CDATA sections only exist in foreign content.
        assert_eq!(comments("<![CDATA[a>b]]>"), ["<![CDATA[a>"]);
        // Processing instructions whose target is `xml` or has other
        // characters in it.
        assert_eq!(
            comments("<?xml version=\"1.0\"?>a"),
            ["<?xml version=\"1.0\"?>"]
        );
        assert_eq!(comments("<?a:b c?>d"), ["<?a:b c?>"]);
        assert_eq!(comments("<?1>a"), ["<?1>"]);
    }

    #[test]
    fn reads_processing_instructions() {
        assert_eq!(
            tokens("<?php echo 1 ?>a"),
            [("<?", Punctuation), ("php", Keyword), ("?>", Punctuation)]
        );
        // The first `>` ends it.
        assert_eq!(
            tokens("<?a b > c?>"),
            [("<?", Punctuation), ("a", Keyword), (">", Punctuation)]
        );
        assert_eq!(
            tokens("<?a?>"),
            [("<?", Punctuation), ("a", Keyword), ("?>", Punctuation)]
        );
        assert_eq!(tokens("<?_x-1"), [("<?", Punctuation), ("_x-1", Keyword)]);
        assert_eq!(tokens("<?"), [("<?", Punctuation)]);
    }

    #[test]
    fn reads_doctypes() {
        let text = "<!DOCTYPE html PUBLIC \"-//W3C//DTD HTML 4.01//EN\"\n  'http://x'>";
        assert_eq!(
            tokens(text),
            [
                ("<!", Punctuation),
                ("DOCTYPE", Keyword),
                ("html", Keyword),
                ("PUBLIC", Keyword),
                ("\"-//W3C//DTD HTML 4.01//EN\"", String),
                ("'http://x'", String),
                (">", Punctuation),
            ]
        );
        assert_eq!(
            tokens("<!doctype html system'a'>"),
            [
                ("<!", Punctuation),
                ("doctype", Keyword),
                ("html", Keyword),
                ("system", Keyword),
                ("'a'", String),
                (">", Punctuation),
            ]
        );
        // What the bogus DOCTYPE state skips is plain.
        assert_eq!(
            tokens("<!DOCTYPE html x \"y\">"),
            [
                ("<!", Punctuation),
                ("DOCTYPE", Keyword),
                ("html", Keyword),
                (">", Punctuation),
            ]
        );
        // A `>` in an identifier ends the DOCTYPE.
        assert_eq!(kinds_of("<!DOCTYPE a PUBLIC \"b>c\">", String), ["\"b"]);
        assert_eq!(
            tokens("<!DOCTYPEhtml>"),
            [
                ("<!", Punctuation),
                ("DOCTYPEhtml", Keyword),
                (">", Punctuation)
            ]
        );
        assert_eq!(
            tokens("<!DOCTYPE>"),
            [
                ("<!", Punctuation),
                ("DOCTYPE", Keyword),
                (">", Punctuation)
            ]
        );
    }

    #[test]
    fn reads_character_references() {
        let escapes = |text| kinds_of(text, Escape);
        assert_eq!(
            escapes("&amp; &lt &#65; &#x41 &#X41;"),
            ["&amp;", "&lt", "&#65;", "&#x41", "&#X41;"]
        );
        // The longest name in the table wins, and old names match
        // without their `;`.
        assert_eq!(
            escapes("&notin; &notit; &ampx"),
            ["&notin;", "&not", "&amp"]
        );
        assert_eq!(escapes("&foo; &; &#; &#x; &# &"), Vec::<&str>::new());
        assert_eq!(
            escapes("&CounterClockwiseContourIntegral;"),
            ["&CounterClockwiseContourIntegral;"]
        );
        // In an attribute, an old name without its `;` isn't a reference
        // before a letter, a digit or `=`.
        assert_eq!(
            tokens("<a href=\"?a&amp=1&ampx&amp;&amp.\">"),
            [
                ("<", Punctuation),
                ("a", Keyword),
                ("href", Attribute),
                ("=", Punctuation),
                ("\"?a&amp=1&ampx", String),
                ("&amp;&amp", Escape),
                (".\"", String),
                (">", Punctuation),
            ]
        );
        assert_eq!(escapes("<a b=&lt;c &lt=d>"), ["&lt;"]);
    }

    #[test]
    fn reads_the_text_of_elements_in_other_states() {
        // RCDATA has character references but no tags.
        assert_eq!(
            tokens("<title>a<b>&amp;</titlex></title>"),
            [
                ("<", Punctuation),
                ("title", Keyword),
                (">", Punctuation),
                ("&amp;", Escape),
                ("</", Punctuation),
                ("title", Keyword),
                (">", Punctuation),
            ]
        );
        assert_eq!(
            kinds_of("<textarea><b>&lt;</TEXTAREA >", Keyword),
            ["textarea", "TEXTAREA"]
        );
        // RAWTEXT has neither.
        for name in ["style", "xmp", "iframe", "noembed", "noframes", "noscript"] {
            let text = format!("<{name}><b>&amp;<!--</{name}>");
            assert_eq!(kinds_of(&text, Keyword), [name, name], "{name}");
            assert_eq!(kinds_of(&text, Escape), Vec::<&str>::new(), "{name}");
        }
        // PLAINTEXT never ends.
        assert_eq!(
            kinds_of("<plaintext></plaintext><b>", Keyword),
            ["plaintext"]
        );
        // Only the end tag of the element ends its text, and not without
        // white space, `/` or `>` after it.
        assert_eq!(kinds_of("<style></styles></style", Keyword), ["style"]);
        assert_eq!(kinds_of("<style></style\tx=1>", Attribute), ["x"]);
    }

    #[test]
    fn lexes_scripts_as_javascript() {
        let text = "<script>if (a < b) x = \"</div>\";</script><b>";
        assert_eq!(kinds_of(text, Keyword), ["script", "if", "script", "b"]);
        assert_eq!(kinds_of(text, String), ["\"</div>\""]);
        assert_eq!(identifiers(text), ["a", "b", "x"]);
        // `<!--` and `<script` in a script make `</script>` not end it.
        let text = "<script><!--\nx('<script>');\ny('</script>');\n--></script>z";
        assert_eq!(kinds_of(text, String), ["'<script>'", "'</script>'"]);
        assert_eq!(kinds_of(text, Keyword), ["script", "script"]);
        // Without `<script` in the comment, the first `</script>` ends it.
        let text = "<script><!--\nx('</script>');";
        assert_eq!(kinds_of(text, Keyword), ["script", "script"]);
        // A script that doesn't end takes the rest of the text.
        assert_eq!(kinds_of("<script>'a", String), ["'a"]);
    }

    #[test]
    fn picks_the_language_of_a_script() {
        let js = |attrs: &str| {
            let text = format!("<script{attrs}>let x = 1</script>");
            kinds_of(&text, Number) == ["1"]
        };
        assert!(js(""));
        assert!(js(" type=\"\""));
        assert!(js(" type=text/javascript"));
        assert!(js(" type=\"TEXT/JavaScript\""));
        assert!(js(" type=' module '"));
        assert!(js(" type=application/x-javascript"));
        assert!(js(" language=JavaScript1.2"));
        assert!(js(" language=\"\""));
        assert!(!js(" type=\"text/javascript; charset=utf-8\""));
        assert!(!js(" type=text/template"));
        assert!(!js(" type=text/babel"));
        assert!(!js(" type=\" \""));
        assert!(!js(" language=vbscript"));
        // The first of two `type` attributes counts.
        assert!(!js(" type=x type=module"));
        let json = |ty: &str| {
            let text = format!("<script type=\"{ty}\">{{\"a\": 1}}</script>");
            kinds_of(&text, Number) == ["1"] && kinds_of(&text, Keyword) == ["script", "script"]
        };
        assert!(json("importmap"));
        assert!(json("speculationrules"));
        assert!(json("application/json"));
        assert!(json("application/ld+json"));
        assert!(json("application/manifest+json; x=y"));
        assert!(!json("text/plain"));
    }

    #[test]
    fn lexes_event_handlers_as_javascript() {
        let text = "<a onclick=\"f(1)\" onmouseover=g()>";
        assert_eq!(
            tokens(text),
            [
                ("<", Punctuation),
                ("a", Keyword),
                ("onclick", Attribute),
                ("=", Punctuation),
                ("\"", String),
                ("(", Punctuation),
                ("1", Number),
                (")", Punctuation),
                ("\"", String),
                ("onmouseover", Attribute),
                ("=", Punctuation),
                ("()>", Punctuation),
            ]
        );
        assert_eq!(identifiers(text), ["f", "g"]);
        // With a character reference in it, the value isn't what the
        // script sees.
        assert_eq!(
            kinds_of("<a onclick=\"f(&quot;a&quot;)\">", String),
            ["\"f(", "a", ")\""]
        );
        // The tokenizer drops the second attribute with a name, and an
        // end tag has no handlers.
        assert_eq!(identifiers("<a onclick=f onclick=g></a onclick=h>"), ["f"]);
        // Names such as `one` aren't handlers.
        assert_eq!(kinds_of("<a one-x=b on=c>", String), ["b", "c"]);
    }

    #[test]
    fn reads_foreign_content() {
        // SVG's style and script elements hold markup.
        let text = "<svg><style>a<x>&amp;</x></style><script>1<c/></script></svg><style><d>";
        assert_eq!(
            kinds_of(text, Keyword),
            [
                "svg", "style", "x", "x", "style", "script", "c", "script", "svg", "style"
            ]
        );
        assert_eq!(kinds_of(text, Escape), ["&amp;"]);
        // CDATA sections exist in foreign content, even at an
        // integration point, but not in HTML elements inside it.
        assert_eq!(
            kinds_of("<svg><![CDATA[a<b]]></svg>", String),
            ["<![CDATA[a<b]]>"]
        );
        assert_eq!(
            kinds_of("<svg><desc><![CDATA[a]]>", String),
            ["<![CDATA[a]]>"]
        );
        assert_eq!(
            kinds_of("<svg><desc><b><![CDATA[a]]>", Comment),
            ["<![CDATA[a]]>"]
        );
        // Start tags at integration points are HTML, and so are those
        // after foreign content ends.
        for text in [
            "<svg><foreignObject>",
            "<svg><desc>",
            "<svg><title>",
            "<math><mi>",
            "<math><mtext>",
            "<math><annotation-xml encoding=\"TEXT/HTML\">",
            "<math><annotation-xml encoding='application/xhtml+xml'>",
            "<svg></svg>",
            "<svg/>",
            "<div><svg><g></div>",
            "<p><svg><g></p>",
            "<svg><g><p>",
            "<svg><g><font color=red>",
            "<math><mi><svg><foreignObject>",
            "<table><tr><td><svg></td>",
            "<b><svg><g></b>",
            "<b><div><svg></b>",
            // The `i` that `form` closes opens again around the `svg`.
            "<p><i><form><svg></i>",
        ] {
            assert!(rawtext_after(text), "{text}");
        }
        // Elsewhere they're foreign.
        for text in [
            "<svg>",
            "<math>",
            "<svg><g>",
            "<math><annotation-xml>",
            "<math><annotation-xml encoding=text/xml>",
            "<math><mi><mglyph>",
            "<svg><foreignObject></foreignObject>",
            "<svg><g><font>",
            "<svg><g></x>",
            "<div><svg></body>",
            "<svg><title></title>",
            "<div><table><tr><td><svg></div>",
        ] {
            assert!(!rawtext_after(text), "{text}");
        }
    }

    #[test]
    fn follows_the_insertion_modes() {
        // Only noframes holds raw text in a frameset.
        assert!(!rawtext_after("<frameset>"));
        assert!(!rawtext_after("<frameset></frameset>"));
        assert!(!rawtext_after(
            "<html><head></head><frameset></frameset></html>"
        ));
        assert!(!rawtext_after(
            "<frameset></frameset></html><noframes></noframes>"
        ));
        assert_eq!(
            kinds_of("<frameset><noframes><b></noframes>", Keyword),
            ["frameset", "noframes", "noframes"]
        );
        // A frameset after text or other content is dropped.
        assert!(rawtext_after("a<frameset>"));
        assert!(rawtext_after("&amp;<frameset>"));
        assert!(!rawtext_after("&#32;<frameset>"));
        assert!(rawtext_after("<body><frameset>"));
        assert!(rawtext_after("<img><frameset>"));
        assert!(rawtext_after("<input><frameset>"));
        assert!(!rawtext_after("<p></p> \n<frameset>"));
        assert!(!rawtext_after("<input type=HIDDEN><frameset>"));
        // Tables send style to the rules for the head, and other tags to
        // those for the body.
        assert!(rawtext_after("<table>"));
        assert!(rawtext_after("<table><tr>"));
        assert!(rawtext_after("<table><colgroup>"));
        assert!(rawtext_after("<table><caption>"));
        assert!(!rawtext_after("<template><col>"));
        assert!(rawtext_after("<template><col></template>"));
        assert!(rawtext_after("<select>"));
        assert!(rawtext_after("<template>"));
        assert!(rawtext_after("</html>"));
    }

    #[test]
    fn marks_plain_identifiers() {
        // Only the scripts in a document have identifiers.
        assert_eq!(identifiers("<a href=x>y</a><script>z</script>"), ["z"]);
    }
}
