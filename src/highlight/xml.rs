//! A lexer for XML and XML DTDs.
//!
//! It follows the grammar of XML 1.0 (Fifth Edition), and finds names as
//! its productions `Name` and `Nmtoken` do. Namespaces in XML 1.0 change
//! no colors, since a qualified name such as `xsl:template` gets one
//! color, prefix and all. A document's tags get the colors that Markdown
//! gives HTML: their names are keywords, the names of their attributes are
//! attributes, values are strings, and references such as `&amp;` are
//! escapes. Text is plain.
//!
//! A DTD, in a document's internal subset or in a `.dtd` file of its own,
//! is all markup. Its keywords, such as `ELEMENT`, `CDATA` and
//! `#REQUIRED`, are keywords, and the names that its declarations declare
//! or refer to are identifiers, so each name gets the same color wherever
//! a declaration uses it. The lexer follows the grammar of each
//! declaration to tell a keyword from a name, since an attribute can be
//! named `ID` or `CDATA` too.
//!
//! The lexer reads text that isn't well-formed as far as it can, and
//! keeps the damage of a missing quote or `>` to the markup around it.

use std::collections::HashMap;

use logos::Logos;

use super::{Kind, Language, Tokens};

/// What a word in markup is: a `Name`, or an `Nmtoken` that isn't one,
/// such as `1a` or `-x`.
#[derive(Logos, Debug, Clone, Copy, PartialEq, Eq)]
#[logos(subpattern start = r"[:A-Z_a-z\u{C0}-\u{D6}\u{D8}-\u{F6}\u{F8}-\u{2FF}\u{370}-\u{37D}\u{37F}-\u{1FFF}\u{200C}-\u{200D}\u{2070}-\u{218F}\u{2C00}-\u{2FEF}\u{3001}-\u{D7FF}\u{F900}-\u{FDCF}\u{FDF0}-\u{FFFD}\u{10000}-\u{EFFFF}]")]
#[logos(subpattern part = r"(?&start)|[\-.0-9\u{B7}\u{300}-\u{36F}\u{203F}-\u{2040}]")]
enum Word {
    #[regex(r"(?&start)(?&part)*", priority = 3)]
    Name,
    #[regex(r"(?&part)+", priority = 2)]
    Nmtoken,
}

/// The declarations that can start with `<!` and a keyword.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decl {
    Doctype,
    Element,
    Attlist,
    Entity,
    Notation,
}

/// Which references a literal can hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refs {
    /// None, as in a system or public identifier.
    None,
    /// Character and entity references, as in an attribute's default
    /// value.
    General,
    /// Parameter-entity references too, as in an entity's value.
    All,
}

/// Where the lexer is in an attribute list declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Att {
    /// Before the name of the element.
    Element,
    /// Before the name of an attribute.
    Name,
    /// Before an attribute's type.
    Type,
    /// Before an attribute's default.
    Default,
}

/// Where the lexer is in an entity declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ent {
    /// Before the entity's name, or the `%` of a parameter entity.
    Name,
    /// Before its value or external identifier.
    Value,
    /// In its external identifier.
    External,
    /// After `NDATA`, before the name of a notation.
    Notation,
    /// After everything.
    Done,
}

/// Why lexing a DTD's subset stopped.
enum End {
    /// At the `]` that ends an internal subset.
    Bracket,
    /// At a tag, which can't be in a DTD, so the document's content
    /// must have started.
    Tag,
    Eof,
}

pub fn lex(text: &str, lang: Language, out: &mut Tokens) {
    let mut l = Lexer {
        s: text,
        b: text.as_bytes(),
        pos: 0,
        out,
        entities: HashMap::new(),
    };
    if text.starts_with('\u{FEFF}') {
        l.pos = '\u{FEFF}'.len_utf8();
    }
    // An external subset is a DTD from the start. A `.dtd` file that holds
    // tags after all, or a file of entities that holds content, goes on
    // as content.
    if lang == Language::Dtd {
        l.subset(false);
    }
    l.content();
}

struct Lexer<'a, 'o> {
    s: &'a str,
    b: &'a [u8],
    pos: usize,
    out: &'o mut Tokens,
    /// The parameter entities declared so far, and the short values of
    /// those that we know, with the references in them replaced. The
    /// first declaration of an entity is the one that counts.
    entities: HashMap<&'a str, Option<String>>,
}

fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\r' | b'\n')
}

