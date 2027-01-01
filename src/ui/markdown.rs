//! Commit messages and documents drawn as Markdown.
//!
//! The detail pane shows a commit's message the way Markdown would
//! render it: paragraphs are joined and wrapped again to the width of
//! the pane, lists and quotes get their markers and indents, and code,
//! emphasis and links get their styles. `design/diffs.md` explains the
//! choices ("Drawing the message as Markdown").
//!
//! Commit messages are often not written as Markdown, so a few things
//! stay as they were written. The trailers at the end, such as
//! `Signed-off-by:`, keep their lines. Link reference definitions, which
//! Markdown would hide, are shown as written. So are tables, other than
//! lining up their columns, and HTML.
//!
//! `document` draws whole documents the same way, for terdown, with what
//! documents need on top. It lists the differences.

use std::collections::HashMap;
use std::ops::Range;

use pulldown_cmark::{
    Alignment, BlockQuoteKind, CodeBlockKind, Event, HeadingLevel, LinkType, MetadataBlockKind,
    Options, Parser, Tag, TagEnd,
};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use crate::highlight::Language;
use crate::theme::{SyntaxColors, Theme};
use crate::ui::text::{cells, graphemes, width};

/// How many columns code blocks are indented by.
const CODE_INDENT: usize = 4;

/// The fewest columns a paragraph is wrapped to, however deep in lists
/// and quotes it is. Narrower than that, lines scroll sideways instead.
const MIN_WIDTH: usize = 16;

/// The tab width of commit messages, as `text::put` draws them.
const TAB: usize = 4;

/// The parts of a message: its subject, which is its first paragraph,
/// and its body, the rest after the blank lines.
pub fn split_message(message: &str) -> (String, &str) {
    let message = message.trim_end();
    let mut subject = Vec::new();
    let mut body = "";
    let mut at = 0;
    for line in message.split_inclusive('\n') {
        if line.trim().is_empty() {
            body = &message[at..];
            break;
        }
        subject.push(line.trim());
        at += line.len();
    }
    // Drop the blank lines before the body, but not the blanks that
    // indent its first line.
    while let Some((line, more)) = body.split_once('\n')
        && line.trim().is_empty()
    {
        body = more;
    }
    (subject.join(" "), body)
}

/// What the text is, which changes a few things about how it's drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flavor {
    /// A commit message, which was written to be read as text too.
    Message,
    /// A document, such as a README, which terdown shows.
    Document,
}

/// The styles that the parts of a message are drawn in.
#[derive(Clone, Copy)]
struct Styles<'a> {
    text: Style,
    dim: Style,
    code: Style,
    link: Style,
    heading: Style,
    syntax: SyntaxColors<'a>,
    theme: &'a Theme,
}

impl<'a> Styles<'a> {
    fn new(theme: &'a Theme, identifiers: bool, flavor: Flavor) -> Self {
        // A document's headings are its outline, so they get a color too.
        let heading = match flavor {
            Flavor::Message => theme.fg,
            Flavor::Document => theme.accent,
        };
        Styles {
            text: Style::default().fg(theme.fg),
            dim: Style::default().fg(theme.dim),
            code: Style::default().fg(theme.code()),
            link: Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::UNDERLINED),
            heading: Style::default().fg(heading).add_modifier(Modifier::BOLD),
            syntax: theme.syntax_colors(identifiers),
            theme,
        }
    }

    /// The color and the label of one of GitHub's alerts.
    fn alert(&self, kind: BlockQuoteKind) -> (Color, &'static str) {
        let t = self.theme;
        match kind {
            BlockQuoteKind::Note => (t.accent, "Note"),
            BlockQuoteKind::Tip => (t.ok, "Tip"),
            BlockQuoteKind::Important => (t.rename_fg, "Important"),
            BlockQuoteKind::Warning => (t.warn, "Warning"),
            BlockQuoteKind::Caution => (t.error, "Caution"),
        }
    }
}

/// The subject of a message, wrapped to `width` columns, or on one line
/// if `width` is 0. Only code spans, emphasis and links count in it. A
/// subject that Markdown would read as something else, such as a heading
/// or a list item, is drawn as it is.
pub fn subject(text: &str, width: usize, style: Style, theme: &Theme) -> Vec<Line<'static>> {
    let st = Styles::new(theme, false, Flavor::Message);
    let mut r = Renderer::new(text, width, st, Flavor::Message);
    r.base = style;
    let events: Vec<Event> = Parser::new_ext(text, options(Flavor::Message)).collect();
    let inline = matches!(events.first(), Some(Event::Start(Tag::Paragraph)))
        && matches!(events.last(), Some(Event::End(TagEnd::Paragraph)))
        && events[1..events.len() - 1].iter().all(|e| {
            !matches!(
                e,
                Event::Start(Tag::Paragraph) | Event::End(TagEnd::Paragraph)
            )
        });
    if inline {
        for e in events {
            r.event(e, 0..0);
        }
    } else {
        r.text(text);
        r.flush();
    }
    if r.out.is_empty() {
        r.out.push(Line::default());
    }
    r.out
}

/// A message's subject on one line of at most `max` columns, cut short
/// with `…` if it's longer, for lists of commits.
pub fn summary(text: &str, max: usize, style: Style, theme: &Theme) -> Line<'static> {
    // Most subjects have nothing for Markdown to do.
    let spans = if text.contains(['`', '*', '_', '[', '<', '&', '\\', '!']) {
        subject(text, 0, style, theme)
            .into_iter()
            .flat_map(|l| l.spans)
            .collect()
    } else {
        vec![Span::styled(text.to_string(), style)]
    };
    let total: usize = spans.iter().map(|s| width(&s.content, TAB)).sum();
    if total <= max {
        return Line::from(spans);
    }
    let mut out = Vec::new();
    let mut used = 0;
    let mut last = style;
    'spans: for s in spans {
        last = s.style;
        let mut kept = String::new();
        for c in cells(&s.content, TAB) {
            if used + c.width + 1 > max {
                if !kept.is_empty() {
                    out.push(Span::styled(kept, s.style));
                }
                break 'spans;
            }
            kept.push_str(c.text);
            used += c.width;
        }
        out.push(Span::styled(kept, s.style));
    }
    if max > 0 {
        out.push(Span::styled("…", last));
    }
    Line::from(out)
}

/// The body of a message, wrapped to `width` columns, or not wrapped if
/// `width` is 0. `identifiers` says whether code gets colors for its
/// names, as in diffs.
pub fn body(text: &str, width: usize, theme: &Theme, identifiers: bool) -> Vec<Line<'static>> {
    let st = Styles::new(theme, identifiers, Flavor::Message);
    let (text, trailers) = match trailers_start(text) {
        Some(at) => (&text[..at], &text[at..]),
        None => (text, ""),
    };
    let mut r = Renderer::new(text, width, st, Flavor::Message);
    let parser = Parser::new_ext(text, options(Flavor::Message));
    let mut defs: Vec<Range<usize>> = parser
        .reference_definitions()
        .iter()
        .map(|(_, d)| d.span.clone())
        .collect();
    defs.sort_by_key(|r| std::cmp::Reverse(r.start));
    for (e, range) in parser.into_offset_iter() {
        // Markdown leaves out link reference definitions. Show them where
        // they were, before the next block or the end of their list item.
        let before = match e {
            Event::Start(_) | Event::Rule => range.start,
            Event::End(TagEnd::Item) => range.end,
            _ => 0,
        };
        if !r.in_inline() && defs.last().is_some_and(|d| d.start < before) {
            r.flush();
            while let Some(d) = defs.pop_if(|d| d.start < before) {
                r.verbatim(d.start, &text[d], st.dim);
            }
        }
        r.event(e, range);
    }
    r.flush();
    while let Some(d) = defs.pop() {
        r.verbatim(d.start, &text[d], st.dim);
    }
    if !trailers.is_empty() {
        // The trailers come after a blank line.
        r.flush();
        if !r.out.is_empty() {
            r.blank();
        }
        for line in trailers.trim_end().lines() {
            let mut col = 0;
            let spans = match line.split_once(':') {
                Some((key, value)) if !line.starts_with([' ', '\t']) => vec![
                    Span::styled(expand_tabs(&format!("{key}:"), &mut col), st.dim),
                    Span::styled(expand_tabs(value, &mut col), st.text),
                ],
                _ => vec![Span::styled(expand_tabs(line, &mut col), st.text)],
            };
            r.emit(spans);
        }
    }
    r.out
}

