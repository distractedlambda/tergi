//! Commit messages drawn as Markdown.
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

use std::ops::Range;

use pulldown_cmark::{Alignment, CodeBlockKind, Event, LinkType, Options, Parser, Tag, TagEnd};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::highlight::Language;
use crate::theme::{SyntaxColors, Theme};
use crate::ui::text::{cells, width};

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

/// The styles that the parts of a message are drawn in.
#[derive(Clone, Copy)]
struct Styles<'a> {
    text: Style,
    dim: Style,
    code: Style,
    link: Style,
    heading: Style,
    syntax: SyntaxColors<'a>,
}

impl<'a> Styles<'a> {
    fn new(theme: &'a Theme, identifiers: bool) -> Self {
        let text = Style::default().fg(theme.fg);
        let code = theme
            .syntax
            .color(crate::highlight::Kind::String)
            .map_or(text, |c| Style::default().fg(c));
        Styles {
            text,
            dim: Style::default().fg(theme.dim),
            code,
            link: Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::UNDERLINED),
            heading: Style::default().fg(theme.fg).add_modifier(Modifier::BOLD),
            syntax: theme.syntax_colors(identifiers),
        }
    }
}

/// The subject of a message, wrapped to `width` columns, or on one line
/// if `width` is 0. Only code spans, emphasis and links count in it. A
/// subject that Markdown would read as something else, such as a heading
/// or a list item, is drawn as it is.
pub fn subject(text: &str, width: usize, style: Style, theme: &Theme) -> Vec<Line<'static>> {
    let st = Styles::new(theme, false);
    let mut r = Renderer::new(text, width, st);
    r.base = style;
    let events: Vec<Event> = Parser::new_ext(text, options()).collect();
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
    let st = Styles::new(theme, identifiers);
    let (text, trailers) = match trailers_start(text) {
        Some(at) => (&text[..at], &text[at..]),
        None => (text, ""),
    };
    let mut r = Renderer::new(text, width, st);
    let parser = Parser::new_ext(text, options());
    let mut defs: Vec<Range<usize>> = parser
        .reference_definitions()
        .iter()
        .map(|(_, d)| d.span.clone())
        .collect();
    defs.sort_by_key(|r| std::cmp::Reverse(r.start));
    for (e, range) in parser.into_offset_iter() {
        // Markdown leaves out link reference definitions. Show them where
        // they were, before the next block.
        if matches!(e, Event::Start(_) | Event::Rule)
            && !r.in_inline()
            && defs.last().is_some_and(|d| d.start < range.start)
        {
            r.flush();
            while let Some(d) = defs.pop_if(|d| d.start < range.start) {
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

fn options() -> Options {
    // Strikethrough is left out: GitHub's single tildes would strike
    // through the text between two paths such as `~/a` and `~/b`.
    Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS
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

/// Replace the tabs in `s` with spaces up to the next tab stop, counting
/// columns from `col`, which this moves on past `s`.
fn expand_tabs(s: &str, col: &mut usize) -> String {
    let mut out = String::with_capacity(s.len());
    for c in cells(s, TAB) {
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

/// A piece of a paragraph, before it's wrapped.
#[derive(Debug, Clone)]
enum Piece {
    Text(String, Style),
    /// Where the line may wrap. Spaces next to each other count as one.
    Space(Style),
    /// A hard line break.
    Break,
}

/// A block that holds others, which puts something in front of each of
/// their lines.
#[derive(Debug)]
enum Container {
    Quote,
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
    rows: Vec<Vec<Vec<Span<'static>>>>,
}

struct Renderer<'a> {
    width: usize,
    st: Styles<'a>,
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
    /// The text being drawn, which says where the blank lines were.
    src: &'a str,
    /// Whether the last line drawn is a blank one.
    last_blank: bool,
    code: Option<(Option<Language>, String)>,
    html: Option<String>,
    table: Option<Table>,
}

impl<'a> Renderer<'a> {
    fn new(src: &'a str, width: usize, st: Styles<'a>) -> Self {
        Renderer {
            src,
            last_blank: false,
            width,
            st,
            base: st.text,
            out: Vec::new(),
            containers: Vec::new(),
            lists: Vec::new(),
            pieces: Vec::new(),
            styles: Vec::new(),
            links: Vec::new(),
            code: None,
            html: None,
            table: None,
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
                self.pieces.push(Piece::Space(style));
            }
            if !word.is_empty() {
                self.pieces.push(Piece::Text(word.to_string(), style));
            }
        }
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
                Container::Quote => 2,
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
                Container::Quote => {
                    if !pad.is_empty() {
                        spans.push(Span::raw(std::mem::take(&mut pad)));
                    }
                    spans.push(Span::styled("│ ", self.st.dim));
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
        let mut spans = self.prefix(true);
        spans.extend(content);
        self.out.push(Line::from(spans));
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
        self.out.push(Line::from(spans));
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
        if !self.out.is_empty() && !self.last_blank && self.blank_before(start) {
            self.blank();
        }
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
        let mut lines: Vec<Vec<Span<'static>>> = Vec::new();
        let mut line: Vec<Span<'static>> = Vec::new();
        let mut used = 0;
        let mut space: Option<Style> = None;
        let mut i = 0;
        while i < pieces.len() {
            match &pieces[i] {
                Piece::Space(st) => {
                    if used > 0 {
                        space = Some(*st);
                    }
                    i += 1;
                }
                Piece::Break => {
                    lines.push(std::mem::take(&mut line));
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
                    let word: Vec<(&str, Style)> = pieces[i..end]
                        .iter()
                        .filter_map(|p| match p {
                            Piece::Text(s, st) => Some((s.as_str(), *st)),
                            _ => None,
                        })
                        .collect();
                    i = end;
                    let w: usize = word.iter().map(|(s, _)| width(s, TAB)).sum();
                    if used > 0 && used + 1 + w > avail {
                        lines.push(std::mem::take(&mut line));
                        used = 0;
                        space = None;
                    }
                    if let Some(st) = space.take() {
                        line.push(Span::styled(" ", st));
                        used += 1;
                    }
                    for (s, st) in word {
                        // A word too long for a line of its own is broken
                        // wherever the line ends.
                        let mut chunk = String::new();
                        for c in cells(s, TAB) {
                            if used + c.width > avail && used > 0 {
                                if !chunk.is_empty() {
                                    line.push(Span::styled(std::mem::take(&mut chunk), st));
                                }
                                lines.push(std::mem::take(&mut line));
                                used = 0;
                            }
                            chunk.push_str(c.text);
                            used += c.width;
                        }
                        if !chunk.is_empty() {
                            line.push(Span::styled(chunk, st));
                        }
                    }
                }
            }
        }
        lines.push(line);
        for l in lines {
            self.emit(l);
        }
    }

    fn event(&mut self, e: Event, range: Range<usize>) {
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
                            Piece::Text(s, st) => Span::styled(s, st),
                            Piece::Space(st) => Span::styled(" ", st),
                            Piece::Break => Span::raw(" "),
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
                None => self.text(&s),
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
            Event::Text(s) | Event::InlineHtml(s) | Event::Html(s) => self.text(&s),
            Event::Code(s) => {
                let st = self.style().patch(self.st.code);
                self.styled_text(&s, st);
            }
            Event::SoftBreak => self.pieces.push(Piece::Space(self.style())),
            Event::HardBreak => self.pieces.push(Piece::Break),
            Event::TaskListMarker(done) => {
                let st = self.st.dim;
                self.pieces
                    .push(Piece::Text(if done { "[x]" } else { "[ ]" }.into(), st));
                self.pieces.push(Piece::Space(st));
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
            Tag::Heading { .. } => {
                self.begin_block(at);
                let heading = self.st.heading;
                self.push_style(|_| heading);
            }
            Tag::BlockQuote(_) => {
                self.begin_block(at);
                self.containers.push(Container::Quote);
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
            Tag::Link {
                link_type,
                dest_url,
                id,
                ..
            }
            | Tag::Image {
                link_type,
                dest_url,
                id,
                ..
            } => {
                // An inline link is followed by its address. An autolink's
                // text is its address already. A reference link's
                // definition is shown where it was, so the link keeps its
                // label, the way it was written, to go with it.
                let after = match link_type {
                    LinkType::Inline if !dest_url.is_empty() => Some(format!("({dest_url})")),
                    LinkType::Shortcut | LinkType::Collapsed => {
                        self.pieces.push(Piece::Text("[".into(), self.st.dim));
                        Some("]".into())
                    }
                    LinkType::Reference => Some(format!("[{id}]")),
                    _ => None,
                };
                self.links.push(after);
                let link = self.st.link;
                self.push_style(|s| s.patch(link));
            }
            _ => self.push_style(|s| s),
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => self.flush(),
            TagEnd::Heading(_) => {
                self.flush();
                self.styles.pop();
            }
            TagEnd::BlockQuote(_) | TagEnd::Item => {
                self.flush();
                self.containers.pop();
            }
            TagEnd::CodeBlock => {
                if let Some((lang, code)) = self.code.take() {
                    self.code_block(lang, &code);
                }
            }
            TagEnd::HtmlBlock => {
                if let Some(h) = self.html.take() {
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
            TagEnd::Link | TagEnd::Image => {
                self.styles.pop();
                match self.links.pop() {
                    Some(Some(close)) if close == "]" => {
                        self.pieces.push(Piece::Text(close, self.st.dim));
                    }
                    Some(Some(after)) => {
                        self.pieces.push(Piece::Space(self.style()));
                        self.pieces.push(Piece::Text(after, self.st.dim));
                    }
                    _ => {}
                }
            }
            _ => {
                self.styles.pop();
            }
        }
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
            start = end + 1;
        }
    }

    fn draw_table(&mut self, t: Table) {
        let cols = t.rows.iter().map(Vec::len).max().unwrap_or(0);
        let mut widths = vec![0; cols];
        for row in &t.rows {
            for (i, cell) in row.iter().enumerate() {
                let w: usize = cell.iter().map(|s| width(&s.content, TAB)).sum();
                widths[i] = widths[i].max(w);
            }
        }
        let bar = || Span::styled(" │ ", self.st.dim);
        let mut lines = Vec::new();
        for (r, row) in t.rows.into_iter().enumerate() {
            let mut spans = Vec::new();
            for (i, &w) in widths.iter().enumerate() {
                if i > 0 {
                    spans.push(bar());
                }
                let cell = row.get(i).cloned().unwrap_or_default();
                let cw: usize = cell.iter().map(|s| width(&s.content, TAB)).sum();
                let pad = w - cw;
                let left = match t.align.get(i) {
                    Some(Alignment::Right) => pad,
                    Some(Alignment::Center) => pad / 2,
                    _ => 0,
                };
                if left > 0 {
                    spans.push(Span::raw(" ".repeat(left)));
                }
                for s in cell {
                    let s = if r < t.head {
                        s.patch_style(Style::default().add_modifier(Modifier::BOLD))
                    } else {
                        s
                    };
                    spans.push(s);
                }
                // The last column needs no blanks after it.
                if pad > left && i + 1 < widths.len() {
                    spans.push(Span::raw(" ".repeat(pad - left)));
                }
            }
            lines.push(spans);
            if r + 1 == t.head {
                let rule: Vec<String> = widths.iter().map(|&w| "─".repeat(w)).collect();
                lines.push(vec![Span::styled(rule.join("─┼─"), self.st.dim)]);
            }
        }
        for l in lines {
            self.emit(l);
        }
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
        let st = Styles::new(&theme, false);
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