impl<'a> Lexer<'a, '_> {
    fn push(&mut self, start: usize, end: usize, kind: Kind) {
        self.out.push(start..end, kind);
    }

    fn at(&self, i: usize) -> Option<u8> {
        self.b.get(i).copied()
    }

    fn starts(&self, i: usize, pat: &str) -> bool {
        self.b
            .get(i..)
            .is_some_and(|r| r.starts_with(pat.as_bytes()))
    }

    fn space(&mut self) {
        while self.at(self.pos).is_some_and(is_space) {
            self.pos += 1;
        }
    }

    /// The length of the character at `i`, which starts one.
    fn char_len(&self, i: usize) -> usize {
        self.s[i..].chars().next().map_or(1, char::len_utf8)
    }

    /// The end of `pat`, if it comes at or after `from`, or else the end
    /// of the text.
    fn until(&self, from: usize, pat: &str) -> usize {
        self.s[from..]
            .find(pat)
            .map_or(self.b.len(), |i| from + i + pat.len())
    }

    /// The first byte at or after `from` that is in `set`, or the end of
    /// the text.
    fn next_of(&self, from: usize, set: &[u8]) -> usize {
        self.b[from..]
            .iter()
            .position(|c| set.contains(c))
            .map_or(self.b.len(), |i| from + i)
    }

    /// The word at `i`, and where it ends.
    fn word(&self, i: usize) -> Option<(Word, usize)> {
        let mut lex = Word::lexer(self.s.get(i..)?);
        match lex.next() {
            Some(Ok(w)) => Some((w, i + lex.span().end)),
            _ => None,
        }
    }

    /// The end of the name at `i`.
    fn name(&self, i: usize) -> Option<usize> {
        match self.word(i) {
            Some((Word::Name, e)) => Some(e),
            _ => None,
        }
    }

    /// The end of the reference at `i`: `&name;`, `&#38;` or `&#x26;`
    /// after a `&`, or `%name;` after a `%`.
    fn reference_end(&self, i: usize) -> Option<usize> {
        let e = match self.at(i)? {
            b'&' if self.at(i + 1) == Some(b'#') => {
                let hex = self.at(i + 2) == Some(b'x');
                let from = if hex { i + 3 } else { i + 2 };
                let n = self.b[from.min(self.b.len())..]
                    .iter()
                    .take_while(|c| {
                        if hex {
                            c.is_ascii_hexdigit()
                        } else {
                            c.is_ascii_digit()
                        }
                    })
                    .count();
                if n == 0 {
                    return None;
                }
                from + n
            }
            b'&' | b'%' => self.name(i + 1)?,
            _ => return None,
        };
        (self.at(e) == Some(b';')).then_some(e + 1)
    }

    /// The declaration that starts at `i` with `<!` and its keyword, and
    /// the end of the keyword.
    fn decl_open(&self, i: usize) -> Option<(Decl, usize)> {
        if !self.starts(i, "<!") {
            return None;
        }
        let e = self.name(i + 2)?;
        let d = match &self.s[i + 2..e] {
            "DOCTYPE" => Decl::Doctype,
            "ELEMENT" => Decl::Element,
            "ATTLIST" => Decl::Attlist,
            "ENTITY" => Decl::Entity,
            "NOTATION" => Decl::Notation,
            _ => return None,
        };
        Some((d, e))
    }

    /// A document's content, and its prolog and the markup after its
    /// root, which read the same way here.
    fn content(&mut self) {
        while let Some(c) = self.at(self.pos) {
            match c {
                b'<' => self.markup(),
                b'&' => match self.reference_end(self.pos) {
                    Some(e) => {
                        self.push(self.pos, e, Kind::Escape);
                        self.pos = e;
                    }
                    None => self.pos += 1,
                },
                _ => self.pos = self.next_of(self.pos, b"<&"),
            }
        }
    }

    /// Markup at a `<` in content. A `<` that doesn't start any is plain.
    fn markup(&mut self) {
        let p = self.pos;
        if self.starts(p, "<!--") {
            self.comment();
        } else if self.starts(p, "<![CDATA[") {
            let e = self.until(p + 9, "]]>");
            self.push(p, e, Kind::String);
            self.pos = e;
        } else if self.starts(p, "<?") {
            self.pi();
        } else if let Some((d, e)) = self.decl_open(p) {
            // Only a DOCTYPE belongs here, but other declarations are
            // read as they would be in a DTD.
            self.declaration(d, e, true);
        } else if self.starts(p, "</")
            && let Some(e) = self.name(p + 2)
        {
            self.end_tag(e);
        } else if let Some(e) = self.name(p + 1) {
            self.start_tag(e);
        } else {
            self.pos += 1;
        }
    }

    /// A comment, which ends at the first `-->`, or with the text.
    fn comment(&mut self) {
        let p = self.pos;
        let e = self.until(p + 4, "-->");
        self.push(p, e, Kind::Comment);
        self.pos = e;
    }

    /// A processing instruction, whose target is a keyword. What follows
    /// the target is up to the program that it's for, so it's plain,
    /// except in the XML declaration.
    fn pi(&mut self) {
        let p = self.pos;
        self.push(p, p + 2, Kind::Punctuation);
        self.pos = p + 2;
        if let Some(e) = self.name(self.pos) {
            self.push(self.pos, e, Kind::Keyword);
            let xml = &self.s[self.pos..e] == "xml";
            self.pos = e;
            if xml && (self.at(e).is_some_and(is_space) || self.starts(e, "?>")) {
                self.xml_decl();
                return;
            }
        }
        match self.s[self.pos..].find("?>") {
            Some(i) => {
                let q = self.pos + i;
                self.push(q, q + 2, Kind::Punctuation);
                self.pos = q + 2;
            }
            None => self.pos = self.b.len(),
        }
    }

    /// The rest of the XML declaration, or the text declaration of an
    /// external entity, after `<?xml`. Its pseudo-attributes, such as
    /// `version="1.0"`, get the colors of attributes.
    fn xml_decl(&mut self) {
        let end = self.s[self.pos..]
            .find("?>")
            .map_or(self.b.len(), |i| self.pos + i);
        while self.pos < end {
            let p = self.pos;
            match self.b[p] {
                c if is_space(c) => self.pos += 1,
                b'=' => {
                    self.push(p, p + 1, Kind::Punctuation);
                    self.pos += 1;
                }
                q @ (b'"' | b'\'') => {
                    let e = self.b[p + 1..end]
                        .iter()
                        .position(|&c| c == q)
                        .map_or(end, |i| p + 1 + i + 1);
                    self.push(p, e, Kind::String);
                    self.pos = e;
                }
                _ => match self.name(p) {
                    Some(e) if e <= end => {
                        self.push(p, e, Kind::Attribute);
                        self.pos = e;
                    }
                    _ => self.pos += self.char_len(p),
                },
            }
        }
        if self.starts(end, "?>") {
            self.push(end, end + 2, Kind::Punctuation);
            self.pos = end + 2;
        } else {
            self.pos = end;
        }
    }

    /// A start tag or an empty-element tag, whose name ends at `e`.
    fn start_tag(&mut self, e: usize) {
        let p = self.pos;
        self.push(p, p + 1, Kind::Punctuation);
        self.push(p + 1, e, Kind::Keyword);
        self.pos = e;
        loop {
            self.space();
            let p = self.pos;
            let Some(c) = self.at(p) else {
                return;
            };
            match c {
                b'>' => {
                    self.push(p, p + 1, Kind::Punctuation);
                    self.pos += 1;
                    return;
                }
                b'/' if self.at(p + 1) == Some(b'>') => {
                    self.push(p, p + 2, Kind::Punctuation);
                    self.pos += 2;
                    return;
                }
                // A tag without its end, and new markup.
                b'<' => return,
                b'=' => {
                    self.push(p, p + 1, Kind::Punctuation);
                    self.pos += 1;
                }
                b'"' | b'\'' => {
                    if !self.att_value() {
                        return;
                    }
                }
                _ => match self.word(p) {
                    Some((Word::Name, e)) => {
                        self.push(p, e, Kind::Attribute);
                        self.pos = e;
                    }
                    Some((Word::Nmtoken, e)) => self.pos = e,
                    None => self.pos += self.char_len(p),
                },
            }
        }
    }

    /// An attribute's value in quotes, and the references in it. A `<`
    /// can't be in a value, so the value ends before one, as if its
    /// closing quote were missing. That keeps a missing quote from
    /// changing the colors of the tags after it. Returns whether the
    /// value ended with its quote.
    fn att_value(&mut self) -> bool {
        let p = self.pos;
        let q = self.b[p];
        let mut start = p;
        let mut i = p + 1;
        loop {
            match self.at(i) {
                Some(c) if c == q => {
                    self.push(start, i + 1, Kind::String);
                    self.pos = i + 1;
                    return true;
                }
                None | Some(b'<') => {
                    self.push(start, i, Kind::String);
                    self.pos = i;
                    return false;
                }
                Some(b'&') => match self.reference_end(i) {
                    Some(e) => {
                        self.push(start, i, Kind::String);
                        self.push(i, e, Kind::Escape);
                        start = e;
                        i = e;
                    }
                    None => i += 1,
                },
                _ => i += 1,
            }
        }
    }

    /// An end tag, whose name ends at `e`.
    fn end_tag(&mut self, e: usize) {
        let p = self.pos;
        self.push(p, p + 2, Kind::Punctuation);
        self.push(p + 2, e, Kind::Keyword);
        self.pos = e;
        self.space();
        if self.at(self.pos) == Some(b'>') {
            self.push(self.pos, self.pos + 1, Kind::Punctuation);
            self.pos += 1;
        }
    }

    /// The declarations of a DTD's internal subset (`internal`) or
    /// external subset, up to the `]` that ends an internal one.
    fn subset(&mut self, internal: bool) -> End {
        // The included conditional sections that are open.
        let mut open = 0usize;
        loop {
            let p = self.pos;
            let Some(c) = self.at(p) else {
                return End::Eof;
            };
            match c {
                b'<' => {
                    if self.starts(p, "<!--") {
                        self.comment();
                    } else if self.starts(p, "<?") {
                        self.pi();
                    } else if self.starts(p, "<![") {
                        if self.cond_sect() {
                            open += 1;
                        }
                    } else if let Some((d, e)) = self.decl_open(p) {
                        self.declaration(d, e, false);
                    } else if self.name(p + 1).is_some()
                        || (self.starts(p, "</") && self.name(p + 2).is_some())
                    {
                        return End::Tag;
                    } else {
                        self.pos += 1;
                    }
                }
                b']' if open > 0 && self.starts(p, "]]>") => {
                    self.push(p, p + 3, Kind::Punctuation);
                    self.pos += 3;
                    open -= 1;
                }
                b']' if internal => return End::Bracket,
                b'%' => match self.reference_end(p) {
                    Some(e) => {
                        self.push(p, e, Kind::Escape);
                        self.pos = e;
                    }
                    None => self.pos += 1,
                },
                _ => self.pos = self.next_of(p + 1, b"<]%"),
            }
        }
    }

    /// The start of a conditional section, as in `<![INCLUDE[` or
    /// `<![%draft;[`, and the whole of an ignored one. Returns whether it
    /// opened an included section, which a `]]>` closes later.
    fn cond_sect(&mut self) -> bool {
        let p = self.pos;
        self.push(p, p + 3, Kind::Punctuation);
        self.pos = p + 3;
        self.space();
        let q = self.pos;
        let ignore = if self.at(q) == Some(b'%')
            && let Some(e) = self.reference_end(q)
        {
            self.push(q, e, Kind::Escape);
            self.pos = e;
            // An entity that we can't find is most likely `INCLUDE`.
            self.entities
                .get(&self.s[q + 1..e - 1])
                .and_then(Option::as_deref)
                .is_some_and(|v| v.trim_matches([' ', '\t', '\r', '\n']) == "IGNORE")
        } else if let Some(e) = self.name(q)
            && let Some(ignore) = match &self.s[q..e] {
                "INCLUDE" => Some(false),
                "IGNORE" => Some(true),
                _ => None,
            }
        {
            self.push(q, e, Kind::Keyword);
            self.pos = e;
            ignore
        } else {
            return false;
        };
        self.space();
        if self.at(self.pos) != Some(b'[') {
            return false;
        }
        self.push(self.pos, self.pos + 1, Kind::Punctuation);
        self.pos += 1;
        if !ignore {
            return true;
        }
        // An ignored section is like a comment, and ends at the `]]>`
        // that matches its start. Sections inside it nest.
        let start = self.pos;
        let mut depth = 0usize;
        let mut i = start;
        loop {
            i = self.next_of(i, b"<]");
            if i == self.b.len() {
                self.push(start, i, Kind::Comment);
                self.pos = i;
                return false;
            }
            if self.starts(i, "<![") {
                depth += 1;
                i += 3;
            } else if self.starts(i, "]]>") {
                if depth == 0 {
                    self.push(start, i, Kind::Comment);
                    self.push(i, i + 3, Kind::Punctuation);
                    self.pos = i + 3;
                    return false;
                }
                depth -= 1;
                i += 3;
            } else {
                i += 1;
            }
        }
    }

    /// A markup declaration, whose keyword ends at `kw`. A DOCTYPE in
    /// content (`top`) can hold an internal subset.
    fn declaration(&mut self, d: Decl, kw: usize, top: bool) {
        let p = self.pos;
        self.push(p, p + 2, Kind::Punctuation);
        self.push(p + 2, kw, Kind::Keyword);
        self.pos = kw;
        // The names seen outside parentheses, for the declarations whose
        // first name is the one they declare.
        let mut names = 0usize;
        let mut depth = 0usize;
        let mut att = Att::Element;
        let mut ent = Ent::Name;
        // Whether this declares a parameter entity, and its name.
        let mut pe = false;
        let mut declared: Option<&'a str> = None;
        // Whether a parameter-entity reference came last.
        let mut was_ref = false;
        loop {
            self.space();
            let p = self.pos;
            let Some(c) = self.at(p) else {
                return;
            };
            let after_ref = std::mem::take(&mut was_ref);
            match c {
                b'>' => {
                    self.push(p, p + 1, Kind::Punctuation);
                    self.pos += 1;
                    if let Some(name) = declared {
                        self.entities.entry(name).or_insert(None);
                    }
                    return;
                }
                // A declaration without its `>`, and new markup.
                b'<' => return,
                b'[' if d == Decl::Doctype && top => {
                    self.push(p, p + 1, Kind::Punctuation);
                    self.pos += 1;
                    match self.subset(true) {
                        End::Bracket => {
                            self.push(self.pos, self.pos + 1, Kind::Punctuation);
                            self.pos += 1;
                        }
                        End::Tag | End::Eof => return,
                    }
                }
                b'%' => match self.reference_end(p) {
                    Some(e) => {
                        self.push(p, e, Kind::Escape);
                        self.pos = e;
                        was_ref = true;
                        // A reference where the declaration names what it
                        // declares most likely stands for that name.
                        if depth == 0 {
                            match d {
                                Decl::Element | Decl::Doctype | Decl::Notation if names == 0 => {
                                    names = 1;
                                }
                                Decl::Attlist if att == Att::Element => att = Att::Name,
                                Decl::Entity if ent == Ent::Name => ent = Ent::Value,
                                _ => {}
                            }
                        }
                    }
                    None => {
                        // The `%` of a parameter entity's declaration.
                        self.push(p, p + 1, Kind::Punctuation);
                        self.pos += 1;
                        if d == Decl::Entity && ent == Ent::Name {
                            pe = true;
                        }
                    }
                },
                b'"' | b'\'' => {
                    let refs = match d {
                        Decl::Attlist => {
                            att = Att::Name;
                            Refs::General
                        }
                        Decl::Entity if ent == Ent::Value => {
                            ent = Ent::Done;
                            Refs::All
                        }
                        _ => Refs::None,
                    };
                    let e = self.literal(refs);
                    if refs == Refs::All
                        && let Some(name) = declared.take()
                    {
                        let end = if e > p + 1 && self.b[e - 1] == c {
                            e - 1
                        } else {
                            e
                        };
                        let value = self.expand(p + 1, end);
                        self.entities.entry(name).or_insert(value);
                    }
                }
                b'#' => match self.name(p + 1) {
                    Some(e) => {
                        self.push(p, e, Kind::Keyword);
                        self.pos = e;
                        if d == Decl::Attlist {
                            match &self.s[p + 1..e] {
                                "REQUIRED" | "IMPLIED" => att = Att::Name,
                                "FIXED" => att = Att::Default,
                                _ => {}
                            }
                        }
                    }
                    None => self.pos += 1,
                },
                b'(' | b')' | b'|' | b',' => {
                    self.push(p, p + 1, Kind::Punctuation);
                    self.pos += 1;
                    if c == b'(' {
                        depth += 1;
                    } else if c == b')' {
                        depth = depth.saturating_sub(1);
                        if d == Decl::Attlist && depth == 0 && att == Att::Type {
                            att = Att::Default;
                        }
                    }
                }
                b'?' | b'*' | b'+' => {
                    self.push(p, p + 1, Kind::Operator);
                    self.pos += 1;
                }
                _ => match self.word(p) {
                    Some((_, e)) => {
                        let s = self.s;
                        let w = &s[p..e];
                        let keyword = depth == 0
                            && match d {
                                Decl::Element => {
                                    names += 1;
                                    names > 1 && matches!(w, "EMPTY" | "ANY")
                                }
                                Decl::Doctype | Decl::Notation => {
                                    names += 1;
                                    names > 1 && matches!(w, "SYSTEM" | "PUBLIC")
                                }
                                Decl::Attlist => attlist_word(&mut att, w, after_ref),
                                Decl::Entity => {
                                    if ent == Ent::Name && pe {
                                        declared = Some(w);
                                    }
                                    entity_word(&mut ent, w)
                                }
                            };
                        let kind = if keyword {
                            Kind::Keyword
                        } else {
                            Kind::Identifier
                        };
                        self.push(p, e, kind);
                        self.pos = e;
                    }
                    None => self.pos += self.char_len(p),
                },
            }
        }
    }

    /// The value of an entity whose literal holds the text from `from` to
    /// `to`, with each reference to a parameter entity replaced by its
    /// value, if we know them all. We only need short values, so a long
    /// one is unknown too.
    fn expand(&self, from: usize, to: usize) -> Option<String> {
        let mut out = String::new();
        let mut i = from;
        while i < to {
            if self.b[i] == b'%'
                && let Some(e) = self.reference_end(i)
                && e <= to
            {
                out.push_str(self.entities.get(&self.s[i + 1..e - 1])?.as_deref()?);
                i = e;
            } else {
                let n = self.char_len(i);
                out.push_str(&self.s[i..i + n]);
                i += n;
            }
            if out.len() > 64 {
                return None;
            }
        }
        Some(out)
    }

    /// A literal in a declaration, which ends at its closing quote, or
    /// with the text, and the references it can hold. Returns its end.
    fn literal(&mut self, refs: Refs) -> usize {
        let p = self.pos;
        let q = self.b[p];
        let close = self.b[p + 1..]
            .iter()
            .position(|&c| c == q)
            .map_or(self.b.len(), |i| p + 1 + i + 1);
        let mut start = p;
        let mut i = p + 1;
        while i < close {
            let c = self.b[i];
            if ((c == b'&' && refs != Refs::None) || (c == b'%' && refs == Refs::All))
                && let Some(e) = self.reference_end(i)
                && e <= close
            {
                self.push(start, i, Kind::String);
                self.push(i, e, Kind::Escape);
                start = e;
                i = e;
                continue;
            }
            i += 1;
        }
        self.push(start, close, Kind::String);
        self.pos = close;
        close
    }
}