/// A Markdown document drawn for reading, as terdown shows it.
#[derive(Debug, Default)]
pub struct Rendered {
    pub lines: Vec<Line<'static>>,
    /// For each line, the byte of the text where the block it belongs to
    /// starts, such as its paragraph or its list item.
    pub blocks: Vec<usize>,
    /// The lines that headings start on, in order, with their levels.
    pub headings: Vec<(usize, u8)>,
    /// For each heading, the anchor that a link names it by after a `#`,
    /// made as GitHub makes them (`slug`).
    pub anchors: Vec<String>,
    /// The links, in the order they come in the text.
    pub links: Vec<Link>,
    /// For each line, how many columns at its start the quote bars, list
    /// markers, heading marks and the indent of code take up, before its
    /// own text.
    pub prefixes: Vec<usize>,
    /// For each line, whether it goes on from the line before, which ran
    /// out of room.
    pub wrapped: Vec<Wrapped>,
}

/// A link in a document: where it goes, and where it's drawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    /// Where it goes, as written: a path or an address, which may end in
    /// `#` and the anchor of a heading.
    pub dest: String,
    /// Where its text and the address after it are drawn, in order: a
    /// line, and the columns on it. A link that wraps has a span on each
    /// of its lines, and one with no text has none.
    pub spans: Vec<(usize, Range<usize>)>,
}

/// Whether a line of a document goes on from the line before it, which
/// ran out of room. Search joins such lines up again, so it finds words
/// on both sides of a wrap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Wrapped {
    /// It starts a line of its own: the first line of a block, one after
    /// a hard break, or a line of code or of a table.
    #[default]
    No,
    /// The line wrapped where a space was, which the wrap took the place
    /// of.
    AtSpace,
    /// The line wrapped inside a word too long for a line.
    InWord,
}

/// A whole document, wrapped to `width` columns, or not wrapped if
/// `width` is 0. `identifiers` says whether code gets colors for its
/// names.
///
/// It's drawn as a message body is, except for what documents need:
///
/// - Headings are in the accent color, after `#` marks that give their
///   level, and a blank line always comes before and after them. That's
///   how a reader finds their way around a document, where a commit
///   message rarely has headings at all.
/// - Reference definitions are hidden, as Markdown hides them, so every
///   link but an autolink is followed by its address.
/// - `~~` strikes through, as on GitHub. A single `~` stays as it is.
/// - GitHub's alerts, such as `> [!NOTE]`, get a label and a color.
/// - Front matter, YAML between `---` lines or TOML between `+++`
///   lines at the very start, is drawn as code.
/// - HTML comments are hidden. Other HTML is still shown as written.
/// - The last paragraph isn't read as trailers.
pub fn document(text: &str, width: usize, theme: &Theme, identifiers: bool) -> Rendered {
    let st = Styles::new(theme, identifiers, Flavor::Document);
    let mut r = Renderer::new(text, width, st, Flavor::Document);
    for (e, range) in Parser::new_ext(text, options(Flavor::Document)).into_offset_iter() {
        r.event(e, range);
    }
    r.flush();
    Rendered {
        lines: r.out,
        blocks: r.blocks,
        headings: r.headings,
        anchors: r.anchors,
        links: r.targets,
        prefixes: r.prefixes,
        wrapped: r.wrapped,
    }
}

fn options(flavor: Flavor) -> Options {
    let both = Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS;
    match flavor {
        // Strikethrough is left out: GitHub's single tildes would strike
        // through the text between two paths such as `~/a` and `~/b`.
        Flavor::Message => both,
        // With subscripts, single tildes make one instead, which is drawn
        // as it was written, and only `~~` strikes through.
        Flavor::Document => {
            both | Options::ENABLE_STRIKETHROUGH
                | Options::ENABLE_SUBSCRIPT
                | Options::ENABLE_GFM
                | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS
                | Options::ENABLE_PLUSES_DELIMITED_METADATA_BLOCKS
        }
    }
}

/// Whether some HTML is only comments, which a document hides, as a
/// browser would.
fn only_comments(html: &str) -> bool {
    let mut rest = html.trim();
    while let Some(after) = rest.strip_prefix("<!--") {
        let Some(end) = after.find("-->") else {
            return false;
        };
        rest = after[end + 3..].trim_start();
    }
    rest.is_empty() && !html.trim().is_empty()
}