/// The types of attributes, other than `NOTATION`.
fn is_type(w: &str) -> bool {
    matches!(
        w,
        "CDATA" | "ID" | "IDREF" | "IDREFS" | "ENTITY" | "ENTITIES" | "NMTOKEN" | "NMTOKENS"
    )
}

/// Whether a word outside parentheses in an attribute list declaration
/// is a keyword, and the state after it. After a parameter-entity
/// reference, which could stand for an attribute's name, a type is a
/// type.
fn attlist_word(att: &mut Att, w: &str, after_ref: bool) -> bool {
    match *att {
        Att::Element => {
            *att = Att::Name;
            false
        }
        Att::Name | Att::Default if !(after_ref && (is_type(w) || w == "NOTATION")) => {
            *att = Att::Type;
            false
        }
        _ if w == "NOTATION" => {
            // Its parentheses hold the names of notations.
            *att = Att::Type;
            true
        }
        _ => {
            *att = Att::Default;
            is_type(w)
        }
    }
}

/// Whether a word outside parentheses in an entity declaration is a
/// keyword, and the state after it.
fn entity_word(ent: &mut Ent, w: &str) -> bool {
    match *ent {
        Ent::Name => {
            *ent = Ent::Value;
            false
        }
        Ent::Value if matches!(w, "SYSTEM" | "PUBLIC") => {
            *ent = Ent::External;
            true
        }
        Ent::External if w == "NDATA" => {
            *ent = Ent::Notation;
            true
        }
        Ent::Notation => {
            *ent = Ent::Done;
            false
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lexed(text: &str, lang: Language) -> Tokens {
        let mut out = Tokens::default();
        lex(text, lang, &mut out);
        out
    }

    /// Each token but the identifiers, as its text and kind. Tokens of
    /// the same kind with nothing between them come out as one.
    fn tokens(text: &str) -> Vec<(&str, Kind)> {
        lexed(text, Language::Xml).colored(text)
    }

    fn dtd_tokens(text: &str) -> Vec<(&str, Kind)> {
        lexed(text, Language::Dtd).colored(text)
    }

    fn kinds_of(text: &str, kind: Kind) -> Vec<&str> {
        tokens(text)
            .into_iter()
            .filter(|&(_, k)| k == kind)
            .map(|(t, _)| t)
            .collect()
    }

    fn identifiers(text: &str, lang: Language) -> Vec<&str> {
        lexed(text, lang).identifiers(text)
    }

    #[test]
    fn lexes_elements() {
        use Kind::*;
        let text = "<a:b x='1' xmlns:a=\"u&amp;v\">t &lt; &#x3C;&#60;</a:b ><c/>";
        assert_eq!(
            tokens(text),
            [
                ("<", Punctuation),
                ("a:b", Keyword),
                ("x", Attribute),
                ("=", Punctuation),
                ("'1'", String),
                ("xmlns:a", Attribute),
                ("=", Punctuation),
                ("\"u", String),
                ("&amp;", Escape),
                ("v\"", String),
                (">", Punctuation),
                ("&lt;", Escape),
                ("&#x3C;&#60;", Escape),
                ("</", Punctuation),
                ("a:b", Keyword),
                ("><", Punctuation),
                ("c", Keyword),
                ("/>", Punctuation),
            ]
        );
        assert!(identifiers(text, Language::Xml).is_empty());
    }

    #[test]
    fn marks_plain_identifiers() {
        // Only names in declarations are identifiers.
        let text = "<!DOCTYPE r [<!ELEMENT r (a|b:c)*><!ATTLIST r x CDATA #IMPLIED>\n\
            <!ENTITY e SYSTEM 'e.png' NDATA png><!NOTATION png SYSTEM 'p'>]>\n\
            <r x='&e;'><a/></r>";
        assert_eq!(
            identifiers(text, Language::Xml),
            ["r", "r", "a", "b:c", "r", "x", "e", "png", "png"]
        );
    }

    #[test]
    fn names_take_the_fifth_editions_characters() {
        // `·` and combining marks can't start a name, but can go on with
        // one, and so can characters outside the BMP.
        assert_eq!(
            kinds_of("<é·\u{301}𐀀 ñ-1.x='' />", Kind::Keyword),
            ["é·\u{301}𐀀"]
        );
        assert_eq!(kinds_of("<é ñ-1.x='' />", Kind::Attribute), ["ñ-1.x"]);
        assert_eq!(tokens("<·a> <1a> < a>"), []);
        // `×` (U+D7) ends a name, as does `\u{37E}`, a Greek question mark.
        assert_eq!(kinds_of("<a×b>", Kind::Keyword), ["a"]);
        assert_eq!(kinds_of("<a\u{37E}b>", Kind::Keyword), ["a"]);
    }

    #[test]
    fn references() {
        use Kind::*;
        // Only complete references are escapes.
        assert_eq!(
            tokens("&a; &#x1f; &#9; & &a &#; &#x; &#X1; &#xg; &1;"),
            [("&a;", Escape), ("&#x1f;", Escape), ("&#9;", Escape)]
        );
        // A `%` is plain in content.
        assert_eq!(tokens("<a>%b;</a>").len(), 6);
    }

    #[test]
    fn comments_cdata_and_pis() {
        use Kind::*;
        assert_eq!(
            tokens("<!-- a -- <b> --><![CDATA[<x>]]]]>&a;<?pi a=\"b\" ?><?x?>"),
            [
                ("<!-- a -- <b> -->", Comment),
                ("<![CDATA[<x>]]]]>", String),
                ("&a;", Escape),
                ("<?", Punctuation),
                ("pi", Keyword),
                ("?><?", Punctuation),
                ("x", Keyword),
                ("?>", Punctuation),
            ]
        );
        // Without their ends, they go on to the end of the text.
        assert_eq!(tokens("<!-- a\n<b>"), [("<!-- a\n<b>", Comment)]);
        assert_eq!(tokens("<![CDATA[ a\n<b>"), [("<![CDATA[ a\n<b>", String)]);
        assert_eq!(tokens("<?a b\n<c>"), [("<?", Punctuation), ("a", Keyword)]);
    }

    #[test]
    fn xml_declarations() {
        use Kind::*;
        let text = "\u{FEFF}<?xml version=\"1.0\" encoding='UTF-8'\n standalone = \"yes\"?>\n<a/>";
        assert_eq!(
            tokens(text),
            [
                ("<?", Punctuation),
                ("xml", Keyword),
                ("version", Attribute),
                ("=", Punctuation),
                ("\"1.0\"", String),
                ("encoding", Attribute),
                ("=", Punctuation),
                ("'UTF-8'", String),
                ("standalone", Attribute),
                ("=", Punctuation),
                ("\"yes\"", String),
                ("?>", Punctuation),
                ("<", Punctuation),
                ("a", Keyword),
                ("/>", Punctuation),
            ]
        );
        // Other targets that start with `xml` are other instructions.
        assert_eq!(
            tokens("<?xml-stylesheet href=\"a.css\"?>"),
            [
                ("<?", Punctuation),
                ("xml-stylesheet", Keyword),
                ("?>", Punctuation)
            ]
        );
        // A value without its quote ends with the declaration.
        assert_eq!(
            tokens("<?xml version=\"1.0?><a/>")[4..6],
            [("\"1.0", String), ("?><", Punctuation)]
        );
    }

    #[test]
    fn broken_tags_end_at_the_next_markup() {
        use Kind::*;
        // A value can't hold a `<`, so it ends before one, and the tag
        // after it keeps its colors.
        assert_eq!(
            tokens("<a b=\"c>d</a>")[4..],
            [
                ("\"c>d", String),
                ("</", Punctuation),
                ("a", Keyword),
                (">", Punctuation),
            ]
        );
        assert_eq!(
            tokens("<a b='1 < 2'>"),
            [
                ("<", Punctuation),
                ("a", Keyword),
                ("b", Attribute),
                ("=", Punctuation),
                ("'1 ", String),
            ]
        );
        assert_eq!(
            tokens("<a b <c>")[2..],
            [
                ("b", Attribute),
                ("<", Punctuation),
                ("c", Keyword),
                (">", Punctuation)
            ]
        );
        // Words that aren't names, and stray characters, are plain.
        assert_eq!(
            tokens("<a 1b / c=d>"),
            [
                ("<", Punctuation),
                ("a", Keyword),
                ("c", Attribute),
                ("=", Punctuation),
                ("d", Attribute),
                (">", Punctuation),
            ]
        );
        assert_eq!(tokens("</ a> </>"), []);
        assert_eq!(tokens("</a b>"), [("</", Punctuation), ("a", Keyword)]);
    }

    #[test]
    fn doctypes() {
        use Kind::*;
        let text = "<!DOCTYPE html PUBLIC \"-//W3C//DTD XHTML 1.0 Strict//EN\" 'x.dtd' [\n\
            <!ENTITY % e \"a %p; &#38;\">\n\
            %e;\n\
            ]>\n<html/>";
        assert_eq!(
            tokens(text),
            [
                ("<!", Punctuation),
                ("DOCTYPE", Keyword),
                ("PUBLIC", Keyword),
                ("\"-//W3C//DTD XHTML 1.0 Strict//EN\"", String),
                ("'x.dtd'", String),
                ("[", Punctuation),
                ("<!", Punctuation),
                ("ENTITY", Keyword),
                ("%", Punctuation),
                ("\"a ", String),
                ("%p;", Escape),
                (" ", String),
                ("&#38;", Escape),
                ("\"", String),
                (">", Punctuation),
                ("%e;", Escape),
                ("]>", Punctuation),
                ("<", Punctuation),
                ("html", Keyword),
                ("/>", Punctuation),
            ]
        );
        assert_eq!(identifiers(text, Language::Xml), ["html", "e"]);
        // A tag ends an internal subset that doesn't end.
        assert_eq!(
            tokens("<!DOCTYPE a [ <!ELEMENT a ANY>\n<a>")[7..],
            [("<", Punctuation), ("a", Keyword), (">", Punctuation)]
        );
    }

    #[test]
    fn element_declarations() {
        use Kind::*;
        let text = "<!ELEMENT a (#PCDATA|b|c:d)*><!ELEMENT b ((c,d?)+|e*)><!ELEMENT c EMPTY>\
            <!ELEMENT EMPTY ANY>";
        assert_eq!(
            kinds_of(text, Keyword),
            [
                "ELEMENT", "#PCDATA", "ELEMENT", "ELEMENT", "EMPTY", "ELEMENT", "ANY"
            ]
        );
        assert_eq!(kinds_of(text, Operator), ["*", "?", "+", "*"]);
        assert_eq!(
            identifiers(text, Language::Xml),
            ["a", "b", "c:d", "b", "c", "d", "e", "c", "EMPTY"]
        );
    }

    #[test]
    fn attribute_list_declarations() {
        use Kind::*;
        let text = "<!ATTLIST a ID ID #REQUIRED CDATA CDATA #IMPLIED\n\
            n NOTATION (x|y) 'x' e (1|-b) #FIXED \"&a;\" t NMTOKENS #IMPLIED>";
        assert_eq!(
            kinds_of(text, Keyword),
            [
                "ATTLIST",
                "ID",
                "#REQUIRED",
                "CDATA",
                "#IMPLIED",
                "NOTATION",
                "#FIXED",
                "NMTOKENS",
                "#IMPLIED"
            ]
        );
        assert_eq!(kinds_of(text, Escape), ["&a;"]);
        assert_eq!(
            identifiers(text, Language::Xml),
            ["a", "ID", "CDATA", "n", "x", "y", "e", "1", "-b", "t"]
        );
        // References stand for names or types.
        let text = "<!ATTLIST %a.qname; %attrs; href %URI; #IMPLIED %b; CDATA #IMPLIED>";
        assert_eq!(identifiers(text, Language::Xml), ["href"]);
        assert_eq!(
            kinds_of(text, Keyword),
            ["ATTLIST", "#IMPLIED", "CDATA", "#IMPLIED"]
        );
    }

    #[test]
    fn entity_and_notation_declarations() {
        use Kind::*;
        let text = "<!ENTITY a SYSTEM \"a&b%c;.gif\" NDATA gif><!ENTITY SYSTEM 'x'>\
            <!NOTATION gif PUBLIC 'GIF'><!ENTITY % p PUBLIC \"-//A\" \"b\">";
        assert_eq!(
            kinds_of(text, Keyword),
            [
                "ENTITY", "SYSTEM", "NDATA", "ENTITY", "NOTATION", "PUBLIC", "ENTITY", "PUBLIC"
            ]
        );
        assert!(kinds_of(text, Escape).is_empty());
        assert_eq!(
            identifiers(text, Language::Xml),
            ["a", "gif", "SYSTEM", "gif", "p"]
        );
    }

    #[test]
    fn external_subsets() {
        use Kind::*;
        let text = "<?xml encoding=\"UTF-8\"?>\n\
            <!ENTITY % draft 'IGNORE'>\n\
            <![%draft;[ <!ELEMENT a ANY> <![ x [ ]]> ]]>\n\
            <![ INCLUDE [ <!ELEMENT b EMPTY> ]]>\n\
            %mod;";
        assert_eq!(
            dtd_tokens(text),
            [
                ("<?", Punctuation),
                ("xml", Keyword),
                ("encoding", Attribute),
                ("=", Punctuation),
                ("\"UTF-8\"", String),
                ("?>", Punctuation),
                ("<!", Punctuation),
                ("ENTITY", Keyword),
                ("%", Punctuation),
                ("'IGNORE'", String),
                (">", Punctuation),
                ("<![", Punctuation),
                ("%draft;", Escape),
                ("[", Punctuation),
                (" <!ELEMENT a ANY> <![ x [ ]]> ", Comment),
                ("]]>", Punctuation),
                ("<![", Punctuation),
                ("INCLUDE", Keyword),
                ("[", Punctuation),
                ("<!", Punctuation),
                ("ELEMENT", Keyword),
                ("EMPTY", Keyword),
                (">", Punctuation),
                ("]]>", Punctuation),
                ("%mod;", Escape),
            ]
        );
        assert_eq!(identifiers(text, Language::Dtd), ["draft", "b"]);
        // Only the first declaration of an entity counts, and one we
        // don't know is included. References in values are replaced.
        let text = "<!ENTITY % a 'INCLUDE'><!ENTITY % a 'IGNORE'>\
            <![%a;[<!ELEMENT a ANY>]]><![%b;[<!ELEMENT b ANY>]]>\
            <!ENTITY % i 'IG'><!ENTITY % c '%i;NORE'><![%c;[<!ELEMENT c ANY>]]>";
        assert_eq!(
            identifiers(text, Language::Dtd),
            ["a", "a", "a", "b", "i", "c"]
        );
        // An entity's value can hold markup, which isn't markup here.
        assert_eq!(
            dtd_tokens("<!ENTITY a '<b>'><b>"),
            [
                ("<!", Punctuation),
                ("ENTITY", Keyword),
                ("'<b>'", String),
                ("><", Punctuation),
                ("b", Keyword),
                (">", Punctuation)
            ]
        );
    }

    #[test]
    fn broken_declarations_end_at_the_next_markup() {
        use Kind::*;
        assert_eq!(
            dtd_tokens("<!ELEMENT a (b\n<!ATTLIST a b CDATA #IMPLIED>"),
            [
                ("<!", Punctuation),
                ("ELEMENT", Keyword),
                ("(", Punctuation),
                ("<!", Punctuation),
                ("ATTLIST", Keyword),
                ("CDATA", Keyword),
                ("#IMPLIED", Keyword),
                (">", Punctuation),
            ]
        );
        // `]]>` only closes an open section, and `]` is plain outside an
        // internal subset.
        assert_eq!(dtd_tokens("]]> ] <!FOO>"), []);
        // A DOCTYPE in a subset doesn't open another.
        assert_eq!(
            tokens("<!DOCTYPE a [<!DOCTYPE b [ ]>]>"),
            [
                ("<!", Punctuation),
                ("DOCTYPE", Keyword),
                ("[<!", Punctuation),
                ("DOCTYPE", Keyword),
                (">]>", Punctuation),
            ]
        );
    }
}