/// Where the trailers at the end of a message body start, if its last
/// paragraph is made of them: lines such as `Signed-off-by: A <a@b>`,
/// with lines that start with blanks going on from the one before, as
/// `git interpret-trailers` reads them.
fn trailers_start(body: &str) -> Option<usize> {
    let body = body.trim_end();
    let mut start = 0;
    let mut at = 0;
    for line in body.split_inclusive('\n') {
        at += line.len();
        if line.trim().is_empty() {
            start = at;
        }
    }
    let para = &body[start..];
    let mut lines = para.lines();
    let first = lines.next()?;
    let is_trailer = |l: &str| {
        l.starts_with("(cherry picked from commit ")
            || l.split_once(':').is_some_and(|(key, _)| {
                !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
    };
    (is_trailer(first) && lines.all(|l| l.starts_with([' ', '\t']) || is_trailer(l)))
        .then_some(start)
}

/// How many columns some spans take up.
fn spans_width(spans: &[Span]) -> usize {
    spans.iter().map(|s| width(&s.content, TAB)).sum()
}

/// Replace the tabs in `s` with spaces up to the next tab stop, counting
/// columns from `col`, which this moves on past `s`.
/// Characters that take up no columns stay, so that terdown can copy them.
fn expand_tabs(s: &str, col: &mut usize) -> String {
    let mut out = String::with_capacity(s.len());
    for c in graphemes(s, TAB, 0) {
        if c.text == "\t" {
            let n = TAB - *col % TAB;
            out.extend(std::iter::repeat_n(' ', n));
            *col += n;
        } else {
            out.push_str(c.text);
            *col += c.width;
        }
    }
    out
}

/// A piece of a paragraph, before it's wrapped. Text and spaces know the
/// link they are part of, if any, by its number in `Renderer::targets`.
#[derive(Debug, Clone)]
enum Piece {
    Text(String, Style, Option<usize>),
    /// Where the line may wrap. Spaces next to each other count as one.
    Space(Style, Option<usize>),
    /// A hard line break.
    Break,
}

/// A line being put together, which keeps count of its width and of
/// where the links on it are.
#[derive(Default)]
struct Parts {
    spans: Vec<Span<'static>>,
    /// Each link on the line, by its number, and its columns.
    links: Vec<(usize, Range<usize>)>,
    width: usize,
}

impl Parts {
    fn push(&mut self, span: Span<'static>, link: Option<usize>) {
        let w = width(&span.content, TAB);
        if let Some(id) = link.filter(|_| w > 0) {
            match self.links.last_mut() {
                Some((last, cols)) if *last == id && cols.end == self.width => cols.end += w,
                _ => self.links.push((id, self.width..self.width + w)),
            }
        }
        self.width += w;
        self.spans.push(span);
    }
}

/// A block that holds others, which puts something in front of each of
/// their lines.
#[derive(Debug)]
enum Container {
    /// A quote, with the style of its bar.
    Quote(Style),
    Item {
        /// The marker, until the item's first line takes it.
        marker: Option<String>,
        width: usize,
    },
}

#[derive(Debug, Default)]
struct Table {
    align: Vec<Alignment>,
    head: usize,
    rows: Vec<Vec<Cell>>,
}

/// A table's cell: its spans, with the link each one is part of.
type Cell = Vec<(Span<'static>, Option<usize>)>;

struct Renderer<'a> {
    width: usize,
    st: Styles<'a>,
    flavor: Flavor,
    /// The style of paragraph text, which inline styles are patched onto.
    base: Style,
    out: Vec<Line<'static>>,
    containers: Vec<Container>,
    /// The next number of each list, or `None` for a bullet list.
    lists: Vec<Option<u64>>,
    pieces: Vec<Piece>,
    styles: Vec<Style>,
    /// For each link, what to show after its text.
    links: Vec<Option<String>>,
    /// For each link or image being drawn, the link its text is part of:
    /// its own for a link, and the one around it, if any, for an image.
    open_links: Vec<Option<usize>>,
    /// The links so far, and where they are drawn.
    targets: Vec<Link>,
    /// The text of the heading being drawn, for its anchor.
    heading_text: Option<String>,
    /// The anchors of the headings so far, and how many times each one
    /// came up before (`slug`).
    anchors: Vec<String>,
    slugs: HashMap<String, usize>,
    /// The text being drawn, which says where the blank lines were.
    src: &'a str,
    /// Whether the last line drawn is a blank one.
    last_blank: bool,
    code: Option<(Option<Language>, String)>,
    html: Option<String>,
    table: Option<Table>,
    /// Where the block being drawn starts in the text.
    block: usize,
    /// For each line in `out`, where its block starts.
    blocks: Vec<usize>,
    /// The lines in `out` that headings start on, with their levels.
    headings: Vec<(usize, u8)>,
    /// For each line in `out`, the width of what `prefix` put in front.
    prefixes: Vec<usize>,
    /// For each line in `out`, whether it goes on from the one before.
    wrapped: Vec<Wrapped>,
    /// Whether the next block comes after a blank line even if the text
    /// has none, as one after a document's heading does.
    gap: bool,
}

impl<'a> Renderer<'a> {
    fn new(src: &'a str, width: usize, st: Styles<'a>, flavor: Flavor) -> Self {
        Renderer {
            src,
            last_blank: false,
            width,
            st,
            flavor,
            base: st.text,
            out: Vec::new(),
            containers: Vec::new(),
            lists: Vec::new(),
            pieces: Vec::new(),
            styles: Vec::new(),
            links: Vec::new(),
            open_links: Vec::new(),
            targets: Vec::new(),
            heading_text: None,
            anchors: Vec::new(),
            slugs: HashMap::new(),
            code: None,
            html: None,
            table: None,
            block: 0,
            blocks: Vec::new(),
            headings: Vec::new(),
            prefixes: Vec::new(),
            wrapped: Vec::new(),
            gap: false,
        }
    }

    fn style(&self) -> Style {
        self.styles.last().copied().unwrap_or(self.base)
    }

    fn push_style(&mut self, f: impl FnOnce(Style) -> Style) {
        let s = f(self.style());
        self.styles.push(s);
    }

    /// Whether the events are inside a code block, an HTML block or a
    /// table, whose text is gathered first.
    fn in_inline(&self) -> bool {
        self.code.is_some() || self.html.is_some() || self.table.is_some()
    }

    /// Add text to the paragraph, with a place to wrap at each blank.
    fn text(&mut self, s: &str) {
        self.styled_text(s, self.style());
    }

    fn styled_text(&mut self, s: &str, style: Style) {
        for (i, word) in s.split([' ', '\t', '\n']).enumerate() {
            if i > 0 {
                self.space(style);
            }
            if !word.is_empty() {
                self.piece(word, style);
            }
        }
    }

    /// The link that text drawn now is part of.
    fn link(&self) -> Option<usize> {
        self.open_links.iter().rev().find_map(|l| *l)
    }

    /// Add a piece of text, part of the link being drawn, if any.
    fn piece(&mut self, s: impl Into<String>, style: Style) {
        let link = self.link();
        self.pieces.push(Piece::Text(s.into(), style, link));
    }

    fn space(&mut self, style: Style) {
        let link = self.link();
        self.pieces.push(Piece::Space(style, link));
    }

    /// The columns that lines in the current containers have for text.
    fn avail(&self) -> usize {
        if self.width == 0 {
            return usize::MAX;
        }
        let used: usize = self
            .containers
            .iter()
            .map(|c| match c {
                Container::Quote(_) => 2,
                Container::Item { width, .. } => *width,
            })
            .sum();
        self.width.saturating_sub(used).max(MIN_WIDTH)
    }

    /// What goes in front of the next line: quote bars, and list markers
    /// or the blanks under them. A line that `takes` the markers is the
    /// first line of its items.
    fn prefix(&mut self, takes: bool) -> Vec<Span<'static>> {
        let mut spans = Vec::new();
        let mut pad = String::new();
        for c in &mut self.containers {
            match c {
                Container::Quote(bar) => {
                    if !pad.is_empty() {
                        spans.push(Span::raw(std::mem::take(&mut pad)));
                    }
                    spans.push(Span::styled("│ ", *bar));
                }
                Container::Item { marker, width, .. } => match marker.take_if(|_| takes) {
                    Some(m) => {
                        if !pad.is_empty() {
                            spans.push(Span::raw(std::mem::take(&mut pad)));
                        }
                        spans.push(Span::styled(m, self.st.dim));
                    }
                    None => pad.extend(std::iter::repeat_n(' ', *width)),
                },
            }
        }
        if !pad.is_empty() {
            spans.push(Span::raw(pad));
        }
        spans
    }

    fn emit(&mut self, content: Vec<Span<'static>>) {
        self.emit_parts(
            Parts {
                spans: content,
                ..Parts::default()
            },
            Wrapped::No,
        );
    }

    /// Add a line, which may go on from the one before.
    fn emit_parts(&mut self, content: Parts, wrapped: Wrapped) {
        let mut spans = self.prefix(true);
        let prefix = spans_width(&spans);
        self.prefixes.push(prefix);
        let line = self.out.len();
        for (id, cols) in content.links {
            if let Some(l) = self.targets.get_mut(id) {
                l.spans.push((line, cols.start + prefix..cols.end + prefix));
            }
        }
        spans.extend(content.spans);
        self.out.push(Line::from(spans));
        self.blocks.push(self.block);
        self.wrapped.push(wrapped);
        self.last_blank = false;
    }

    /// An empty line between blocks, which keeps the quote bars.
    fn blank(&mut self) {
        let mut spans = self.prefix(false);
        // Drop the blanks at the end, but keep the bars.
        while let Some(last) = spans.last_mut() {
            let trimmed = last.content.trim_end().to_string();
            if trimmed.is_empty() {
                spans.pop();
            } else {
                last.content = trimmed.into();
                break;
            }
        }
        self.prefixes.push(spans_width(&spans));
        self.out.push(Line::from(spans));
        self.blocks.push(self.block);
        self.wrapped.push(Wrapped::No);
        self.last_blank = true;
    }

    /// Start a block that starts at byte `start` of the text. Blocks are
    /// apart by a blank line where the text had one between them. That
    /// isn't what Markdown does, which puts space after every paragraph
    /// and none between the items of a tight list. But a commit message
    /// was written to be read as text too, and a list right under the
    /// line that introduces it should stay there.
    fn begin_block(&mut self, start: usize) {
        self.flush();
        let gap = std::mem::take(&mut self.gap) || self.blank_before(start);
        if !self.out.is_empty() && !self.last_blank && gap {
            self.blank();
        }
        self.block = start;
    }

    /// Whether the line before the one with byte `at` in it is blank, or
    /// has only the `>` of quotes.
    fn blank_before(&self, at: usize) -> bool {
        let at = at.min(self.src.len());
        let Some(end) = self.src[..at].rfind('\n') else {
            return false;
        };
        let before = &self.src[..end];
        let line = &before[before.rfind('\n').map_or(0, |i| i + 1)..];
        line.chars().all(|c| c.is_whitespace() || c == '>')
    }

    /// Show some of the message, from byte `start`, as it was written:
    /// one line for each of its lines.
    fn verbatim(&mut self, start: usize, text: &str, style: Style) {
        self.begin_block(start);
        for line in text.trim_end_matches('\n').split('\n') {
            let mut col = 0;
            let line = expand_tabs(line.trim_end_matches('\r'), &mut col);
            self.emit(vec![Span::styled(line, style)]);
        }
    }

    /// Wrap the paragraph so far into lines.
    fn flush(&mut self) {
        if self.pieces.is_empty() {
            return;
        }
        let pieces = std::mem::take(&mut self.pieces);
        let avail = self.avail();
        // Each line, and how it goes on from the one before.
        let mut lines: Vec<(Parts, Wrapped)> = Vec::new();
        let mut line = Parts::default();
        let mut wrapped = Wrapped::No;
        let mut used = 0;
        let mut space: Option<(Style, Option<usize>)> = None;
        let mut i = 0;
        while i < pieces.len() {
            match &pieces[i] {
                Piece::Space(st, link) => {
                    if used > 0 {
                        space = Some((*st, *link));
                    }
                    i += 1;
                }
                Piece::Break => {
                    lines.push((std::mem::take(&mut line), wrapped));
                    wrapped = Wrapped::No;
                    used = 0;
                    space = None;
                    i += 1;
                }
                Piece::Text(..) => {
                    // A word can be made of pieces in different styles.
                    let end = pieces[i..]
                        .iter()
                        .position(|p| !matches!(p, Piece::Text(..)))
                        .map_or(pieces.len(), |n| i + n);
                    let word: Vec<(&str, Style, Option<usize>)> = pieces[i..end]
                        .iter()
                        .filter_map(|p| match p {
                            Piece::Text(s, st, link) => Some((s.as_str(), *st, *link)),
                            _ => None,
                        })
                        .collect();
                    i = end;
                    let w: usize = word.iter().map(|(s, ..)| width(s, TAB)).sum();
                    if used > 0 && used + 1 + w > avail {
                        lines.push((std::mem::take(&mut line), wrapped));
                        wrapped = Wrapped::AtSpace;
                        used = 0;
                        space = None;
                    }
                    if let Some((st, link)) = space.take() {
                        line.push(Span::styled(" ", st), link);
                        used += 1;
                    }
                    for (s, st, link) in word {
                        // A word too long for a line of its own is broken
                        // wherever the line ends.
                        let mut chunk = String::new();
                        for c in graphemes(s, TAB, 0) {
                            if used + c.width > avail && used > 0 {
                                if !chunk.is_empty() {
                                    line.push(Span::styled(std::mem::take(&mut chunk), st), link);
                                }
                                lines.push((std::mem::take(&mut line), wrapped));
                                wrapped = Wrapped::InWord;
                                used = 0;
                            }
                            chunk.push_str(c.text);
                            used += c.width;
                        }
                        if !chunk.is_empty() {
                            line.push(Span::styled(chunk, st), link);
                        }
                    }
                }
            }
        }
        lines.push((line, wrapped));
        for (l, wrapped) in lines {
            self.emit_parts(l, wrapped);
        }
    }

    fn event(&mut self, e: Event, range: Range<usize>) {
        if let Some(h) = &mut self.heading_text
            && let Event::Text(s) | Event::Code(s) = &e
        {
            h.push_str(s);
        }
        if let Some(t) = &mut self.table
            && !matches!(e, Event::End(TagEnd::Table))
        {
            match e {
                Event::Start(Tag::TableHead) => t.head = 1,
                Event::End(TagEnd::TableHead | TagEnd::TableRow) => {}
                Event::Start(Tag::TableRow) => t.rows.push(Vec::new()),
                Event::Start(Tag::TableCell) => {
                    if t.rows.is_empty() {
                        t.rows.push(Vec::new());
                    }
                    if let Some(r) = t.rows.last_mut() {
                        r.push(Vec::new());
                    }
                }
                Event::End(TagEnd::TableCell) => {
                    let pieces = std::mem::take(&mut self.pieces);
                    let spans = pieces
                        .into_iter()
                        .map(|p| match p {
                            Piece::Text(s, st, link) => (Span::styled(s, st), link),
                            Piece::Space(st, link) => (Span::styled(" ", st), link),
                            Piece::Break => (Span::raw(" "), None),
                        })
                        .collect();
                    if let Some(cell) = self
                        .table
                        .as_mut()
                        .and_then(|t| t.rows.last_mut())
                        .and_then(|r| r.last_mut())
                    {
                        *cell = spans;
                    }
                }
                e => self.inline_event(e),
            }
            return;
        }
        match e {
            Event::Start(tag) => self.start(tag, range.start),
            Event::End(tag) => self.end(tag),
            Event::Text(s) => {
                if let Some((_, code)) = &mut self.code {
                    code.push_str(&s);
                } else {
                    self.text(&s);
                }
            }
            Event::Html(s) => match &mut self.html {
                Some(h) => h.push_str(&s),
                None => self.inline_event(Event::InlineHtml(s)),
            },
            Event::Rule => {
                self.begin_block(range.start);
                let n = self.avail().min(self.width.max(MIN_WIDTH));
                let rule = "─".repeat(n);
                self.emit(vec![Span::styled(rule, self.st.dim)]);
            }
            e => self.inline_event(e),
        }
    }

    fn inline_event(&mut self, e: Event) {
        match e {
            // Only inline tags come here, which don't need their place.
            Event::Start(tag) => self.start(tag, 0),
            Event::End(tag) => self.end(tag),
            Event::InlineHtml(s) | Event::Html(s)
                if self.flavor == Flavor::Document && only_comments(&s) => {}
            Event::Text(s) | Event::InlineHtml(s) | Event::Html(s) => self.text(&s),
            Event::Code(s) => {
                let st = self.style().patch(self.st.code);
                self.styled_text(&s, st);
            }
            Event::SoftBreak => self.space(self.style()),
            Event::HardBreak => self.pieces.push(Piece::Break),
            Event::TaskListMarker(done) => {
                let st = self.st.dim;
                self.piece(if done { "[x]" } else { "[ ]" }, st);
                self.space(st);
            }
            Event::FootnoteReference(s) | Event::InlineMath(s) | Event::DisplayMath(s) => {
                self.text(&s);
            }
            Event::Rule => {}
        }
    }

    fn start(&mut self, tag: Tag, at: usize) {
        match tag {
            Tag::Paragraph => self.begin_block(at),
            Tag::Heading { level, .. } => {
                let document = self.flavor == Flavor::Document;
                // A document's headings are apart from what's around them,
                // and hang under `#` marks that say their level.
                self.gap |= document;
                self.begin_block(at);
                if document {
                    let level = heading_level(level);
                    self.headings.push((self.out.len(), level));
                    self.heading_text = Some(String::new());
                    let marker = format!("{} ", "#".repeat(usize::from(level)));
                    let width = width(&marker, TAB);
                    self.containers.push(Container::Item {
                        marker: Some(marker),
                        width,
                    });
                }
                let heading = self.st.heading;
                self.push_style(|_| heading);
            }
            Tag::BlockQuote(kind) => {
                self.begin_block(at);
                match kind.map(|k| self.st.alert(k)) {
                    Some((color, label)) => {
                        let bar = Style::default().fg(color);
                        self.containers.push(Container::Quote(bar));
                        let st = bar.add_modifier(Modifier::BOLD);
                        self.piece(label, st);
                        self.flush();
                    }
                    None => self.containers.push(Container::Quote(self.st.dim)),
                }
            }
            Tag::MetadataBlock(kind) => {
                self.begin_block(at);
                let lang = match kind {
                    MetadataBlockKind::YamlStyle => "yaml",
                    MetadataBlockKind::PlusesStyle => "toml",
                };
                self.code = Some((crate::highlight::language_for_info(lang), String::new()));
            }
            Tag::CodeBlock(kind) => {
                self.begin_block(at);
                let lang = match kind {
                    CodeBlockKind::Fenced(info) => crate::highlight::language_for_info(&info),
                    CodeBlockKind::Indented => None,
                };
                self.code = Some((lang, String::new()));
            }
            Tag::HtmlBlock => {
                self.begin_block(at);
                self.html = Some(String::new());
            }
            Tag::List(start) => {
                self.begin_block(at);
                self.lists.push(start);
            }
            Tag::Item => {
                self.begin_block(at);
                let depth = self.lists.len().saturating_sub(1);
                let marker = match self.lists.last_mut() {
                    Some(Some(n)) => {
                        let m = format!("{n}. ");
                        *n += 1;
                        m
                    }
                    _ => format!("{} ", ["•", "◦", "▪"][depth.min(2)]),
                };
                let width = width(&marker, TAB);
                self.containers.push(Container::Item {
                    marker: Some(marker),
                    width,
                });
            }
            Tag::Table(align) => {
                self.begin_block(at);
                self.table = Some(Table {
                    align,
                    ..Table::default()
                });
            }
            Tag::Emphasis => self.push_style(|s| s.add_modifier(Modifier::ITALIC)),
            Tag::Strong => self.push_style(|s| s.add_modifier(Modifier::BOLD)),
            Tag::Strikethrough => self.push_style(|s| s.add_modifier(Modifier::CROSSED_OUT)),
            Tag::Subscript => {
                self.piece("~", self.style());
                self.push_style(|s| s);
            }
            Tag::Link {
                link_type,
                dest_url,
                id,
                ..
            } => self.start_link(link_type, &dest_url, &id, true),
            Tag::Image {
                link_type,
                dest_url,
                id,
                ..
            } => self.start_link(link_type, &dest_url, &id, false),
            _ => self.push_style(|s| s),
        }
    }

    /// Start a link, or with `link` false an image, to `dest`. An
    /// image's text is part of the link around it, if there is one.
    fn start_link(&mut self, link_type: LinkType, dest: &str, id: &str, link: bool) {
        let open = link.then(|| {
            self.targets.push(Link {
                dest: dest.to_string(),
                spans: Vec::new(),
            });
            self.targets.len() - 1
        });
        self.open_links.push(open);
        // An inline link is followed by its address. An autolink's text
        // is its address already. A reference link's definition is shown
        // where it was, so the link keeps its label, the way it was
        // written, to go with it.
        let after = match link_type {
            LinkType::Inline if !dest.is_empty() => Some(format!("({dest})")),
            // A document hides its reference definitions, as Markdown
            // does, so its links show their addresses.
            LinkType::Autolink | LinkType::Email => None,
            _ if self.flavor == Flavor::Document => (!dest.is_empty()).then(|| format!("({dest})")),
            LinkType::Shortcut | LinkType::Collapsed => {
                self.piece("[", self.st.dim);
                Some("]".into())
            }
            LinkType::Reference => Some(format!("[{id}]")),
            _ => None,
        };
        self.links.push(after);
        let style = self.st.link;
        self.push_style(|s| s.patch(style));
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => self.flush(),
            TagEnd::Heading(_) => {
                self.flush();
                self.styles.pop();
                if self.flavor == Flavor::Document {
                    self.end_item();
                    self.gap = true;
                }
                if let Some(text) = self.heading_text.take() {
                    let anchor = slug(&text, &mut self.slugs);
                    self.anchors.push(anchor);
                }
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.containers.pop();
            }
            TagEnd::Item => self.end_item(),
            TagEnd::CodeBlock | TagEnd::MetadataBlock(_) => {
                if let Some((lang, code)) = self.code.take() {
                    self.code_block(lang, &code);
                }
            }
            TagEnd::HtmlBlock => {
                if let Some(h) = self
                    .html
                    .take()
                    .filter(|h| self.flavor == Flavor::Message || !only_comments(h))
                {
                    for line in h.trim_end_matches('\n').split('\n') {
                        let mut col = 0;
                        let line = expand_tabs(line.trim_end_matches('\r'), &mut col);
                        self.emit(vec![Span::styled(line, self.st.text)]);
                    }
                }
            }
            TagEnd::List(_) => {
                self.flush();
                self.lists.pop();
            }
            TagEnd::Table => {
                if let Some(t) = self.table.take() {
                    self.draw_table(t);
                }
            }
            TagEnd::Subscript => {
                self.styles.pop();
                self.piece("~", self.style());
            }
            TagEnd::Link | TagEnd::Image => {
                self.styles.pop();
                // The address after a link is part of it too.
                match self.links.pop() {
                    Some(Some(close)) if close == "]" => self.piece(close, self.st.dim),
                    Some(Some(after)) => {
                        self.space(self.style());
                        self.piece(after, self.st.dim);
                    }
                    _ => {}
                }
                self.open_links.pop();
            }
            _ => {
                self.styles.pop();
            }
        }
    }

    /// End a list item, or a document's heading. If it had no lines, its
    /// marker is still to be drawn, and gets a line to itself.
    fn end_item(&mut self) {
        self.flush();
        if let Some(Container::Item {
            marker: Some(_), ..
        }) = self.containers.last()
        {
            self.emit(Vec::new());
        }
        self.containers.pop();
    }

    fn code_block(&mut self, lang: Option<Language>, code: &str) {
        let code = code.strip_suffix('\n').unwrap_or(code);
        let tokens: Vec<(Range<usize>, crate::highlight::Kind)> =
            lang.map_or_else(Vec::new, |l| l.lex(code).iter().collect());
        let mut tok = tokens.iter().peekable();
        let mut start = 0;
        for line in code.split('\n') {
            let end = start + line.len();
            let mut spans = vec![Span::raw(" ".repeat(CODE_INDENT))];
            let mut col = 0;
            let mut at = start;
            while at < end {
                while tok.next_if(|(r, _)| r.end <= at).is_some() {}
                let (to, style) = match tok.peek() {
                    Some((r, kind)) if r.start <= at => {
                        let color = self.st.syntax.color(*kind, &code[r.clone()]);
                        (
                            r.end.min(end),
                            color.map_or(self.st.text, |c| Style::default().fg(c)),
                        )
                    }
                    Some((r, _)) if lang.is_some() => (r.start.min(end), self.st.text),
                    _ if lang.is_some() => (end, self.st.text),
                    _ => (end, self.st.code),
                };
                spans.push(Span::styled(expand_tabs(&code[at..to], &mut col), style));
                at = to;
            }
            self.emit(spans);
            // The indent isn't part of the code, for search or copying.
            if let Some(p) = self.prefixes.last_mut() {
                *p += CODE_INDENT;
            }
            start = end + 1;
        }
    }

    fn draw_table(&mut self, t: Table) {
        let cols = t.rows.iter().map(Vec::len).max().unwrap_or(0);
        let mut widths = vec![0; cols];
        let cell_width = |cell: &[(Span, Option<usize>)]| -> usize {
            cell.iter().map(|(s, _)| width(&s.content, TAB)).sum()
        };
        for row in &t.rows {
            for (i, cell) in row.iter().enumerate() {
                widths[i] = widths[i].max(cell_width(cell));
            }
        }
        let bar = || Span::styled(" │ ", self.st.dim);
        let mut lines = Vec::new();
        for (r, row) in t.rows.into_iter().enumerate() {
            let mut line = Parts::default();
            for (i, &w) in widths.iter().enumerate() {
                if i > 0 {
                    line.push(bar(), None);
                }
                let cell = row.get(i).cloned().unwrap_or_default();
                let pad = w - cell_width(&cell);
                let left = match t.align.get(i) {
                    Some(Alignment::Right) => pad,
                    Some(Alignment::Center) => pad / 2,
                    _ => 0,
                };
                if left > 0 {
                    line.push(Span::raw(" ".repeat(left)), None);
                }
                for (s, link) in cell {
                    let s = if r < t.head {
                        s.patch_style(Style::default().add_modifier(Modifier::BOLD))
                    } else {
                        s
                    };
                    line.push(s, link);
                }
                // The last column needs no blanks after it.
                if pad > left && i + 1 < widths.len() {
                    line.push(Span::raw(" ".repeat(pad - left)), None);
                }
            }
            lines.push(line);
            if r + 1 == t.head {
                let rule: Vec<String> = widths.iter().map(|&w| "─".repeat(w)).collect();
                let mut line = Parts::default();
                line.push(Span::styled(rule.join("─┼─"), self.st.dim), None);
                lines.push(line);
            }
        }
        for l in lines {
            self.emit_parts(l, Wrapped::No);
        }
    }
}

/// The anchor that GitHub gives a heading with `text`, as github-slugger
/// makes it: in lowercase, without punctuation, and with `-` for each
/// space. If an earlier heading had the same one, a number comes after
/// it. `seen` holds the anchors so far, and for each, how many came after
/// it that way.
fn slug(text: &str, seen: &mut HashMap<String, usize>) -> String {
    // Connector punctuation, such as `_`, stays.
    const CONNECTORS: &str = "_‿⁀⁔︳︴﹍﹎﹏＿";
    let base: String = text
        .chars()
        .flat_map(char::to_lowercase)
        .filter_map(|c| match c {
            ' ' => Some('-'),
            '-' => Some(c),
            c if c.is_alphanumeric() || CONNECTORS.contains(c) => Some(c),
            _ => None,
        })
        .collect();
    let mut anchor = base.clone();
    while seen.contains_key(&anchor) {
        let n = seen.entry(base.clone()).or_default();
        *n += 1;
        anchor = format!("{base}-{n}");
    }
    seen.insert(anchor.clone(), 0);
    anchor
}

fn heading_level(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(lines: &[Line]) -> Vec<String> {
        lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect()
    }

    fn render(text: &str, width: usize) -> Vec<String> {
        plain(&body(text, width, &Theme::default(), false))
    }

    #[test]
    fn splits_the_subject_from_the_body() {
        assert_eq!(
            split_message("Subject\n\nBody\n"),
            ("Subject".into(), "Body")
        );
        assert_eq!(
            split_message("Two\nlines\n\n\nBody\nmore\n"),
            ("Two lines".into(), "Body\nmore")
        );
        assert_eq!(split_message("Only\n"), ("Only".into(), ""));
        assert_eq!(split_message("A\n  \t\nB"), ("A".into(), "B"));
        assert_eq!(
            split_message("A\n\n \n    code\n"),
            ("A".into(), "    code")
        );
    }

    #[test]
    fn reflows_paragraphs() {
        let text = "This paragraph was wrapped\nby hand at a narrow width,\nand now it isn't.\n\nNext one.";
        insta::assert_debug_snapshot!(render(text, 30), @r#"
        [
            "This paragraph was wrapped by",
            "hand at a narrow width, and",
            "now it isn't.",
            "",
            "Next one.",
        ]
        "#);
        assert_eq!(
            render(text, 0),
            [
                "This paragraph was wrapped by hand at a narrow width, and now it isn't.",
                "",
                "Next one."
            ]
        );
    }

    #[test]
    fn breaks_words_longer_than_a_line() {
        insta::assert_debug_snapshot!(render("see https://example.com/a/very/long/path ok", 20), @r#"
        [
            "see",
            "https://example.com/",
            "a/very/long/path ok",
        ]
        "#);
    }

    #[test]
    fn keeps_hard_breaks() {
        assert_eq!(render("one  \ntwo\\\nthree", 40), ["one", "two", "three"]);
    }

    #[test]
    fn lists_hang_under_their_markers() {
        let text = "Changes:\n- the first item is long enough to wrap\n- second\n  1. nested and also long enough\n  2. two\n";
        insta::assert_debug_snapshot!(render(text, 24), @r#"
        [
            "Changes:",
            "• the first item is long",
            "  enough to wrap",
            "• second",
            "  1. nested and also",
            "     long enough",
            "  2. two",
        ]
        "#);
    }

    /// Blocks are apart where the text had blank lines, whatever
    /// Markdown would do.
    #[test]
    fn loose_lists_keep_blank_lines() {
        insta::assert_debug_snapshot!(render("- a\n\n- b\n\n  more\n- c", 40), @r#"
        [
            "• a",
            "",
            "• b",
            "",
            "  more",
            "• c",
        ]
        "#);
    }

    #[test]
    fn empty_items_show_their_markers() {
        for flavor in [render, doc] {
            for (text, lines) in [
                ("- a\n-\n- b", &["• a", "• ", "• b"][..]),
                ("1. a\n2.\n3. b\n4.", &["1. a", "2. ", "3. b", "4. "]),
                ("-\n\n- b", &["• ", "", "• b"]),
                ("- a\n  - b\n  -\n-", &["• a", "  ◦ b", "  ◦ ", "• "]),
                // An item with only an empty list in it shares its line.
                ("- -\n- 1.\n- b", &["• ◦ ", "• 1. ", "• b"]),
                ("- [ ] a\n- [ ]\n- [x] b", &["• [ ] a", "• [ ]", "• [x] b"]),
                ("> -\n> - b", &["│ • ", "│ • b"]),
                ("- >\n- b", &["• ", "• b"]),
            ] {
                assert_eq!(flavor(text, 40), lines, "{text:?}");
            }
        }
        // A message shows a definition in the item it's in.
        assert_eq!(
            render("- a\n- [x]: /u\n- b", 40),
            ["• a", "• [x]: /u", "• b"]
        );
        // A document hides it, and comments.
        assert_eq!(
            doc("- a\n- [x]: /u\n- <!-- c -->\n- b", 40),
            ["• a", "• ", "• ", "• b"]
        );
        let r = document("a\n\n- b\n-\n- c", 40, &Theme::default(), false);
        assert_eq!(r.blocks, [0, 0, 3, 7, 9]);
        assert_eq!(r.prefixes, [0, 0, 2, 2, 2]);
    }

    #[test]
    fn quotes_and_headings() {
        insta::assert_debug_snapshot!(render("# Title\n\n> quoted text\n> goes on\n>\n> again", 40), @r#"
        [
            "Title",
            "",
            "│ quoted text goes on",
            "│",
            "│ again",
        ]
        "#);
    }

    #[test]
    fn code_blocks_keep_their_lines() {
        let text = "Run:\n\n    cargo test\n    \tindented\n\n```\nfenced\n  code\n```\nafter";
        insta::assert_debug_snapshot!(render(text, 20), @r#"
        [
            "Run:",
            "",
            "    cargo test",
            "        indented",
            "",
            "    fenced",
            "      code",
            "after",
        ]
        "#);
    }

    #[test]
    fn fenced_code_in_a_known_language_gets_colors() {
        let lines = body("```rust\nfn main() {}\n```", 40, &Theme::default(), false);
        assert_eq!(plain(&lines), ["    fn main() {}"]);
        let colors: std::collections::HashSet<_> =
            lines[0].spans.iter().map(|s| s.style.fg).collect();
        assert!(colors.len() > 1, "{lines:?}");
    }

    #[test]
    fn inline_styles() {
        let theme = Theme::default();
        let lines = body("Use `foo bar` and *this* or **that**.", 0, &theme, false);
        let spans: Vec<(&str, Style)> = lines[0]
            .spans
            .iter()
            .map(|s| (s.content.as_ref(), s.style))
            .collect();
        let st = Styles::new(&theme, false, Flavor::Message);
        assert!(spans.contains(&("foo", st.text.patch(st.code))));
        assert!(spans.contains(&("this", st.text.add_modifier(Modifier::ITALIC))));
        assert!(spans.contains(&("that", st.text.add_modifier(Modifier::BOLD))));
        assert_eq!(plain(&lines), ["Use foo bar and this or that."]);
    }

    #[test]
    fn links_show_their_addresses() {
        assert_eq!(
            render("See [the docs](https://x.org/d) and <https://y.org>.", 0),
            ["See the docs (https://x.org/d) and https://y.org."]
        );
        assert_eq!(
            render("[a], [b][] and [c][b].\n\n[a]: /a\n[b]: /b", 0),
            ["[a], [b] and c [b].", "", "[a]: /a", "[b]: /b"]
        );
    }

    #[test]
    fn reference_definitions_stay() {
        insta::assert_debug_snapshot!(render("See [1].\n\n[1]: https://x.org\n[2]: https://y.org\n\nMore.", 0), @r#"
        [
            "See [1].",
            "",
            "[1]: https://x.org",
            "[2]: https://y.org",
            "",
            "More.",
        ]
        "#);
    }

    #[test]
    fn trailers_keep_their_lines() {
        let text = "Some text that goes\non.\n\nSigned-off-by: A <a@b.c>\nCo-authored-by: B <b@c.d>\n  more\n";
        insta::assert_debug_snapshot!(render(text, 40), @r#"
        [
            "Some text that goes on.",
            "",
            "Signed-off-by: A <a@b.c>",
            "Co-authored-by: B <b@c.d>",
            "  more",
        ]
        "#);
        // A last paragraph that isn't all trailers is a paragraph.
        assert_eq!(
            render("a\n\nKey: value\nnot one", 0),
            ["a", "", "Key: value not one"]
        );
        assert_eq!(render("Fixes: #1", 0), ["Fixes: #1"]);
    }

    #[test]
    fn tables_line_up() {
        insta::assert_debug_snapshot!(render("| a | long b |\n|--:|---|\n| 100 | x |", 0), @r#"
        [
            "  a │ long b",
            "────┼───────",
            "100 │ x",
        ]
        "#);
    }

    #[test]
    fn rules_and_html() {
        insta::assert_debug_snapshot!(render("a\n\n---\n\n<details>\n  <summary>x</summary>\n</details>\n\nb", 10), @r#"
        [
            "a",
            "",
            "────────────────",
            "",
            "<details>",
            "  <summary>x</summary>",
            "</details>",
            "",
            "b",
        ]
        "#);
    }

    #[test]
    fn task_lists() {
        assert_eq!(
            render("- [x] done\n- [ ] not", 0),
            ["• [x] done", "• [ ] not"]
        );
    }

    proptest::proptest! {
        /// Any text draws without a panic, at any width, and a word too
        /// long for its line is broken rather than left out.
        #[test]
        fn any_text_draws(
            text in "([-*+>#|`~_\\[\\]()<>!:0-9. \t\n]|ab|日|https://x.y/z|Key: v){0,80}",
            width in 0usize..40,
        ) {
            let theme = Theme::default();
            let lines = body(&text, width, &theme, true);
            let doc = document(&text, width, &theme, true);
            proptest::prop_assert_eq!(doc.lines.len(), doc.blocks.len());
            proptest::prop_assert_eq!(doc.lines.len(), doc.prefixes.len());
            proptest::prop_assert_eq!(doc.lines.len(), doc.wrapped.len());
            for (i, line) in doc.lines.iter().enumerate() {
                proptest::prop_assert!(doc.prefixes[i] <= crate::ui::text::line_width(line));
                // A line only goes on from the one before in its block.
                if doc.wrapped[i] != Wrapped::No {
                    proptest::prop_assert!(i > 0 && doc.blocks[i - 1] == doc.blocks[i]);
                }
            }
            proptest::prop_assert!(doc.headings.windows(2).all(|w| w[0].0 < w[1].0));
            proptest::prop_assert!(doc.headings.iter().all(|h| h.0 < doc.lines.len()));
            // Every item has its bullet.
            let bullets = |lines: &[Line]| {
                let lines = plain(lines);
                lines.iter().flat_map(|l| l.chars()).filter(|c| "•◦▪".contains(*c)).count()
            };
            let items = |text: &str, flavor| {
                let mut lists = Vec::new();
                let mut n = 0;
                for e in Parser::new_ext(text, options(flavor)) {
                    match e {
                        Event::Start(Tag::List(start)) => lists.push(start.is_none()),
                        Event::End(TagEnd::List(_)) => drop(lists.pop()),
                        Event::Start(Tag::Item) => n += usize::from(lists.last() == Some(&true)),
                        _ => {}
                    }
                }
                n
            };
            proptest::prop_assert_eq!(bullets(&doc.lines), items(&text, Flavor::Document));
            let message = &text[..trailers_start(&text).unwrap_or(text.len())];
            proptest::prop_assert_eq!(bullets(&lines), items(message, Flavor::Message));
            let (subj, rest) = split_message(&text);
            subject(&subj, width, Style::default(), &theme);
            summary(&subj, width, Style::default(), &theme);
            if !rest.is_empty() {
                body(rest, width, &theme, false);
            }
            let words = |s: &str| s.matches("ab").count();
            let drawn: usize = plain(&lines).iter().map(|l| words(l)).sum();
            proptest::prop_assert!(drawn <= words(&text));
        }
    }

    fn doc(text: &str, width: usize) -> Vec<String> {
        plain(&document(text, width, &Theme::default(), false).lines)
    }

    #[test]
    fn documents_set_headings_apart() {
        let text = "# Title\nText right under it.\n## Second level heading\n- a\n- b\n\n### Third";
        let r = document(text, 16, &Theme::default(), false);
        assert_eq!(
            plain(&r.lines),
            [
                "# Title",
                "",
                "Text right under",
                "it.",
                "",
                "## Second level",
                "   heading",
                "",
                "• a",
                "• b",
                "",
                "### Third",
            ]
        );
        assert_eq!(r.headings, [(0, 1), (5, 2), (11, 3)]);
        let theme = Theme::default();
        let title = &r.lines[0].spans;
        assert_eq!(title[0].style.fg, Some(theme.dim));
        assert_eq!(title[1].style.fg, Some(theme.accent));
        assert!(title[1].style.add_modifier.contains(Modifier::BOLD));
        // One with no text shows its marks.
        let r = document("a\n#\n##\nb", 16, &theme, false);
        assert_eq!(plain(&r.lines), ["a", "", "# ", "", "## ", "", "b"]);
        assert_eq!(r.headings, [(2, 1), (4, 2)]);
        // A message's heading has no marks.
        assert_eq!(render("# Title\nText", 0), ["Title", "Text"]);
    }

    #[test]
    fn lines_know_their_blocks() {
        let text = "Para one\nwraps here.\n\n- item\n\n```\ncode\n```";
        let r = document(text, 10, &Theme::default(), false);
        assert_eq!(r.lines.len(), r.blocks.len());
        let starts = |line: usize| &text[r.blocks[line]..];
        assert!(starts(0).starts_with("Para") && starts(1).starts_with("Para"));
        assert!(starts(3).starts_with("- item"), "{:?}", starts(3));
        assert!(starts(5).starts_with("```"));
    }

    #[test]
    fn lines_know_how_they_wrap() {
        let text = "- A list item that wraps, then abcdefghijklmnopqrstuvwxyz  \nafter a break.\n\n> Quoted";
        let r = document(text, 20, &Theme::default(), false);
        assert_eq!(
            plain(&r.lines),
            [
                "• A list item that",
                "  wraps, then",
                "  abcdefghijklmnopqr",
                "  stuvwxyz",
                "  after a break.",
                "",
                "│ Quoted",
            ]
        );
        use Wrapped::*;
        assert_eq!(r.wrapped, [No, AtSpace, AtSpace, InWord, No, No, No]);
        assert_eq!(r.prefixes, [2, 2, 2, 2, 2, 0, 2]);
        // Code's indent is in front of its text too.
        let r = document("> ```\n> code\n> ```", 0, &Theme::default(), false);
        assert_eq!(plain(&r.lines), ["│     code"]);
        assert_eq!(r.prefixes, [6]);
    }

    /// The text of a document's links, as drawn.
    fn link_text(r: &Rendered) -> Vec<(String, Vec<String>)> {
        let lines = plain(&r.lines);
        r.links
            .iter()
            .map(|l| {
                let parts = l
                    .spans
                    .iter()
                    .map(|(line, cols)| {
                        cells(&lines[*line], TAB)
                            .filter(|c| cols.contains(&c.col))
                            .map(|c| c.text)
                            .collect()
                    })
                    .collect();
                (l.dest.clone(), parts)
            })
            .collect()
    }

    #[test]
    fn documents_know_where_their_links_are() {
        let text = "See [the other file](<other.md#part two>) and <https://x.org>.\n\n\
                    > - [**Bold** `code`][ref]\n\n[ref]: /ref.md\n\n![alt](pic.png) \
                    [![badge](b.svg)](https://ci.org)";
        let r = document(text, 20, &Theme::default(), false);
        assert_eq!(
            plain(&r.lines),
            [
                "See the other file",
                "(other.md#part two)",
                "and https://x.org.",
                "",
                "│ • Bold code",
                "│   (/ref.md)",
                "",
                "alt (pic.png) badge",
                "(b.svg)",
                "(https://ci.org)",
            ]
        );
        // A link's address is part of it, and it can wrap. An image is a
        // link only inside one.
        assert_eq!(
            link_text(&r),
            [
                (
                    "other.md#part two".into(),
                    vec!["the other file".into(), "(other.md#part two)".into()]
                ),
                ("https://x.org".into(), vec!["https://x.org".into()]),
                (
                    "/ref.md".into(),
                    vec!["Bold code".into(), "(/ref.md)".into()]
                ),
                (
                    "https://ci.org".into(),
                    vec!["badge".into(), "(b.svg)".into(), "(https://ci.org)".into()]
                ),
            ]
        );
        assert_eq!(r.links[2].spans[0], (4, 4..13));

        // Links in tables, past their bars and padding.
        let r = document(
            "| a | b |\n| --: | - |\n| [x](x.md) | [y](y.md) |",
            0,
            &Theme::default(),
            false,
        );
        assert_eq!(plain(&r.lines)[2], "x (x.md) │ y (y.md)");
        assert_eq!(r.links[0].spans, [(2, 0..8)]);
        assert_eq!(r.links[1].spans, [(2, 11..19)]);
        // A link with nothing to show isn't anywhere.
        assert_eq!(
            document("[]()", 0, &Theme::default(), false).links[0].spans,
            []
        );
    }

    #[test]
    fn headings_get_githubs_anchors() {
        let text = "# Hello, World!\n\n## `code` and _more_\n\n## Hello World\n\n\
                    ### hello-world\n\n# Hello, World\n\n## Ünïcödé 日本 ok_1\n\n## <kbd>Ctrl</kbd>+C";
        let r = document(text, 0, &Theme::default(), false);
        assert_eq!(
            r.anchors,
            [
                "hello-world",
                "code-and-more",
                "hello-world-1",
                "hello-world-2",
                "hello-world-3",
                "ünïcödé-日本-ok_1",
                "ctrlc",
            ]
        );
        assert_eq!(r.anchors.len(), r.headings.len());
        // An anchor that comes up again after it was numbered still gets
        // a number of its own.
        let r = document("# a\n\n# a-1\n\n# a\n\n# a", 0, &Theme::default(), false);
        assert_eq!(r.anchors, ["a", "a-1", "a-2", "a-3"]);
    }

    #[test]
    fn documents_hide_reference_definitions() {
        assert_eq!(
            doc("[a], [b][] and [c][b].\n\n[a]: /a\n[b]: /b\n\nEnd.", 0),
            ["a (/a), b (/b) and c (/b).", "", "End."]
        );
        assert_eq!(
            doc("<https://y.org> and [x](https://x.org)", 0),
            ["https://y.org and x (https://x.org)"]
        );
    }

    #[test]
    fn documents_strike_through_with_two_tildes() {
        let lines = document("~~gone~~ and ~/a or ~/b", 0, &Theme::default(), false).lines;
        assert_eq!(plain(&lines), ["gone and ~/a or ~/b"]);
        let gone = &lines[0].spans[0];
        assert_eq!(gone.content, "gone");
        assert!(gone.style.add_modifier.contains(Modifier::CROSSED_OUT));
        assert!(
            lines[0].spans[1..]
                .iter()
                .all(|s| s.style.add_modifier.is_empty())
        );
    }

    #[test]
    fn documents_hide_html_comments() {
        assert_eq!(
            doc(
                "a\n\n<!-- hidden\nlines -->\n\nb <!-- x --> c\n\n<!-- x --> <b>kept</b>",
                0
            ),
            ["a", "", "b c", "", "<!-- x --> <b>kept</b>"]
        );
        assert_eq!(render("a <!-- x -->", 0), ["a <!-- x -->"]);
        assert!(only_comments("<!-- a --> <!--b-->\n"));
        assert!(!only_comments("<!-- a"));
        assert!(!only_comments(""));
    }

    #[test]
    fn alerts_get_their_colors() {
        let text = "> [!WARNING]\n> Mind the gap.\n\n> plain";
        let lines = document(text, 0, &Theme::default(), false).lines;
        assert_eq!(
            plain(&lines),
            ["│ Warning", "│ Mind the gap.", "", "│ plain"]
        );
        let theme = Theme::default();
        assert_eq!(lines[0].spans[0].style.fg, Some(theme.warn));
        assert_eq!(lines[1].spans[0].style.fg, Some(theme.warn));
        assert_eq!(lines[3].spans[0].style.fg, Some(theme.dim));
        // A message doesn't know them.
        assert_eq!(render("> [!NOTE]\n> x", 0), ["│ [!NOTE] x"]);
    }

    #[test]
    fn front_matter_is_code() {
        assert_eq!(
            doc("---\ntitle: x\n---\n\n# Doc", 0),
            ["    title: x", "", "# Doc"]
        );
        assert_eq!(doc("+++\na = 1\n+++\nText", 0), ["    a = 1", "Text"]);
    }

    #[test]
    fn summaries_are_cut_short() {
        let theme = Theme::default();
        let s = |t: &str, max| plain(&[summary(t, max, Style::default(), &theme)]);
        assert_eq!(s("Fix `foo` here", 20), ["Fix foo here"]);
        assert_eq!(s("Fix `foo` here", 6), ["Fix f…"]);
        assert_eq!(s("plain text", 5), ["plai…"]);
        assert_eq!(s("plain", 5), ["plain"]);
        assert_eq!(s("日本語", 4), ["日…"]);
    }

    #[test]
    fn subjects_only_use_inline_markdown() {
        let theme = Theme::default();
        let s = |t: &str, w| plain(&subject(t, w, Style::default(), &theme));
        assert_eq!(s("Fix `foo` in *bar*", 0), ["Fix foo in bar"]);
        assert_eq!(s("# Not a heading", 0), ["# Not a heading"]);
        assert_eq!(s("1. Not a list", 0), ["1. Not a list"]);
        assert_eq!(s("    four spaces", 0), ["four spaces"]);
        assert_eq!(
            s("A subject long enough to wrap", 16),
            ["A subject long", "enough to wrap"]
        );
    }
}
