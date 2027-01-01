//! Drawing the whole screen.
//!
//! Drawing happens in two phases. First we work out the layout and store it
//! in the app, since mouse handling needs it. Then everything is drawn from
//! a shared reference, recording clickable areas in a hit list as we go.

use std::borrow::Cow;

use bstr::ByteSlice as _;
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Margin, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{Block, BorderType, Clear, Widget};

use crate::app::cmd::{ActionDef, Cmd, Context, Overlay, SideKey, SideRow};
use crate::app::doc::{Row, Section, Source};
use crate::app::input::{Target, palette_filter};
use crate::app::planner::PlanAction;
use crate::app::split::Picked;
use crate::app::{App, DETAIL_GRACE, Drag, Focus, HISTORY_ROW_HEIGHT, Level, Splitter, side_of};
use crate::git::diff::{DiffLine, FileStatus, LineKind};
use crate::git::graph::{DOWN, GraphRow};
use crate::git::log::CommitInfo;
use crate::git::rebase::RepoState;
use crate::git::refs::LabelKind;
use crate::git::words::{Marks, Piece, inline_text};
use crate::highlight::{DRAW_LEX_BYTES, LineSpans};
use crate::theme::{SpanColors, SyntaxColors, Theme};
use crate::ui::list::ListScroll;
use crate::ui::markdown;
use crate::ui::prose::{Name, Prose, prose};
use crate::ui::text::{self, put, put_line, put_prose, truncate, truncate_start, width};
use crate::util::{format_day, short_date};

type Hits = Vec<(Rect, Target)>;

const SPINNER: [char; 8] = ['⣾', '⣽', '⣻', '⢿', '⡿', '⣟', '⣯', '⣷'];

pub fn draw(app: &mut App, f: &mut Frame) {
    let area = f.area();
    app.size = (area.width, area.height);
    app.leave_hidden_sidebar();
    app.update_detail_wait();
    layout(app, area);
    // Before drawing, so that files that just came on screen can get their
    // colors in this frame.
    request_visible_highlights(app);

    let mut hits: Hits = Vec::new();
    let mut cursor: Option<Position> = None;
    {
        let buf = f.buffer_mut();
        buf.set_style(area, Style::default().bg(app.theme.bg).fg(app.theme.fg));

        let a: &App = app;
        draw_topbar(a, buf, Rect::new(area.x, area.y, area.width, 1));
        if a.repo_state != RepoState::Clean && area.height > 4 {
            draw_banner(
                a,
                buf,
                Rect::new(area.x, area.y + 1, area.width, 1),
                &mut hits,
            );
        }
        // Keys go to the editor or the planner while either is open, so
        // their panes count as focused.
        let editing = a.edit.is_some();
        let focus = if a.planner.is_some() {
            None
        } else {
            Some(a.focus)
        };
        let t = &a.theme;
        if a.areas.sidebar_frame.width > 0 {
            let lit = focus == Some(Focus::Sidebar) && !editing;
            pane_frame(a, buf, a.areas.sidebar_frame, t.panel, lit);
            draw_sidebar(a, buf, &mut hits);
        }
        if a.planner.is_some() {
            pane_frame(a, buf, a.areas.planner_frame, t.bg, true);
            draw_planner(a, buf, &mut hits);
        } else if a.terdiff.is_some() {
            // terdiff has only the detail pane.
            pane_frame(a, buf, a.areas.detail_frame, t.bg, true);
            draw_detail(a, buf, &mut hits);
        } else {
            if !a.hidden(Focus::History) {
                let lit = focus == Some(Focus::History) && !editing;
                pane_frame(a, buf, a.areas.history_frame, t.bg, lit);
                draw_history(a, buf, &mut hits);
            }
            // While a commit is being split, only the detail pane takes
            // input, and the others fade to show it.
            if a.split.is_some() {
                fade(buf, a.areas.sidebar_frame, t.bg);
                fade(buf, a.areas.history_frame, t.bg);
            }
            if !a.hidden(Focus::Detail) {
                let lit = matches!(focus, Some(Focus::Detail | Focus::Message)) || editing;
                pane_frame(a, buf, a.areas.detail_frame, t.bg, lit);
                draw_detail(a, buf, &mut hits);
            }
            if !a.zoomed && !a.areas.narrow {
                splitter(
                    a,
                    buf,
                    &mut hits,
                    Splitter::History,
                    a.areas.history_frame.right(),
                );
            }
        }
        if a.areas.sidebar_frame.width > 0 && !a.zoomed {
            splitter(
                a,
                buf,
                &mut hits,
                Splitter::Sidebar,
                a.areas.sidebar_frame.right(),
            );
        }
        draw_bottom(
            a,
            buf,
            Rect::new(area.x, area.bottom().saturating_sub(1), area.width, 1),
            &mut hits,
        );
    }
    let buf = f.buffer_mut();
    // The text box needs mutable access, so it comes after the panes,
    // which would otherwise fill its background. Layout only gives the
    // message box room in the staging view or while a commit message is
    // being edited.
    let detail_shown = app.planner.is_none() && !app.hidden(Focus::Detail);
    if detail_shown && app.areas.message.height > 0 {
        let theme = app.theme.clone();
        let r = app.areas.message;
        let focused = app.edit.is_some() || app.focus == Focus::Message;
        let bg = if focused {
            theme.panel
        } else if message_box_selected(app) {
            theme.sel_unfocused
        } else {
            theme.bg
        };
        let text = match &mut app.edit {
            Some(e) => &mut e.input.text,
            None => &mut app.message,
        };
        let pos = text.render(
            buf,
            r,
            Style::default().bg(bg).fg(theme.fg),
            Style::default().fg(theme.faint).bg(bg),
            app.cfg.vim_keys.then(|| Style::default().bg(theme.sel)),
            Style::default().fg(theme.guide),
        );
        if focused && app.overlays.is_empty() {
            cursor = Some(pos);
        }
    }
    if detail_shown {
        keep_detail_picture(app, buf);
    } else if app.hidden(Focus::Detail) {
        // The pane may show something else entirely when it comes back.
        app.detail_picture = None;
    }
    if let Some(pos) = draw_overlays(app, buf, area, &mut hits) {
        cursor = Some(pos);
    }
    app.hits = hits;
    if let Some(p) = cursor {
        f.set_cursor_position(p);
    }
}

/// The rows at the top of the detail pane that say which commit is being
/// split, and what is picked: two lines of text and a blank one.
const SPLIT_HEADER: u16 = 3;

/// The narrowest that the history and the detail pane get.
const PANE_MIN: u16 = 22;

fn layout(app: &mut App, area: Rect) {
    let banner = u16::from(app.repo_state != RepoState::Clean && area.height > 4);
    let top = 1 + banner;
    let body = Rect::new(
        area.x,
        area.y + top,
        area.width,
        area.height.saturating_sub(top + 1),
    );
    app.areas.body = body;
    let inner = |r: Rect| r.inner(Margin::new(1, 1));
    let mut x = body.x;
    if app.sidebar_shown() {
        // `sidebar_width` doesn't count the border.
        let w = app.sidebar_width.min(body.width / 2) + 2;
        app.areas.sidebar_frame = Rect::new(x, body.y, w, body.height);
        x += w;
    } else {
        app.areas.sidebar_frame = Rect::default();
    }
    let rest = body.right().saturating_sub(x);
    let hw = if app.terdiff.is_some() {
        0
    } else {
        ((f32::from(rest) * app.history_frac) as u16).clamp(
            rest.min(PANE_MIN),
            rest.saturating_sub(PANE_MIN).max(rest.min(PANE_MIN)),
        )
    };
    app.areas.history_frame = Rect::new(x, body.y, hw, body.height);
    app.areas.planner_frame = Rect::new(x, body.y, rest, body.height);
    let dx = x + hw;
    app.areas.detail_frame = Rect::new(dx, body.y, body.right().saturating_sub(dx), body.height);
    // With no column inside its border, the detail pane would be missing.
    // Then the two share the place, and the one that takes the keys shows.
    app.areas.narrow = app.terdiff.is_none() && app.areas.detail_frame.width <= 2;
    if app.areas.narrow {
        app.areas.history_frame = app.areas.planner_frame;
        app.areas.detail_frame = app.areas.planner_frame;
    }
    if app.zoomed {
        app.areas.sidebar_frame = body;
        app.areas.history_frame = body;
        app.areas.detail_frame = body;
        app.areas.planner_frame = body;
    }
    app.areas.sidebar = inner(app.areas.sidebar_frame);
    app.areas.history = inner(app.areas.history_frame);
    app.areas.planner = inner(app.areas.planner_frame);
    // Two lines of text and a blank one go above the rows, and a blank
    // line and one of text below them. In a short window, the blank lines
    // go first, then the help, and then the heading.
    let p = app.areas.planner;
    let (above, below) = match p.height {
        0..3 => (0, 0),
        3..5 => (1, 0),
        5..8 => (2, 1),
        _ => (3, 2),
    };
    app.areas.planner_rows = Rect::new(p.x, p.y + above, p.width, p.height - above - below);
    app.areas.detail = inner(app.areas.detail_frame);
    if app.hidden_by_zoom(Focus::Sidebar) {
        app.areas.sidebar_frame = Rect::default();
    }
    if app.hidden(Focus::History) {
        app.areas.history_frame = Rect::default();
    }
    if app.hidden(Focus::Detail) {
        app.areas.detail_frame = Rect::default();
    }

    let d = app.areas.detail;
    // The editor stands in for the commit message, so it gets more room than
    // the message box. In a short window, the box only shows while it has
    // the focus, so that the user sees what they type.
    let short = d.height <= 8;
    let lines = match &app.edit {
        Some(e) => Some(e.input.text.line_count().max(2)),
        None if app.detail.source != Source::Workdir => None,
        None if short && app.focus != Focus::Message => None,
        None => Some(app.message.line_count().clamp(2, 8)),
    };
    if let Some(lines) = lines.filter(|_| d.height > 0) {
        // A line for the label goes above the text, and one below it, and
        // some of what's under that stays in view.
        let (around, max) = match d.height {
            h @ 0..3 => (0, h),
            h => (1, (h * 2 / 3).min(h - 2)),
        };
        let lines = u16::try_from(lines).unwrap_or(u16::MAX).min(max);
        app.areas.message = Rect::new(d.x + 1, d.y + around, d.width.saturating_sub(2), lines);
        let used = lines + 2 * around;
        app.areas.doc = Rect::new(d.x, d.y + used, d.width, d.height - used);
    } else if app.split.is_some() && d.height > SPLIT_HEADER + 3 {
        app.areas.message = Rect::default();
        app.areas.doc = Rect::new(d.x, d.y + SPLIT_HEADER, d.width, d.height - SPLIT_HEADER);
    } else {
        app.areas.message = Rect::default();
        app.areas.doc = d;
    }
    // The commit message wraps to the columns that `Row::Meta` rows draw
    // their text in, or to the text width if that's narrower, so its rows
    // change with the pane's width and the setting.
    let pane = usize::from(app.areas.doc.width.saturating_sub(3));
    let wrap = app.cfg.message_width().map_or(pane, |tw| pane.min(tw));
    if wrap > 0 && wrap != app.detail.wrap {
        app.detail.wrap = wrap;
        // The message above the cursor's row may take more or fewer rows
        // now, so scroll to keep the cursor where it is on the screen.
        let (scroll, h) = (app.detail.scroll, usize::from(app.areas.doc.height));
        let at = app.detail.cursor.checked_sub(scroll).filter(|&at| at < h);
        app.rebuild_doc();
        if let Some(at) = at {
            app.detail.scroll = app.detail.cursor.saturating_sub(at);
        }
    }

    // Keep scroll offsets in range after resizes and reloads.
    let clamp = |scroll: &mut usize, len: usize, h: u16| {
        let max = len.saturating_sub(usize::from(h).max(1));
        if *scroll > max {
            *scroll = max;
        }
    };
    let (hlen, slen) = (app.history.row_count(), app.sidebar.rows.len());
    let hlines = hlen * usize::from(HISTORY_ROW_HEIGHT);
    clamp(&mut app.history.scroll, hlines, app.areas.history.height);
    clamp(&mut app.sidebar.scroll, slen, app.areas.sidebar.height);
    let doc_len = app.detail.rows.len() + usize::from(app.areas.doc.height / 2);
    let doc_h = app.areas.doc.height;
    clamp(&mut app.detail.scroll, doc_len, doc_h);
    app.detail.scroll = app.detail.scroll.max(app.doc_top());
    if let Some(p) = &mut app.planner {
        let h = usize::from(app.areas.planner_rows.height);
        p.scroll.fit(p.selected, p.rows.len(), h);
    }
}

/// While the detail pane waits for its new contents, keep showing what it
/// showed before. When the new contents load within `DETAIL_GRACE`, the
/// pane goes straight from the old to the new, with no "Loading…" for a
/// frame or two in between. After that, the old contents fade, which says
/// that they are out of date.
///
/// This only changes what is on screen. The pane's rows and hits already
/// belong to the new contents, so clicks and keys can't act on the old
/// ones.
fn keep_detail_picture(app: &mut App, buf: &mut Buffer) {
    let d = app.areas.detail;
    if d.is_empty() {
        return;
    }
    if !app.detail_waiting() {
        let pic = app.detail_picture.get_or_insert_with(|| Buffer::empty(d));
        if pic.area != d {
            pic.resize(d);
        }
        for p in d.positions() {
            if let (Some(from), Some(to)) = (buf.cell(p), pic.cell_mut(p)) {
                to.clone_from(from);
            }
        }
        return;
    }
    let waited = app.detail_wait.is_none_or(|t| t.elapsed() >= DETAIL_GRACE);
    let bg = app.theme.bg;
    match &app.detail_picture {
        Some(pic) if pic.area == d => {
            for p in d.positions() {
                if let (Some(from), Some(to)) = (pic.cell(p), buf.cell_mut(p)) {
                    to.clone_from(from);
                    if waited {
                        fade_cell(to, bg);
                    }
                }
            }
        }
        // There is no picture yet, or the pane has moved or changed size
        // since it was taken. The pane then stays empty until the grace
        // period is over, and shows that it is loading after that.
        _ if !waited => {
            for p in d.positions() {
                if let Some(c) = buf.cell_mut(p) {
                    c.reset();
                    c.bg = bg;
                }
            }
        }
        _ => {}
    }
}

/// Fade the cells of `r` towards the background `bg`, for parts of the
/// screen that are out of date or take no input.
fn fade(buf: &mut Buffer, r: Rect, bg: Color) {
    for p in r.positions() {
        if let Some(c) = buf.cell_mut(p) {
            fade_cell(c, bg);
        }
    }
}

fn fade_cell(c: &mut ratatui::buffer::Cell, bg: Color) {
    let cell_bg = mix(c.bg, bg, 50);
    c.fg = mix(c.fg, cell_bg, 60);
    c.bg = cell_bg;
}

/// The mark for something picked for the new commit of a split, and its
/// color.
fn pick_mark(t: &Theme, p: Picked) -> (&'static str, Color) {
    match p {
        Picked::All => ("✓", t.accent),
        Picked::Some => ("◦", t.accent),
        Picked::None => (" ", t.dim),
    }
}

/// The background of the line numbers of a picked line.
fn pick_bg(t: &Theme) -> Color {
    mix(t.accent, t.bg, 70)
}

/// Mix `pct` percent of `b` into `a`. Colors that aren't RGB stay as they
/// are, but the themes only use RGB.
fn mix(a: Color, b: Color, pct: u16) -> Color {
    let (Color::Rgb(r1, g1, b1), Color::Rgb(r2, g2, b2)) = (a, b) else {
        return a;
    };
    let ch = |x: u8, y: u8| {
        let v = (u16::from(x) * (100 - pct) + u16::from(y) * pct + 50) / 100;
        u8::try_from(v).unwrap_or(u8::MAX)
    };
    Color::Rgb(ch(r1, r2), ch(g1, g2), ch(b1, b2))
}

fn fill(buf: &mut Buffer, r: Rect, bg: Color) {
    buf.set_style(r, Style::default().bg(bg));
}

/// Whether the mouse is over `r` in the panes. While an overlay is open
/// nothing under it reacts to the mouse, so nothing there shows hover.
fn hovered(app: &App, r: Rect) -> bool {
    if !app.overlays.is_empty() {
        return false;
    }
    let (x, y) = app.mouse;
    let faded = [app.areas.sidebar_frame, app.areas.history_frame];
    if app.split.is_some() && faded.iter().any(|f| f.contains(Position::new(x, y))) {
        return false;
    }
    x >= r.x && x < r.right() && y >= r.y && y < r.bottom()
}

/// Draw a clickable button and return its width.
#[allow(clippy::too_many_arguments)]
fn button(
    app: &App,
    buf: &mut Buffer,
    hits: &mut Hits,
    x: u16,
    y: u16,
    label: &str,
    cmd: Cmd,
    accent: Option<Color>,
) -> u16 {
    let w = width(label, 4) as u16 + 2;
    let r = Rect::new(x, y, w, 1);
    let t = &app.theme;
    let bg = match (hovered(app, r), accent) {
        (true, _) => t.button_hover,
        (false, Some(c)) => c,
        (false, None) => t.button,
    };
    let fg = if accent.is_some() { t.badge_fg } else { t.fg };
    put(
        buf,
        x,
        y,
        &format!(" {label} "),
        w,
        Style::default().bg(bg).fg(fg),
    );
    hits.push((r, Target::Button(cmd)));
    w
}

/// Draw buttons right-aligned so the last one ends at `right`. Buttons are
/// dropped from the end until the group fits right of `left`, so the first
/// one should be the most important. Returns the x where the group starts.
#[allow(clippy::too_many_arguments)]
fn buttons_right(
    app: &App,
    buf: &mut Buffer,
    hits: &mut Hits,
    left: u16,
    right: u16,
    y: u16,
    mut items: Vec<(&str, Cmd, Option<Color>)>,
) -> u16 {
    let total = |items: &[(&str, Cmd, Option<Color>)]| -> u16 {
        items.iter().map(|(l, _, _)| width(l, 4) as u16 + 3).sum()
    };
    while !items.is_empty() && right.saturating_sub(total(&items)) < left {
        items.pop();
    }
    let mut x = right.saturating_sub(total(&items));
    let start = x;
    for (label, cmd, accent) in items {
        x += button(app, buf, hits, x, y, label, cmd, accent) + 1;
    }
    start
}

/// Draw the border around a pane, in the accent color if the pane has
/// focus, and fill the pane with `bg`.
fn pane_frame(app: &App, buf: &mut Buffer, r: Rect, bg: Color, lit: bool) {
    let t = &app.theme;
    let color = if lit { t.accent } else { t.border };
    fill(buf, r, bg);
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(color).bg(bg))
        .render(r, buf);
}

/// Make the borders on either side of `x`, where one pane ends and the
/// next begins, into a handle for resizing the panes. Draw this after the
/// panes so that it can change the color of their borders.
fn splitter(app: &App, buf: &mut Buffer, hits: &mut Hits, which: Splitter, x: u16) {
    let body = app.areas.body;
    let r = Rect::new(x.saturating_sub(1), body.y, 2, body.height).intersection(body);
    let active = matches!(&app.drag, Some(Drag::Splitter(s)) if *s == which) || hovered(app, r);
    if active {
        // Not the accent color, which would look like focus.
        buf.set_style(r, Style::default().fg(app.theme.dim));
    }
    hits.push((r, Target::Splitter(which)));
}

/// What the top bar says once terkit was updated, and what it says when
/// there isn't room for that.
const UPDATED: &str = "terkit was updated, restart tergi to use it";
const UPDATED_SHORT: &str = "terkit was updated";

/// How many columns the longer warning leaves for what tergi is busy with.
const TOPBAR_ACTIVITY_MIN: u16 = 30;

fn draw_topbar(app: &App, buf: &mut Buffer, r: Rect) {
    let t = &app.theme;
    fill(buf, r, t.bar);
    let base = Style::default().bg(t.bar).fg(t.fg);
    if let Some(td) = &app.terdiff {
        return draw_terdiff_topbar(app, &td.paths, buf, r);
    }
    let name = app
        .repo
        .workdir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut x = put(
        buf,
        r.x + 1,
        r.y,
        &name,
        30,
        base.add_modifier(Modifier::BOLD),
    );
    let branch = match (&app.refs.head_branch, app.refs.head) {
        (Some(b), _) => format!("⎇ {b}"),
        (None, Some(h)) => format!("detached at {}", h.short()),
        (None, None) => app
            .workdir
            .as_ref()
            .and_then(|w| w.status.branch.clone())
            .map_or_else(
                || "no commits yet".into(),
                |b| format!("⎇ {b} (no commits yet)"),
            ),
    };
    x = put(buf, x + 2, r.y, &branch, 40, base.fg(t.ok));
    if let Some(b) = app.refs.current_branch() {
        if b.upstream_gone {
            x = put(buf, x + 1, r.y, "upstream gone", 14, base.fg(t.warn));
        } else if let Some(up) = &b.upstream {
            x = put(buf, x + 1, r.y, &format!("→ {up}"), 40, base.fg(t.dim));
            let mut counts = Vec::new();
            if b.ahead > 0 {
                counts.push(format!("↑{}", b.ahead));
            }
            if b.behind > 0 {
                counts.push(format!("↓{}", b.behind));
            }
            if !counts.is_empty() {
                x = put(buf, x + 1, r.y, &counts.join(" "), 14, base.fg(t.warn));
            }
        }
    }

    let mut start = r.right().saturating_sub(1);

    // The warning goes at the right end, over the end of the names if
    // they reach that far.
    if app.updated {
        let columns = |s| u16::try_from(width(s, 1)).unwrap_or(u16::MAX);
        let room = start.saturating_sub(x + 3 + TOPBAR_ACTIVITY_MIN + 3);
        let text = if columns(UPDATED) <= room {
            UPDATED
        } else {
            UPDATED_SHORT
        };
        let at = start.saturating_sub(columns(text)).max(r.x + 1);
        put(buf, at - 1, r.y, " ", 1, base);
        put(
            buf,
            at,
            r.y,
            text,
            start.saturating_sub(at),
            base.fg(t.warn),
        );
        start = at.saturating_sub(2);
    }

    // Activity goes in the middle.
    let spin = SPINNER[(app
        .busy
        .as_ref()
        .map_or_else(std::time::Instant::now, |b| b.since)
        .elapsed()
        .as_millis()
        / 120) as usize
        % SPINNER.len()];
    let activity = if let Some(b) = &app.busy {
        Some(if b.progress.is_empty() {
            format!("{spin} {}…", b.label)
        } else {
            format!("{spin} {}: {}", b.label, b.progress)
        })
    } else if app.history.loading {
        let s = SPINNER[(std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
            / 120) as usize
            % SPINNER.len()];
        Some(format!(
            "{s} Loading history… {} commits",
            app.history.commits.len()
        ))
    } else {
        None
    };
    if let Some(act) = activity {
        let avail = start.saturating_sub(x + 4);
        put(
            buf,
            x + 3,
            r.y,
            &truncate(&act, usize::from(avail)),
            avail,
            base.fg(t.accent),
        );
    }
}

/// How many columns each name in terdiff's top bar keeps before the counts
/// next to them are cut off.
const TOPBAR_NAME_MIN: u16 = 10;

/// terdiff's top bar names the two sides, and says how many files differ
/// and how many lines were added and removed.
fn draw_terdiff_topbar(app: &App, paths: &crate::terdiff::Paths, buf: &mut Buffer, r: Rect) {
    let t = &app.theme;
    let base = Style::default().bg(t.bar).fg(t.fg);
    let bold = base.add_modifier(Modifier::BOLD);
    let end = r.right().saturating_sub(1);
    let room = |x: u16| end.saturating_sub(x);
    // The counts, each with the gap in front of it.
    let mut counts = Vec::new();
    if let Some(c) = &app.detail.commit
        && !c.files.is_empty()
    {
        let (mut adds, mut dels) = (0, 0);
        for f in &c.files {
            let (a, d) = f.added_removed();
            adds += a;
            dels += d;
        }
        if paths.folders() {
            let n = c.files.len();
            let files = format!("{n} file{}", if n == 1 { "" } else { "s" });
            counts.push((3, files, t.dim));
        }
        counts.push((2, format!("+{adds}"), t.add_fg));
        counts.push((1, format!("−{dels}"), t.del_fg));
    }
    let counts_width: u16 = counts
        .iter()
        .map(|(gap, s, _)| gap + u16::try_from(width(s, 1)).unwrap_or(u16::MAX))
        .fold(0, u16::saturating_add);
    // Each name gets at most half of what the counts leave, so that both
    // names and the counts show. In a narrow window, the names come first.
    let names = r.width.saturating_sub(6);
    let half = (names.saturating_sub(counts_width) / 2).max(TOPBAR_NAME_MIN.min(names / 2));
    let (old, new) = (paths.old_name.to_string(), paths.new_name.to_string());
    let mut x = put(
        buf,
        r.x + 1,
        r.y,
        &truncate_start(&old, half.into()),
        half,
        bold,
    );
    x = put(buf, x + 1, r.y, "→", room(x + 1), base.fg(t.dim));
    x = put(
        buf,
        x + 1,
        r.y,
        &truncate_start(&new, half.into()),
        room(x + 1),
        bold,
    );
    for (gap, s, color) in counts {
        x = put(buf, x + gap, r.y, &s, room(x + gap), base.fg(color));
    }
}

fn draw_banner(app: &App, buf: &mut Buffer, r: Rect, hits: &mut Hits) {
    let t = &app.theme;
    let bg = t.badge_tag;
    fill(buf, r, bg);
    let style = Style::default().bg(bg).fg(t.badge_fg);
    let text = app.repo_state_text();
    let mut items = vec![("Continue", Cmd::ContinueOp, Some(t.badge_local))];
    if app.repo_state.can_skip() {
        items.push(("Skip", Cmd::SkipOp, None));
    }
    items.push(("Abort", Cmd::AbortOp, Some(t.badge_danger)));
    let start = buttons_right(
        app,
        buf,
        hits,
        r.x + 20,
        r.right().saturating_sub(1),
        r.y,
        items,
    );
    put(
        buf,
        r.x + 1,
        r.y,
        &text,
        start.saturating_sub(r.x + 2),
        style.add_modifier(Modifier::BOLD),
    );
}

fn row_bg(app: &App, selected: bool, focused: bool, r: Rect, base: Color) -> Color {
    if selected {
        if focused {
            app.theme.sel
        } else {
            app.theme.sel_unfocused
        }
    } else if hover_clickable(app, r) {
        app.theme.hover
    } else {
        base
    }
}

/// Whether to show that a clickable thing at `r` is under the mouse. During
/// a drag, or while a commit message is being edited, clicks outside the
/// editor do nothing, so nothing shows hover then.
fn hover_clickable(app: &App, r: Rect) -> bool {
    hovered(app, r) && app.drag.is_none() && app.edit.is_none()
}

/// Drawn in front of a branch or stash that is hidden from the history.
const HIDDEN_MARK: &str = "⊘";

fn draw_sidebar(app: &App, buf: &mut Buffer, hits: &mut Hits) {
    let a = app.areas.sidebar;
    let t = &app.theme;
    fill(buf, a, t.panel);
    let focused = app.focus == Focus::Sidebar && app.planner.is_none();
    let refs = &app.refs;
    for (i, row) in app
        .sidebar
        .rows
        .iter()
        .enumerate()
        .skip(app.sidebar.scroll)
        .take(usize::from(a.height))
    {
        let y = a.y + (i - app.sidebar.scroll) as u16;
        let rr = Rect::new(a.x, y, a.width, 1);
        let bg = row_bg(app, i == app.sidebar.selected, focused, rr, t.panel);
        fill(buf, rr, bg);
        let st = Style::default().bg(bg).fg(t.fg);
        let w = a.width.saturating_sub(1);
        match row {
            SideRow::Header { key, title, count } => {
                let arrow = if app
                    .sidebar
                    .collapsed
                    .contains(&SideKey::Header(key.clone()))
                {
                    '▸'
                } else {
                    '▾'
                };
                let x = put(
                    buf,
                    a.x + 1,
                    y,
                    &format!("{arrow} {}", title.to_uppercase()),
                    w,
                    st.fg(t.dim).add_modifier(Modifier::BOLD),
                );
                put(
                    buf,
                    x + 1,
                    y,
                    &count.to_string(),
                    w.saturating_sub(x - a.x),
                    st.fg(t.faint),
                );
            }
            SideRow::Branch(b) => {
                let br = &refs.branches[*b];
                let (mark, style) = if br.is_head {
                    ("●", st.fg(t.accent).add_modifier(Modifier::BOLD))
                } else if !br.shown(&app.hidden) {
                    (HIDDEN_MARK, st.fg(t.faint))
                } else {
                    (" ", st)
                };
                let mut track = String::new();
                if br.upstream_gone {
                    track.push_str(" gone");
                } else {
                    if br.ahead > 0 {
                        track.push_str(&format!(" ↑{}", br.ahead));
                    }
                    if br.behind > 0 {
                        track.push_str(&format!(" ↓{}", br.behind));
                    }
                }
                let tw = width(&track, 4) as u16;
                put(buf, a.x + 2, y, mark, 1, style);
                put(
                    buf,
                    a.x + 4,
                    y,
                    &truncate(
                        &br.name.to_str_lossy(),
                        usize::from(w.saturating_sub(4 + tw)),
                    ),
                    w.saturating_sub(4 + tw),
                    style,
                );
                put(
                    buf,
                    a.right().saturating_sub(tw + 1),
                    y,
                    &track,
                    tw,
                    st.fg(t.warn),
                );
            }
            SideRow::Remote(name) => {
                let arrow = if app
                    .sidebar
                    .collapsed
                    .contains(&SideKey::Remote(name.clone()))
                {
                    '▸'
                } else {
                    '▾'
                };
                put(
                    buf,
                    a.x + 2,
                    y,
                    &format!("{arrow} {name}"),
                    w.saturating_sub(2),
                    st.fg(t.dim),
                );
            }
            SideRow::RemoteBranch(b) => {
                let rb = &refs.remote_branches[*b];
                let style = if rb.shown(&app.hidden) {
                    st
                } else {
                    put(buf, a.x + 4, y, HIDDEN_MARK, 1, st.fg(t.faint));
                    st.fg(t.faint)
                };
                put(
                    buf,
                    a.x + 6,
                    y,
                    &truncate(&rb.name.to_str_lossy(), usize::from(w.saturating_sub(6))),
                    w.saturating_sub(6),
                    style,
                );
            }
            SideRow::Tag(i) => {
                put(buf, a.x + 2, y, "◇", 1, st.fg(t.tag_fg));
                put(
                    buf,
                    a.x + 4,
                    y,
                    &truncate(
                        &refs.tags[*i].name.to_str_lossy(),
                        usize::from(w.saturating_sub(4)),
                    ),
                    w.saturating_sub(4),
                    st,
                );
            }
            SideRow::Stash(i) => {
                let s = &refs.stashes[*i];
                let (mark, mark_style, style) = if s.shown(&app.hidden) {
                    ("≡", st.fg(t.dim), st)
                } else {
                    (HIDDEN_MARK, st.fg(t.faint), st.fg(t.faint))
                };
                put(buf, a.x + 2, y, mark, 1, mark_style);
                put(
                    buf,
                    a.x + 4,
                    y,
                    &truncate(&s.message, usize::from(w.saturating_sub(4))),
                    w.saturating_sub(4),
                    style,
                );
            }
            SideRow::Empty(msg) => {
                put(
                    buf,
                    a.x + 4,
                    y,
                    msg,
                    w.saturating_sub(4),
                    st.fg(t.faint).add_modifier(Modifier::ITALIC),
                );
            }
        }
        hits.push((rr, Target::SidebarRow(i)));
    }
}

fn draw_history(app: &App, buf: &mut Buffer, hits: &mut Hits) {
    let a = app.areas.history;
    let t = &app.theme;
    if a.width == 0 {
        return;
    }
    let focused = app.focus == Focus::History;
    let h = &app.history;
    let row_h = usize::from(HISTORY_ROW_HEIGHT);
    let height = usize::from(a.height);
    // The scroll offset counts screen rows, so the entries at the top and
    // the bottom can be cut off.
    let start = h.scroll / row_h;
    let end = (h.scroll + height).div_ceil(row_h).min(h.row_count());
    // The screen row of the given row of the list, if it's in the pane.
    let screen_y = |line: usize| {
        line.checked_sub(h.scroll)
            .filter(|&l| l < height)
            .map(|l| a.y + l as u16)
    };
    let now = crate::util::now();

    // Fit the graph to the widest visible row, within limits.
    let graph_w = (start..end)
        .filter(|&i| i > 0)
        .filter_map(|i| h.rows.get(i - 1))
        .map(|r| r.cells.len())
        .max()
        .unwrap_or(1)
        .min(usize::from(a.width / 3)) as u16;
    let selected = h.selected_row();

    for i in start..end {
        // Either row of the entry may be outside the pane.
        let (y1, y2) = (screen_y(i * row_h), screen_y(i * row_h + 1));
        let (Some(top), Some(last)) = (y1.or(y2), y2.or(y1)) else {
            continue;
        };
        let rr = Rect::new(a.x, top, a.width, last + 1 - top);
        let is_marked = h.is_marked(i);
        let bg = if is_marked && selected != Some(i) {
            t.line_sel
        } else {
            row_bg(app, selected == Some(i), focused, rr, t.bg)
        };
        fill(buf, rr, bg);
        if is_marked {
            for y in rr.y..rr.bottom() {
                put(buf, a.x, y, "▌", 1, Style::default().bg(bg).fg(t.accent));
            }
        }
        hits.push((rr, Target::HistoryRow(i)));
        let st = Style::default().bg(bg).fg(t.fg);
        let x = a.x + 1;
        let text_x = x + graph_w + 1;
        let text_w = a.right().saturating_sub(text_x + 1);
        if i == 0 {
            let n = app.workdir.as_ref().map_or(0, |w| w.change_count());
            // The line down to HEAD, past any commits that aren't in it.
            if let Some(color) = h.rows.first().and_then(GraphRow::line_from_above)
                && let Some(y2) = y2
            {
                put(buf, x, y2, "│", 1, st.fg(t.lane(color)));
            }
            if let Some(y) = y1 {
                put(
                    buf,
                    x,
                    y,
                    "◌",
                    1,
                    st.fg(if n > 0 { t.warn } else { t.faint }),
                );
                put(
                    buf,
                    text_x,
                    y,
                    "Working directory",
                    text_w,
                    st.fg(if n > 0 { t.fg } else { t.dim })
                        .add_modifier(Modifier::ITALIC),
                );
            }
            if let Some(y2) = y2
                && app.workdir.is_some()
            {
                let changes = match n {
                    0 => "No changes".to_string(),
                    1 => "1 change".to_string(),
                    n => format!("{n} changes"),
                };
                put(buf, text_x, y2, &changes, text_w, st.fg(t.dim));
            }
            continue;
        }
        let Some(c) = h.commits.get(i - 1) else {
            continue;
        };
        if let Some(row) = h.rows.get(i - 1) {
            for (k, cell) in row.cells.iter().take(usize::from(graph_w)).enumerate() {
                let cx = x + k as u16;
                let mut ch = cell.glyph();
                if ch == '●' && Some(c.id) == app.refs.head {
                    ch = '◉';
                }
                let fg = t.lane(cell.color());
                if let Some(y) = y1
                    && let Some(bc) = buf.cell_mut((cx, y))
                {
                    bc.set_char(ch).set_fg(fg).set_bg(bg);
                }
                // Lanes that go on down to the next commit carry on
                // through the second row.
                if k % 2 == 0
                    && cell.bits() & DOWN != 0
                    && let Some(y2) = y2
                    && let Some(bc) = buf.cell_mut((cx, y2))
                {
                    bc.set_char('│').set_fg(fg).set_bg(bg);
                }
            }
        }

        let right = text_x + text_w;
        if let Some(y) = y1 {
            draw_history_summary(app, buf, c, text_x, y, right, st);
        }
        let Some(y2) = y2 else {
            continue;
        };
        // The short id goes on the right, if there's room for it after
        // the author and the date.
        let id = c.id.short();
        let date = if app.cfg.relative_dates {
            short_date(c.time, now)
        } else {
            format_day(c.time, c.offset)
        };
        let meta = format!("{} · {date}", c.author);
        let id_w = width(&id, 4) as u16;
        let meta_w = if usize::from(text_w) >= width(&meta, 4) + usize::from(id_w) + 2 {
            put(buf, right - id_w, y2, &id, id_w, st.fg(t.faint));
            text_w - id_w - 2
        } else {
            text_w
        };
        put(
            buf,
            text_x,
            y2,
            &truncate(&meta, usize::from(meta_w)),
            meta_w,
            st.fg(t.dim),
        );
    }
    if let Some(err) = &h.error {
        let below = (end * row_h + 1)
            .checked_sub(h.scroll)
            .filter(|&l| l < height);
        if let Some(l) = below {
            let y = a.y + l as u16;
            let w = a.width.saturating_sub(2);
            let msg = format!("Couldn't read the history: {err}");
            let lines = Prose::from(msg).wrap(usize::from(w));
            for (line, y) in lines.iter().zip(y..a.bottom()) {
                put(
                    buf,
                    a.x + 1,
                    y,
                    line.as_str(),
                    w,
                    Style::default().fg(t.error),
                );
            }
        }
    }
}

/// Draws the first row of a commit's entry after the graph: its ref
/// labels, then as much of the summary as fits.
fn draw_history_summary(
    app: &App,
    buf: &mut Buffer,
    c: &CommitInfo,
    text_x: u16,
    y: u16,
    right: u16,
    st: Style,
) {
    let t = &app.theme;
    let mut lx = text_x;
    if let Some(labels) = app.labels.get(&c.id) {
        for l in labels {
            if lx + 4 >= right {
                break;
            }
            let lbg = match l.kind {
                LabelKind::Head => t.badge_head,
                LabelKind::Local => t.badge_local,
                LabelKind::Remote => t.badge_remote,
                LabelKind::Tag => t.badge_tag,
                LabelKind::Stash => t.badge_stash,
            };
            let name = truncate(&l.name.to_str_lossy(), 24);
            let mut s = Style::default().bg(lbg).fg(t.badge_fg);
            if l.kind == LabelKind::Head {
                s = s.add_modifier(Modifier::BOLD);
            }
            lx = put(
                buf,
                lx,
                y,
                &format!(" {name} "),
                right.saturating_sub(lx),
                s,
            ) + 1;
        }
    }
    let summary_w = right.saturating_sub(lx);
    let line = markdown::summary(&c.summary, usize::from(summary_w), st, t);
    put_line(buf, lx, y, &line, 0, summary_w);
}

fn draw_detail(app: &App, buf: &mut Buffer, hits: &mut Hits) {
    let d = app.areas.detail;
    let t = &app.theme;
    if d.width == 0 {
        return;
    }
    if app.areas.message.height > 0 {
        // In a very short window, the text has all of the pane.
        let labeled = app.areas.message.y > d.y;
        let label_y = d.y;
        let focused = app.edit.is_some() || app.focus == Focus::Message;
        let lit = focused || message_box_selected(app);
        let editing;
        let no_hint = Prose::default();
        let (label, hint, text) = match &app.edit {
            Some(e) => (e.input.title.as_str(), &e.input.hint, &e.input.text),
            None if app.amend => ("Amend last commit", &no_hint, &app.message),
            None => match &app.editing {
                Some(e) => {
                    editing = format!("Commit the edit of {}", e.commit.short());
                    (editing.as_str(), &no_hint, &app.message)
                }
                None => ("Commit message", &no_hint, &app.message),
            },
        };
        // The vim mode goes at the right end of the label's row.
        let mut right = d.right().saturating_sub(1);
        let vim = text.vim_label(app.cfg.vim_keys);
        if let Some(s) = vim.filter(|_| focused && labeled) {
            let w = width(&s, 4) as u16;
            if w + 2 < d.width {
                right -= w;
                put(buf, right, label_y, &s, w, Style::default().fg(t.dim));
                right = right.saturating_sub(2);
            }
        }
        let x = put(
            buf,
            d.x + 1,
            label_y,
            if labeled { label } else { "" },
            right.saturating_sub(d.x + 1),
            Style::default()
                .fg(if lit { t.accent } else { t.dim })
                .add_modifier(Modifier::BOLD),
        );
        if !hint.is_empty() && labeled {
            put_prose(
                buf,
                x + 2,
                label_y,
                hint,
                right.saturating_sub(x + 2),
                Style::default().fg(t.dim),
                Style::default().fg(t.code()),
            );
        }
        let m = app.areas.message;
        if !lit {
            // The text was drawn earlier. Give the box a subtle edge.
            let edge = Rect::new(d.x, m.y, 1, m.height);
            for y in edge.top()..edge.bottom() {
                if let Some(c) = buf.cell_mut((edge.x, y)) {
                    c.set_char('▏').set_fg(t.border);
                }
            }
        }
        // Summary length hint, like most git tools.
        let summary_len = text.text().lines().next().map_or(0, |l| l.chars().count());
        if summary_len > 0 && labeled {
            let s = format!("{summary_len}");
            let color = if summary_len > 72 {
                t.error
            } else if summary_len > 50 {
                t.warn
            } else {
                t.faint
            };
            put(
                buf,
                d.right().saturating_sub(s.len() as u16 + 1),
                m.bottom(),
                &s,
                4,
                Style::default().fg(color),
            );
        }
        let target = if app.edit.is_some() {
            Target::Edit
        } else {
            Target::Message
        };
        hits.push((m, target));
    } else if app.split.is_some() && app.areas.doc.y > d.y {
        draw_split_header(app, buf, d);
    }
    draw_doc(app, buf, hits);
}

/// Whether the cursor of the focused detail pane is on the working
/// directory's message box, which is drawn above the rows.
fn message_box_selected(app: &App) -> bool {
    app.focus == Focus::Detail
        && app.edit.is_none()
        && app.detail.rows.get(app.detail.cursor) == Some(&Row::MessageBox)
}

/// Say which commit is being split, and how much is picked.
fn draw_split_header(app: &App, buf: &mut Buffer, d: Rect) {
    let Some(s) = &app.split else { return };
    let t = &app.theme;
    let bold = Style::default().add_modifier(Modifier::BOLD);
    let commit = app.detail.commit.as_ref().filter(|c| c.id == s.commit);
    let subject = commit.map(|c| markdown::split_message(&c.message).0);
    let end = d.right().saturating_sub(1);
    let mut x = put(
        buf,
        d.x + 1,
        d.y,
        "Splitting",
        end.saturating_sub(d.x + 1),
        bold.fg(t.accent),
    );
    x = put(
        buf,
        x + 1,
        d.y,
        &s.commit.short(),
        end.saturating_sub(x + 1),
        bold.fg(t.accent),
    );
    let max = end.saturating_sub(x + 1);
    let subject = markdown::summary(
        subject.as_deref().unwrap_or(""),
        usize::from(max),
        bold.fg(t.fg),
        t,
    );
    put_line(buf, x + 1, d.y, &subject, 0, max);
    let files = commit.map_or(&[][..], |c| c.files.as_slice());
    let text = if s.is_empty() {
        "Pick the changes that go into a new commit".to_string()
    } else {
        let (n, lines) = s.counts(files);
        let plural = |n: usize, word: &str| {
            if n == 1 {
                format!("{n} {word}")
            } else {
                format!("{n} {word}s")
            }
        };
        format!(
            "Picked {} in {} of {}",
            plural(lines, "changed line"),
            n,
            plural(files.len(), "file"),
        )
    };
    put(
        buf,
        d.x + 1,
        d.y + 1,
        &text,
        end.saturating_sub(d.x + 1),
        Style::default().fg(t.dim),
    );
}

fn status_color(t: &Theme, s: FileStatus) -> Color {
    match s {
        FileStatus::Added | FileStatus::Untracked => t.add_fg,
        FileStatus::Deleted => t.del_fg,
        FileStatus::Renamed | FileStatus::Copied => t.rename_fg,
        FileStatus::Conflicted => t.warn,
        FileStatus::Modified | FileStatus::TypeChange => t.accent,
    }
}

fn draw_doc(app: &App, buf: &mut Buffer, hits: &mut Hits) {
    let a = app.areas.doc;
    let t = &app.theme;
    let det = &app.detail;
    let focused = app.focus == Focus::Detail;
    let sel = det.selection();
    let g = det.gutter as u16;
    let sticky = det.sticky_header(a.height);
    let shown = det.scroll..det.rows.len().min(det.scroll + usize::from(a.height));
    for (n, i) in shown.enumerate() {
        // The header of the file at the top covers the first row of it
        // that is on screen. It's the header's row in every way, so it
        // can be clicked, and it shows the cursor.
        let i = match sticky {
            Some(header) if n == 0 => header,
            _ => i,
        };
        let row = &det.rows[i];
        let y = a.y + n as u16;
        let rr = Rect::new(a.x, y, a.width, 1);
        hits.push((rr, Target::DocRow(i)));
        // On a commit's message, the whole message is selected.
        let is_cursor =
            focused && (i == det.cursor || det.message_rows.contains(&i) && det.on_message());
        let hover = hover_clickable(app, rr);
        // The edges of a hunk can be dragged, and the one being dragged
        // follows the mouse, so it stays lit.
        let edge_hover = |sec: Section| {
            side_of(sec).is_some()
                && hovered(app, rr)
                && app.edit.is_none()
                && matches!(app.drag, None | Some(Drag::HunkEdge { .. }))
        };
        let in_sel = sel.is_some_and(|(lo, hi)| (lo..=hi).contains(&i));
        let mut cx = LineCx {
            app,
            a,
            g,
            in_sel,
            is_cursor,
            picked: [false; 2],
        };
        match row {
            Row::Empty(text) => {
                put(
                    buf,
                    a.x + 2,
                    y + 1,
                    text,
                    a.width.saturating_sub(4),
                    Style::default().fg(t.dim).add_modifier(Modifier::ITALIC),
                );
            }
            Row::Blank => {
                if is_cursor {
                    fill(buf, rr, t.sel_unfocused);
                }
            }
            // The message box is drawn above the rows, unless there's no
            // room for it. Then this row stands in for it.
            Row::MessageBox => {
                let bg = if is_cursor { t.sel_unfocused } else { t.bg };
                fill(buf, rr, bg);
                let x = put(
                    buf,
                    a.x + 2,
                    y,
                    "Commit message",
                    a.width.saturating_sub(3),
                    Style::default().fg(t.dim).add_modifier(Modifier::BOLD),
                );
                let text = app.message.text();
                let first = text.lines().next().unwrap_or("");
                put(
                    buf,
                    x + 2,
                    y,
                    first,
                    a.right().saturating_sub(x + 3),
                    Style::default().fg(t.fg),
                );
            }
            Row::Meta(m) => {
                let ml = det.meta.get(*m);
                let bg = if is_cursor {
                    t.sel_unfocused
                } else if hover && ml.is_some_and(|ml| ml.click.is_some()) {
                    t.hover
                } else {
                    t.bg
                };
                fill(buf, rr, bg);
                if let Some(ml) = ml
                    && buf.area.contains(Position::new(a.x + 2, y))
                {
                    put_line(
                        buf,
                        a.x + 2,
                        y,
                        &ml.line,
                        det.hscroll(i, a.width),
                        a.width.saturating_sub(3),
                    );
                }
            }
            Row::Section(sec) => {
                let bg = if is_cursor {
                    t.sel
                } else if hover {
                    t.bar_hover
                } else {
                    t.bar
                };
                fill(buf, rr, bg);
                let count = app.section_files(*sec).len();
                let arrow = if det.collapsed_sections.contains(sec) {
                    '▸'
                } else {
                    '▾'
                };
                put(
                    buf,
                    a.x + 1,
                    y,
                    &format!("{arrow} {} ({count})", sec.title()),
                    a.width,
                    Style::default()
                        .bg(bg)
                        .fg(t.fg)
                        .add_modifier(Modifier::BOLD),
                );
            }
            Row::File { sec, file } => {
                let Some(f) = app.section_files(*sec).get(*file) else {
                    continue;
                };
                let bg = if is_cursor {
                    t.sel
                } else if hover {
                    t.file_hover
                } else {
                    t.file_bg
                };
                fill(buf, rr, bg);
                let st = Style::default().bg(bg).fg(t.fg);
                let folded = det.collapsed.contains(&(*sec, f.path().to_owned()));
                let mut x = put(
                    buf,
                    a.x + 1,
                    y,
                    if folded { "▸" } else { "▾" },
                    1,
                    st.fg(t.dim),
                );
                if let Some(s) = &app.split {
                    let (mark, fg) = pick_mark(t, s.file(f));
                    x = put(
                        buf,
                        x + 1,
                        y,
                        mark,
                        1,
                        st.fg(fg).add_modifier(Modifier::BOLD),
                    );
                }
                x = put(
                    buf,
                    x + 1,
                    y,
                    &f.status.letter().to_string(),
                    1,
                    st.fg(status_color(t, f.status))
                        .add_modifier(Modifier::BOLD),
                );
                let (adds, dels) = f.added_removed();
                let counts = format!("+{adds} −{dels}");
                let cw = width(&counts, 4) as u16;
                let cx = a.right().saturating_sub(cw + 1);
                if !f.binary {
                    let ax = put(buf, cx, y, &format!("+{adds}"), cw, st.fg(t.add_fg));
                    put(buf, ax + 1, y, &format!("−{dels}"), cw, st.fg(t.del_fg));
                }
                put(
                    buf,
                    x + 1,
                    y,
                    &truncate(&f.display_path(), usize::from(cx.saturating_sub(x + 2))),
                    cx.saturating_sub(x + 2),
                    st.add_modifier(Modifier::BOLD),
                );
            }
            Row::Notice { text, .. } => {
                let bg = if is_cursor {
                    t.sel_unfocused
                } else if hover {
                    t.hover
                } else {
                    t.bg
                };
                fill(buf, rr, bg);
                put(
                    buf,
                    a.x + 3,
                    y,
                    text,
                    a.width.saturating_sub(4),
                    Style::default()
                        .bg(bg)
                        .fg(t.dim)
                        .add_modifier(Modifier::ITALIC),
                );
            }
            Row::Hunk { sec, file, hunk } => {
                let Some(h) = det.header(app.section_files(*sec), *sec, *file, *hunk) else {
                    continue;
                };
                let bg = if is_cursor {
                    t.sel
                } else if edge_hover(*sec) {
                    t.hunk_hover
                } else {
                    t.hunk_bg
                };
                fill(buf, rr, bg);
                let header = h.header();
                let mut x = a.x + 1;
                if let Some(s) = &app.split
                    && let Some(f) = app.section_files(*sec).get(*file)
                {
                    let picked = s.hunks(f, det.shown_hunks(*sec, *file, *hunk));
                    let (mark, fg) = pick_mark(t, picked);
                    let style = Style::default().bg(bg).fg(fg).add_modifier(Modifier::BOLD);
                    x = put(buf, x, y, mark, 1, style) + 1;
                }
                put(
                    buf,
                    x,
                    y,
                    &header,
                    a.right().saturating_sub(x + 1),
                    Style::default().bg(bg).fg(t.dim),
                );
            }
            // A thin bar in the color of the hunk header, which reads as the
            // bottom edge of the hunk.
            Row::HunkEnd { sec, .. } => {
                let bg = if is_cursor { t.sel_unfocused } else { t.bg };
                fill(buf, rr, bg);
                let fg = if is_cursor {
                    t.sel
                } else if edge_hover(*sec) {
                    t.hunk_hover
                } else {
                    t.hunk_bg
                };
                put(
                    buf,
                    a.x,
                    y,
                    &"▔".repeat(usize::from(a.width)),
                    a.width,
                    Style::default().bg(bg).fg(fg),
                );
            }
            Row::Line {
                sec,
                file,
                hunk,
                line,
            } => {
                let Some(f) = app.section_files(*sec).get(*file) else {
                    continue;
                };
                let Some(l) = f.hunks.get(*hunk).and_then(|h| h.lines.get(*line)) else {
                    continue;
                };
                let spans = det
                    .highlights
                    .get(&(*sec as u8, *file))
                    .and_then(|h| h.lines.get(*hunk))
                    .and_then(|h| h.get(*line));
                let hm = det.marks.get(&(*sec, *file)).and_then(|m| m.get(*hunk));
                let mk = hm.map(|m| line_marks(m, *line, l));
                cx.picked = [app.split_line(f, l); 2];
                cx.unified(buf, y, i, l, spans, mk.as_deref());
            }
            Row::Extra {
                sec, file, line, ..
            } => {
                let Some(f) = app.section_files(*sec).get(*file) else {
                    continue;
                };
                let Some(l) = det
                    .views
                    .get(&(*sec, *file))
                    .and_then(|v| v.extra.get(*line))
                else {
                    continue;
                };
                // The highlighter gets these lines as one more hunk after
                // git's.
                let spans = det
                    .highlights
                    .get(&(*sec as u8, *file))
                    .and_then(|h| h.lines.get(f.hunks.len()))
                    .and_then(|h| h.get(*line));
                if det.is_split() {
                    cx.half(buf, y, i, 0, Some(l), spans, None);
                    cx.half(buf, y, i, 1, Some(l), spans, None);
                    cx.divider(buf, y);
                } else {
                    cx.unified(buf, y, i, l, spans, None);
                }
            }
            Row::Split {
                sec,
                file,
                hunk,
                left,
                right,
            } => {
                let Some(f) = app.section_files(*sec).get(*file) else {
                    continue;
                };
                let Some(h) = f.hunks.get(*hunk) else {
                    continue;
                };
                let hl = det
                    .highlights
                    .get(&(*sec as u8, *file))
                    .and_then(|x| x.lines.get(*hunk));
                let marks = det.marks.get(&(*sec, *file)).and_then(|m| m.get(*hunk));
                let picked = |l: &Option<usize>| {
                    l.and_then(|l| h.lines.get(l))
                        .is_some_and(|l| app.split_line(f, l))
                };
                cx.picked = [picked(left), picked(right)];
                if !det.is_split() {
                    // A removed line and the added line it became, shown as
                    // one.
                    let (Some(old), Some(new)) = (
                        left.and_then(|l| h.lines.get(l)),
                        right.and_then(|l| h.lines.get(l)),
                    ) else {
                        continue;
                    };
                    let Some(pieces) = left.and_then(|l| marks?.inline(l)) else {
                        continue;
                    };
                    let spans = |l: &Option<usize>| l.and_then(|l| hl.and_then(|v| v.get(l)));
                    cx.inline(buf, y, i, [old, new], pieces, [spans(left), spans(right)]);
                    continue;
                }
                for (side, idx) in [(0u16, left), (1u16, right)] {
                    let l = idx.and_then(|li| h.lines.get(li));
                    let spans = idx.and_then(|li| hl.and_then(|v| v.get(li)));
                    let mk = marks
                        .zip(*idx)
                        .zip(l)
                        .map(|((m, li), l)| line_marks(m, li, l));
                    cx.half(buf, y, i, side, l, spans, mk.as_deref());
                }
                cx.divider(buf, y);
            }
        }
    }
}

/// What drawing one line of a diff needs to know about the row it's on.
struct LineCx<'a> {
    app: &'a App,
    /// The pane.
    a: Rect,
    /// The width of a line number column.
    g: u16,
    in_sel: bool,
    is_cursor: bool,
    /// Whether the line on each side of the row is picked for the new
    /// commit of a split. A row with one line has it on both sides.
    picked: [bool; 2],
}

impl LineCx<'_> {
    /// Draw the line numbers of a line of the unified view, on a row whose
    /// background is `bg`, and return the column where its sign goes.
    fn gutter(
        &self,
        buf: &mut Buffer,
        y: u16,
        bg: Color,
        old: Option<u32>,
        new: Option<u32>,
    ) -> u16 {
        let (t, a, g) = (&self.app.theme, self.a, self.g);
        let gutter_bg = if self.in_sel {
            t.line_sel
        } else if self.is_cursor {
            t.sel
        } else if self.picked.contains(&true) {
            pick_bg(t)
        } else {
            bg
        };
        let gw = g * 2 + 3;
        fill(buf, Rect::new(a.x, y, gw.min(a.width), 1), gutter_bg);
        let gs = Style::default().bg(gutter_bg).fg(t.faint);
        if self.in_sel {
            put(buf, a.x, y, "▌", 1, gs.fg(t.accent));
        }
        let num = |n: Option<u32>| n.map_or_else(String::new, |n| n.to_string());
        put(
            buf,
            a.x + 1,
            y,
            &format!("{:>w$}", num(old), w = usize::from(g)),
            g,
            gs,
        );
        put(
            buf,
            a.x + 2 + g,
            y,
            &format!("{:>w$}", num(new), w = usize::from(g)),
            g,
            gs,
        );
        a.x + gw
    }

    /// Draw a line of the unified view on row `i`, which is at `y`.
    fn unified(
        &self,
        buf: &mut Buffer,
        y: u16,
        i: usize,
        l: &DiffLine,
        spans: Option<&LineSpans>,
        marks: Option<&[(usize, usize)]>,
    ) {
        let (app, a) = (self.app, self.a);
        let (t, det) = (&app.theme, &app.detail);
        let (bg, emph) = line_colors(t, l.kind);
        fill(buf, Rect::new(a.x, y, a.width, 1), bg);
        let tx = self.gutter(buf, y, bg, l.old_no, l.new_no);
        let sign = match l.kind {
            _ if self.picked[0] => "✓",
            LineKind::Add | LineKind::Del => "▎",
            LineKind::Context => " ",
        };
        let fg = match l.kind {
            _ if self.picked[0] => t.accent,
            LineKind::Add => t.add_fg,
            _ => t.del_fg,
        };
        put(
            buf,
            tx,
            y,
            sign,
            1,
            Style::default()
                .bg(bg)
                .fg(fg)
                .add_modifier(if self.picked[0] {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                }),
        );
        draw_code(
            buf,
            tx + 1,
            y,
            a.right().saturating_sub(tx + 1),
            &l.text,
            det.hscroll(i, a.width),
            Style::default().bg(bg).fg(t.fg),
            spans,
            t.syntax_colors(app.cfg.rainbow_identifiers),
            marks,
            emph,
            app.cfg.tab_width,
        );
        if l.no_eol {
            let code = Rect::new(tx + 1, y, a.right().saturating_sub(tx + 1), 1);
            self.no_eol(buf, code, i, &l.text, bg);
        }
    }

    /// Draw a removed line and the added line it was changed into as one
    /// line of the unified view, with the removed and added pieces in it.
    /// `lines` and `spans` are the removed line's and then the added
    /// line's.
    fn inline(
        &self,
        buf: &mut Buffer,
        y: u16,
        i: usize,
        lines: [&DiffLine; 2],
        pieces: &[Piece],
        spans: [Option<&LineSpans>; 2],
    ) {
        let (app, a) = (self.app, self.a);
        let (t, det) = (&app.theme, &app.detail);
        let [old, new] = lines;
        let bg = t.bg;
        fill(buf, Rect::new(a.x, y, a.width, 1), bg);
        let tx = self.gutter(buf, y, bg, old.old_no, new.new_no);
        let sign = match self.picked {
            [true, true] => pick_mark(t, Picked::All).0,
            [false, false] => "▎",
            _ => pick_mark(t, Picked::Some).0,
        };
        let style = Style::default().bg(bg).fg(t.accent);
        put(buf, tx, y, sign, 1, style.add_modifier(Modifier::BOLD));

        let text = inline_text(&old.text, &new.text, pieces);
        // Where each piece starts in `text`.
        let starts: Vec<usize> = (pieces.iter())
            .scan(0, |at, p| {
                let s = *at;
                *at += p.end - p.start;
                Some(s)
            })
            .collect();
        let colors = t.syntax_colors(app.cfg.rainbow_identifiers);
        let mut sides = [
            SpanColors::new(&old.text, spans[0]),
            SpanColors::new(&new.text, spans[1]),
        ];
        let mut k = 0;
        let shown = text.strip_suffix('\r').unwrap_or(&text);
        let base = Style::default().bg(bg).fg(t.fg);
        let hscroll = det.hscroll(i, a.width);
        let w = a.right().saturating_sub(tx + 1);
        text::draw(
            buf,
            tx + 1,
            y,
            shown,
            hscroll,
            usize::from(w),
            app.cfg.tab_width,
            |cell| {
                while starts.get(k + 1).is_some_and(|&s| s <= cell.byte) {
                    k += 1;
                }
                let Some(p) = pieces.get(k) else {
                    return base;
                };
                let byte = p.start + cell.byte - starts[k];
                let (side, emph) = match p.kind {
                    LineKind::Del => (0, Some(t.del_emph)),
                    LineKind::Add => (1, Some(t.add_emph)),
                    LineKind::Context => (1, None),
                };
                let mut style = base;
                if let Some(c) = sides[side].at(byte, colors) {
                    style = style.fg(c);
                }
                if let Some(e) = emph {
                    style = style.bg(e);
                }
                style
            },
        );
        if old.no_eol {
            self.no_eol(buf, Rect::new(tx + 1, y, w, 1), i, shown, bg);
        }
    }

    /// Mark `text`, which is drawn in `r` on row `i`, as a last line
    /// without a newline. The mark goes one column past the text, and
    /// scrolls with it.
    fn no_eol(&self, buf: &mut Buffer, r: Rect, i: usize, text: &str, bg: Color) {
        let tab = self.app.cfg.tab_width;
        let at = width(text.strip_suffix('\r').unwrap_or(text), tab) + 1;
        let hscroll = self.app.detail.hscroll(i, self.a.width);
        let (x, skip) = (at.saturating_sub(hscroll), hscroll.saturating_sub(at));
        let w = usize::from(r.width);
        if x < w {
            let style = Style::default().bg(bg).fg(self.app.theme.faint);
            // `x` is less than the width, so it fits.
            let (x, max) = (r.x + x as u16, (w - x).min(2));
            text::draw(buf, x, r.y, "⏎̸", skip, max, tab, |_| style);
        }
    }

    /// Draw one side of a row of the side-by-side view. `side` is 0 for
    /// the left and 1 for the right. Without a line, the side is blank.
    #[allow(clippy::too_many_arguments)]
    fn half(
        &self,
        buf: &mut Buffer,
        y: u16,
        i: usize,
        side: u16,
        l: Option<&DiffLine>,
        spans: Option<&LineSpans>,
        marks: Option<&[(usize, usize)]>,
    ) {
        let (app, a, g) = (self.app, self.a, self.g);
        let (t, det) = (&app.theme, &app.detail);
        let half = a.width / 2;
        let x0 = a.x + side * half;
        let w = if side == 0 { half } else { a.width - half };
        let r = Rect::new(x0, y, w, 1);
        let Some(l) = l else {
            fill(buf, r, t.panel);
            return;
        };
        let (bg, emph) = line_colors(t, l.kind);
        fill(buf, r, bg);
        let picked = self.picked[usize::from(side)] && l.kind != LineKind::Context;
        let gutter_bg = if self.in_sel {
            t.line_sel
        } else if self.is_cursor {
            t.sel
        } else if picked {
            pick_bg(t)
        } else {
            bg
        };
        fill(buf, Rect::new(x0, y, (g + 2).min(w), 1), gutter_bg);
        if picked && g + 1 < w {
            let style = Style::default().bg(gutter_bg).fg(t.accent);
            put(
                buf,
                x0 + g + 1,
                y,
                "✓",
                1,
                style.add_modifier(Modifier::BOLD),
            );
        }
        if self.in_sel && side == 0 {
            put(
                buf,
                x0,
                y,
                "▌",
                1,
                Style::default().bg(gutter_bg).fg(t.accent),
            );
        }
        let no = if side == 0 { l.old_no } else { l.new_no };
        put(
            buf,
            x0 + 1,
            y,
            &format!(
                "{:>w$}",
                no.map_or(String::new(), |n| n.to_string()),
                w = usize::from(g)
            ),
            g,
            Style::default().bg(gutter_bg).fg(t.faint),
        );
        draw_code(
            buf,
            x0 + g + 2,
            y,
            w.saturating_sub(g + 3),
            &l.text,
            det.hscroll(i, a.width),
            Style::default().bg(bg).fg(t.fg),
            spans,
            t.syntax_colors(app.cfg.rainbow_identifiers),
            marks,
            emph,
            app.cfg.tab_width,
        );
        if l.no_eol {
            let code = Rect::new(x0 + g + 2, y, w.saturating_sub(g + 3), 1);
            self.no_eol(buf, code, i, &l.text, bg);
        }
    }

    /// The line between the two sides of the side-by-side view.
    fn divider(&self, buf: &mut Buffer, y: u16) {
        if let Some(c) = buf.cell_mut((self.a.x + self.a.width / 2 - 1, y)) {
            c.set_char('│').set_fg(self.app.theme.border);
        }
    }
}

/// The byte ranges to mark in `l`, which is line `line` of the hunk that
/// `marks` are for. A line that was added or removed without a partner is
/// marked all the way, so that it doesn't look less changed than the
/// marked words of the lines around it.
fn line_marks<'a>(marks: &'a Marks, line: usize, l: &DiffLine) -> Cow<'a, [(usize, usize)]> {
    if l.kind != LineKind::Context && marks.partner(line).is_none() {
        Cow::Owned(vec![(0, l.text.len())])
    } else {
        Cow::Borrowed(marks.marks(line))
    }
}

fn line_colors(t: &Theme, kind: LineKind) -> (Color, Color) {
    match kind {
        LineKind::Add => (t.add_bg, t.add_emph),
        LineKind::Del => (t.del_bg, t.del_emph),
        LineKind::Context => (t.bg, t.bg),
    }
}

/// Draw one line of code with syntax colors and word emphasis.
#[allow(clippy::too_many_arguments)]
fn draw_code(
    buf: &mut Buffer,
    x: u16,
    y: u16,
    w: u16,
    text: &str,
    skip: usize,
    base: Style,
    spans: Option<&LineSpans>,
    colors: SyntaxColors,
    marks: Option<&[(usize, usize)]>,
    emph: Color,
    tab: usize,
) {
    let mut sp = SpanColors::new(text, spans);
    let text = text.strip_suffix('\r').unwrap_or(text);
    text::draw(buf, x, y, text, skip, usize::from(w), tab, |cell| {
        let mut style = base;
        if let Some(c) = sp.at(cell.byte, colors) {
            style = style.fg(c);
        }
        if marks.is_some_and(|m| m.iter().any(|&(s, e)| s <= cell.byte && cell.byte < e)) {
            style = style.bg(emph);
        }
        style
    });
}

fn draw_planner(app: &App, buf: &mut Buffer, hits: &mut Hits) {
    let Some(p) = &app.planner else { return };
    let a = app.areas.planner;
    let t = &app.theme;
    fill(buf, a, t.bg);
    let list = app.areas.planner_rows;
    // `layout` leaves out the lines that there's no room for.
    if list.y > a.y {
        let base = p.base.map_or_else(|| "the root".to_string(), |b| b.short());
        put(
            buf,
            a.x + 1,
            a.y,
            &format!("Edit history: {} commits on top of {base}", p.rows.len()),
            a.width.saturating_sub(2),
            Style::default().fg(t.fg).add_modifier(Modifier::BOLD),
        );
    }
    if list.y > a.y + 1 {
        put(
            buf,
            a.x + 1,
            a.y + 1,
            "Newest at the top. Drag rows or use ctrl+j/k to reorder. Click an action to change it.",
            a.width.saturating_sub(2),
            Style::default().fg(t.dim),
        );
    }
    let first = p.scroll.offset();
    for (i, r) in p
        .rows
        .iter()
        .enumerate()
        .skip(first)
        .take(usize::from(list.height))
    {
        let y = list.y + (i - first) as u16;
        let rr = Rect::new(a.x, y, a.width, 1);
        let dragging = matches!(app.drag, Some(Drag::Planner(d)) if d == i);
        let bg = if dragging {
            t.line_sel
        } else {
            row_bg(app, i == p.selected, true, rr, t.bg)
        };
        fill(buf, rr, bg);
        let color = match r.action {
            PlanAction::Pick => t.button,
            PlanAction::Reword => t.badge_head,
            PlanAction::Squash | PlanAction::Fixup => t.badge_tag,
            PlanAction::Drop => t.badge_danger,
            PlanAction::Edit => t.badge_local,
        };
        let ar = Rect::new(a.x + 1, y, 9, 1);
        put(
            buf,
            ar.x,
            y,
            &format!(" {:<7} ", r.action.name()),
            9,
            Style::default().bg(color).fg(t.badge_fg),
        );
        hits.push((rr, Target::PlannerRow(i)));
        hits.push((ar, Target::PlannerAction(i)));
        let st = Style::default().bg(bg).fg(t.fg);
        let x = put(buf, a.x + 12, y, &r.id.short(), 8, st.fg(t.accent));
        let mut sum_style = st;
        if r.action == PlanAction::Drop {
            sum_style = sum_style.fg(t.faint).add_modifier(Modifier::CROSSED_OUT);
        }
        let max = a.right().saturating_sub(x + 2);
        let summary = markdown::summary(&r.summary, usize::from(max), sum_style, t);
        let x = put_line(buf, x + 1, y, &summary, 0, max);
        if let Some(m) = &r.message {
            let first = m.lines().next().unwrap_or("");
            put(
                buf,
                x + 2,
                y,
                &format!("→ {first}"),
                a.right().saturating_sub(x + 3),
                st.fg(t.dim).add_modifier(Modifier::ITALIC),
            );
        }
        if matches!(r.action, PlanAction::Squash | PlanAction::Fixup) {
            put(buf, a.x + 10, y, "↓", 1, st.fg(t.warn));
        }
    }
    if list.bottom() == a.bottom() {
        return;
    }
    let by = a.bottom().saturating_sub(1);
    let help = "enter starts the rebase, esc cancels";
    let w = (width(help, 4) as u16).min(a.width.saturating_sub(2));
    put(
        buf,
        a.right().saturating_sub(w + 1),
        by,
        &truncate(help, usize::from(w)),
        w,
        Style::default().fg(t.dim),
    );
}

fn draw_bottom(app: &App, buf: &mut Buffer, r: Rect, hits: &mut Hits) {
    let t = &app.theme;
    fill(buf, r, t.bar);
    let base = Style::default().bg(t.bar).fg(t.dim);
    if let Some((msg, level, _)) = &app.status {
        let color = match level {
            Level::Info => t.fg,
            Level::Ok => t.ok,
            Level::Warn => t.warn,
            Level::Error => t.error,
        };
        put(
            buf,
            r.x + 1,
            r.y,
            &truncate(msg, usize::from(r.width.saturating_sub(2))),
            r.width.saturating_sub(2),
            base.fg(color),
        );
        return;
    }
    let mut actions: Vec<ActionDef> = app
        .actions(app.context())
        .into_iter()
        .filter(|a| a.hint && a.enabled)
        .collect();
    let ctx = app.context();
    // While a commit message is being edited, nothing else can run, and
    // neither can the git menu while a commit is being split.
    if !matches!(ctx, Context::Edit | Context::Split) {
        actions.extend(app.repo_actions().into_iter().filter(|a| a.hint));
    }
    // The keys that work everywhere go at the right end, so that the
    // pane's hints can't push them off. In the message boxes these keys
    // type text, and the planner only takes a few of them.
    let global: Vec<ActionDef> = app
        .global_actions()
        .into_iter()
        .filter(|a| {
            a.hint
                && match ctx {
                    Context::Message | Context::Edit => false,
                    Context::Planner => {
                        matches!(a.cmd, Cmd::Help | Cmd::RepoMenu | Cmd::ToggleZoom)
                    }
                    Context::Split => {
                        matches!(a.cmd, Cmd::Help | Cmd::ContextMenu | Cmd::ToggleZoom)
                    }
                    _ => true,
                }
        })
        .collect();
    let hint_width = |a: &ActionDef| {
        a.keys_label()
            .map_or(0, |k| (width(&k, 4) + width(&a.label, 4) + 1) as u16)
    };
    let global_width: u16 = global.iter().map(|a| hint_width(a) + 3).sum();
    let mut draw_hint = |x: u16, a: ActionDef| {
        let Some(key) = a.keys_label() else { return };
        let w = hint_width(&a);
        let rr = Rect::new(x, r.y, w, 1);
        let bg = if hovered(app, rr) {
            t.button_hover
        } else {
            t.bar
        };
        let nx = put(buf, x, r.y, &key, w, base.bg(bg).fg(t.accent));
        put(buf, nx + 1, r.y, &a.label, w, base.bg(bg));
        hits.push((rr, Target::Button(a.cmd)));
    };
    let mut right = r.right();
    if r.x + 1 + global_width + 2 <= r.right() {
        right = r.right().saturating_sub(global_width);
        let mut x = right + 2;
        for a in global {
            let w = hint_width(&a);
            draw_hint(x, a);
            x += w + 3;
        }
    }
    let mut x = r.x + 1;
    for a in actions {
        let w = hint_width(&a);
        if w == 0 {
            continue;
        }
        if x + w + 2 > right {
            break;
        }
        draw_hint(x, a);
        x += w + 3;
    }
}

/// The key shown next to a menu item. In the help list that's everything
/// the user presses from the pane, and in other menus it's the key that
/// works in the menu. An item that opens a submenu ends with an arrow.
fn menu_key(m: &crate::app::cmd::Menu, a: &ActionDef) -> Option<String> {
    let key = if m.help {
        a.keys_label()
    } else {
        a.key.map(|k| k.label())
    };
    if !matches!(a.cmd, Cmd::Submenu { .. }) {
        return key;
    }
    Some(match key {
        Some(k) => format!("{k} ▸"),
        None => "▸".into(),
    })
}

/// Draw the label of a menu item or of a command in the palette, and its
/// key at the right end. In a narrow window with no room for both, the
/// key goes.
fn put_item(
    t: &Theme,
    buf: &mut Buffer,
    r: Rect,
    label: &str,
    key: Option<String>,
    bg: Color,
    fg: Color,
) {
    let st = Style::default().bg(bg);
    let mut room = r.width.saturating_sub(2);
    if let Some(key) = key {
        let kw = width(&key, 4) as u16;
        let left = room.saturating_sub(kw + 1);
        if usize::from(left) >= width(label, 4).min(12) {
            put(buf, r.right() - kw - 1, r.y, &key, kw, st.fg(t.accent));
            room = left;
        }
    }
    put(buf, r.x + 1, r.y, label, room, st.fg(fg));
}

fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width.saturating_sub(2));
    let h = h.min(area.height.saturating_sub(2));
    Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 3,
        w,
        h,
    )
}

/// How many lines a dialog can have inside its frame.
fn inner_height(area: Rect) -> u16 {
    area.height.saturating_sub(4)
}

/// What a dialog with a text and a row of buttons has room for.
#[derive(Clone, Copy)]
struct DialogRoom {
    /// The lines of the text.
    lines: u16,
    /// The blank lines around it.
    blanks: u16,
    buttons: bool,
}

impl DialogRoom {
    /// Share out the `inner` lines inside the frame. The text has `want`
    /// lines. If fewer than `least` of them fit with the blank lines, those
    /// go. The buttons go when the text would have nothing left, since they
    /// have keys too.
    fn new(inner: u16, want: u16, least: u16, blanks: u16) -> DialogRoom {
        let roomy = inner.saturating_sub(blanks + 1);
        let (lines, blanks, buttons) = if roomy >= least {
            (roomy, blanks, true)
        } else if inner > 1 {
            (inner - 1, 0, true)
        } else {
            (inner, 0, false)
        };
        DialogRoom {
            lines: lines.min(want),
            blanks,
            buttons,
        }
    }

    /// The height with the frame.
    fn height(self) -> u16 {
        self.lines + self.blanks + u16::from(self.buttons) + 2
    }
}

fn frame(buf: &mut Buffer, r: Rect, t: &Theme, title: Option<&str>) {
    Clear.render(r, buf);
    let mut b = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(t.border).bg(t.panel))
        .style(Style::default().bg(t.panel).fg(t.fg));
    if let Some(title) = title {
        b = b
            .title(format!(" {title} "))
            .title_style(Style::default().fg(t.fg).add_modifier(Modifier::BOLD));
    }
    b.render(r, buf);
}

fn draw_overlays(app: &mut App, buf: &mut Buffer, area: Rect, hits: &mut Hits) -> Option<Position> {
    let theme = app.theme.clone();
    let t = &theme;
    let mouse = app.mouse;
    let vim_keys = app.cfg.vim_keys;
    let hover =
        |r: Rect| mouse.0 >= r.x && mouse.0 < r.right() && mouse.1 >= r.y && mouse.1 < r.bottom();
    let log = if matches!(app.overlays.last(), Some(Overlay::Log { .. })) {
        app.repo.git.log_entries()
    } else {
        Vec::new()
    };
    let mut cursor = None;
    let mut input_area = None;
    // The menu drawn just before, and the line of its selected item, for
    // a submenu of it to go beside.
    let mut parent: Option<(Rect, u16)> = None;
    let n = app.overlays.len();
    for (oi, ov) in app.overlays.iter_mut().enumerate() {
        let top = oi + 1 == n;
        let below = parent.take();
        if top {
            // Only the topmost overlay takes clicks. Everything under it is
            // out of reach while it's open.
            hits.clear();
        }
        match ov {
            Overlay::Menu(m) => {
                let label_w = m
                    .items
                    .iter()
                    .map(|a| width(&a.label, 4) + menu_key(m, a).map_or(0, |k| width(&k, 4) + 3))
                    .max()
                    .unwrap_or(10);
                let w = (label_w as u16 + 4)
                    .max(m.title.as_ref().map_or(0, |s| width(s, 4) as u16 + 6))
                    .min(area.width.saturating_sub(2));
                let max_h = area.height.saturating_sub(2);
                let h = (m.items.len() as u16 + 2).min(max_h);
                let beside = below.filter(|_| m.submenu).map(|(p, line)| {
                    // To the right of the parent if it fits there, and to
                    // the left otherwise. The submenu's first item goes
                    // next to the item that opened it.
                    let x = if p.right() + w < area.right() || p.x < w {
                        p.right()
                    } else {
                        p.x - w
                    };
                    (x, line.saturating_sub(1))
                });
                let r = match beside.or(m.anchor) {
                    None => centered(area, w, h),
                    Some((x, y)) => {
                        let x = x.min(area.right().saturating_sub(w + 1));
                        let y = if y + h > area.bottom() {
                            area.bottom().saturating_sub(h + 1)
                        } else {
                            y
                        };
                        Rect::new(x, y, w, h)
                    }
                };
                frame(buf, r, t, m.title.as_deref());
                m.area = r;
                if top {
                    hits.push((r, Target::Overlay));
                }
                let visible = usize::from(h.saturating_sub(2));
                let first = m.scroll.fit(m.selected, m.items.len(), visible);
                let line = r.y + 1 + m.selected.saturating_sub(first) as u16;
                parent = Some((r, line.min(r.bottom().saturating_sub(2))));
                for (i, a) in m.items.iter().enumerate().skip(first).take(visible) {
                    let iy = r.y + 1 + (i - first) as u16;
                    let ir = Rect::new(r.x + 1, iy, w.saturating_sub(2), 1);
                    let bg = if i == m.selected {
                        t.sel
                    } else if hover(ir) && a.enabled {
                        t.hover
                    } else {
                        t.panel
                    };
                    fill(buf, ir, bg);
                    let fg = if a.enabled { t.fg } else { t.faint };
                    put_item(t, buf, ir, &a.label, menu_key(m, a), bg, fg);
                    if top {
                        hits.push((ir, Target::MenuItem(i)));
                    }
                }
            }
            Overlay::Confirm {
                title,
                body,
                yes,
                yes_label,
            } => {
                let w = 64u16.min(area.width.saturating_sub(4));
                let lines = body.wrap(usize::from(w.saturating_sub(4)));
                let want = lines.len() as u16;
                // A blank line above the text, and one below it.
                let room = DialogRoom::new(inner_height(area), want, want, 2);
                let r = centered(area, w, room.height());
                frame(buf, r, t, Some(title));
                if top {
                    hits.push((r, Target::Overlay));
                }
                let st = Style::default().bg(t.panel).fg(t.fg);
                let y = r.y + 1 + u16::from(room.blanks > 0);
                let max = r.width.saturating_sub(4);
                for (i, l) in lines.iter().take(usize::from(room.lines)).enumerate() {
                    put_prose(buf, r.x + 2, y + i as u16, l, max, st, st.fg(t.code()));
                }
                // The rest of the text doesn't fit.
                if room.lines < want
                    && let Some(last) = room.lines.checked_sub(1)
                {
                    let end = width(lines[usize::from(last)].as_str(), 4) as u16;
                    let x = r.x + 2 + end.min(max.saturating_sub(1));
                    put(buf, x, y + last, "…", 1, st);
                }
                let yes = yes.clone();
                let yes_label = format!("{yes_label} (y)");
                if room.buttons {
                    draw_dialog_buttons(
                        t,
                        mouse,
                        buf,
                        hits,
                        r,
                        vec![
                            ("Cancel (n)", Cmd::CloseOverlay, None),
                            (&yes_label, yes, Some(t.badge_danger)),
                        ],
                        top,
                    );
                }
            }
            Overlay::Input(b) => {
                let w = if b.text.multiline { 80u16 } else { 60 }.min(area.width.saturating_sub(4));
                let mut hint_lines = b.hint.wrap(usize::from(w.saturating_sub(4)));
                let want: u16 = if b.text.multiline { 10 } else { 1 };
                // A blank line above the text box, and two below it. The
                // hint goes if it leaves the box too little.
                let least = want.min(3);
                let inner = inner_height(area);
                let under = inner.saturating_sub(hint_lines.len() as u16);
                let mut room = DialogRoom::new(under, want, least, 3);
                if room.lines < least {
                    hint_lines.clear();
                    room = DialogRoom::new(inner, want, least, 3);
                }
                let r = centered(area, w, hint_lines.len() as u16 + room.height());
                frame(buf, r, t, Some(&b.title));
                if top {
                    hits.push((r, Target::Overlay));
                }
                let st = Style::default().bg(t.panel).fg(t.dim);
                for (i, l) in hint_lines.iter().enumerate() {
                    put_prose(
                        buf,
                        r.x + 2,
                        r.y + 1 + i as u16,
                        l,
                        r.width.saturating_sub(4),
                        st,
                        st.fg(t.code()),
                    );
                }
                let tr = Rect::new(
                    r.x + 2,
                    r.y + 1 + hint_lines.len() as u16 + u16::from(room.blanks > 0),
                    r.width.saturating_sub(4),
                    room.lines,
                );
                let pos = b.text.render(
                    buf,
                    tr,
                    Style::default().bg(t.bg).fg(t.fg),
                    Style::default().bg(t.bg).fg(t.faint),
                    vim_keys.then(|| Style::default().bg(t.sel)),
                    Style::default().fg(t.guide),
                );
                if top {
                    hits.push((tr, Target::InputText));
                    cursor = Some(pos);
                    input_area = Some(tr);
                }
                let by = r.bottom().saturating_sub(2);
                if let Some(s) = b.text.vim_label(vim_keys).filter(|_| room.buttons) {
                    put(
                        buf,
                        r.x + 2,
                        by,
                        &s,
                        r.width.saturating_sub(4),
                        Style::default().bg(t.panel).fg(t.dim),
                    );
                }
                let save = if b.text.multiline {
                    "Save (ctrl+enter)"
                } else {
                    "OK (enter)"
                };
                if room.buttons {
                    draw_dialog_buttons(
                        t,
                        mouse,
                        buf,
                        hits,
                        r,
                        vec![
                            ("Cancel (esc)", Cmd::CloseOverlay, None),
                            (save, Cmd::SubmitInput, Some(t.badge_head)),
                        ],
                        top,
                    );
                }
            }
            Overlay::Fetch(d) => {
                let heading = match &d.single {
                    Some(r) => prose!["Fetch from ", Name(r)],
                    None => "Remotes:".into(),
                };
                let list: Vec<Choice> = d
                    .remotes
                    .iter()
                    .enumerate()
                    .map(|(i, (r, _))| {
                        Choice::check(d.checked(i), r.to_str_lossy().into_owned(), t.fg)
                    })
                    .collect();
                // The prune box is a flag, not a remote.
                let options = [Choice::check(d.prune, "--prune".into(), t.warn)];
                let dialog = ChoiceDialog {
                    title: "Fetch",
                    heading: &heading,
                    list: &list,
                    options: &options,
                    selected: d.selected,
                    submit: "Fetch (F)",
                };
                draw_choices(t, mouse, buf, hits, area, top, &dialog, &mut d.scroll);
            }
            Overlay::Push(d) => {
                let heading = prose!["Push ", Name(&d.branch), " to:"];
                let mut list: Vec<Choice> = d
                    .remotes
                    .iter()
                    .enumerate()
                    .map(|(i, r)| Choice::radio(d.checked(i), r.to_str_lossy().into_owned(), t.fg))
                    .collect();
                if d.list_len() > d.remotes.len() {
                    list.push(Choice::radio(
                        d.checked(d.remotes.len()),
                        "All remotes".into(),
                        t.fg,
                    ));
                }
                let l = list.len();
                let options = [
                    Choice::check(
                        d.checked(l),
                        "--set-upstream".into(),
                        // A branch can't have every remote as its upstream.
                        if d.upstream_applies() { t.warn } else { t.dim },
                    ),
                    Choice::check(d.checked(l + 1), "--force-with-lease".into(), t.warn),
                ];
                let dialog = ChoiceDialog {
                    title: "Push",
                    heading: &heading,
                    list: &list,
                    options: &options,
                    selected: d.selected,
                    submit: "Push (P)",
                };
                draw_choices(t, mouse, buf, hits, area, top, &dialog, &mut d.scroll);
            }
            Overlay::Palette {
                input,
                items,
                selected,
                scroll,
            } => {
                let w = 72u16.min(area.width.saturating_sub(4));
                let filtered = palette_filter(items, &input.text());
                let list_h = (filtered.len() as u16).clamp(1, 16);
                // A short window has less room for the list. In a very
                // short one, the palette moves up, and does without the
                // blank line above the list, to show at least one row.
                let y = area.height.saturating_sub(5).min(2);
                let r = Rect::new(
                    area.x + (area.width.saturating_sub(w)) / 2,
                    area.y + y,
                    w,
                    (list_h + 4).min(area.height.saturating_sub(y + 1)),
                );
                let list_y = r.y + if r.height > 4 { 3 } else { 2 };
                let list_h = list_h.min(r.bottom().saturating_sub(list_y + 1));
                frame(buf, r, t, Some("Commands"));
                if top {
                    hits.push((r, Target::Overlay));
                }
                let tr = Rect::new(
                    r.x + 2,
                    r.y + 1,
                    r.width.saturating_sub(4),
                    u16::from(r.height > 2),
                );
                let pos = input.render(
                    buf,
                    tr,
                    Style::default().bg(t.bg).fg(t.fg),
                    Style::default().bg(t.bg).fg(t.faint),
                    None,
                    Style::default(),
                );
                if top {
                    cursor = Some(pos);
                }
                let sel = (*selected).min(filtered.len().saturating_sub(1));
                let first = scroll.fit(sel, filtered.len(), usize::from(list_h));
                for (row, &idx) in filtered
                    .iter()
                    .enumerate()
                    .skip(first)
                    .take(usize::from(list_h))
                {
                    let a = &items[idx];
                    let iy = list_y + (row - first) as u16;
                    let ir = Rect::new(r.x + 1, iy, r.width.saturating_sub(2), 1);
                    let bg = if row == sel {
                        t.sel
                    } else if hover(ir) {
                        t.hover
                    } else {
                        t.panel
                    };
                    fill(buf, ir, bg);
                    put_item(t, buf, ir, &a.label, a.keys_label(), bg, t.fg);
                    if top {
                        hits.push((ir, Target::PaletteItem(idx)));
                    }
                }
                if filtered.is_empty() && list_h > 0 {
                    put(
                        buf,
                        r.x + 2,
                        list_y,
                        "No matching commands",
                        r.width.saturating_sub(4),
                        Style::default().bg(t.panel).fg(t.faint),
                    );
                }
            }
            Overlay::Log { scroll } => {
                let r = centered(
                    area,
                    area.width.saturating_sub(8),
                    area.height.saturating_sub(4),
                );
                frame(buf, r, t, Some("Command log"));
                if top {
                    hits.push((r, Target::Overlay));
                }
                let mut lines: Vec<(String, Style)> = Vec::new();
                for e in &log {
                    let mark = if e.ok { "✓" } else { "✗" };
                    lines.push((
                        format!("{mark} {}", e.command),
                        Style::default()
                            .fg(if e.ok { t.fg } else { t.error })
                            .add_modifier(Modifier::BOLD),
                    ));
                    for l in e.output.lines().filter(|l| !l.trim().is_empty()).take(40) {
                        lines.push((format!("    {l}"), Style::default().fg(t.dim)));
                    }
                }
                if lines.is_empty() {
                    lines.push((
                        "Nothing has been run yet.".into(),
                        Style::default().fg(t.dim),
                    ));
                }
                let h = usize::from(r.height.saturating_sub(2));
                *scroll = (*scroll).min(lines.len().saturating_sub(h));
                for (i, (l, st)) in lines.iter().skip(*scroll).take(h).enumerate() {
                    put(
                        buf,
                        r.x + 2,
                        r.y + 1 + i as u16,
                        l,
                        r.width.saturating_sub(4),
                        st.bg(t.panel),
                    );
                }
            }
            Overlay::Message {
                title,
                body,
                scroll,
                error,
            } => {
                let w = 80u16.min(area.width.saturating_sub(4));
                let lines = body.wrap(usize::from(w.saturating_sub(4)));
                // Two blank lines below the text, which scrolls.
                let want = u16::try_from(lines.len()).unwrap_or(u16::MAX);
                let room = DialogRoom::new(inner_height(area), want, want.min(3), 2);
                let body_h = room.lines;
                let r = centered(area, w, room.height());
                frame(buf, r, t, Some(title));
                if top {
                    hits.push((r, Target::Overlay));
                }
                *scroll = (*scroll).min(lines.len().saturating_sub(usize::from(body_h)));
                let color = if *error { t.error } else { t.fg };
                for (i, l) in lines
                    .iter()
                    .skip(*scroll)
                    .take(usize::from(body_h))
                    .enumerate()
                {
                    let st = Style::default().bg(t.panel);
                    put_prose(
                        buf,
                        r.x + 2,
                        r.y + 1 + i as u16,
                        l,
                        r.width.saturating_sub(4),
                        st.fg(if i == 0 && *scroll == 0 { color } else { t.fg }),
                        st.fg(t.code()),
                    );
                }
                if room.buttons {
                    draw_dialog_buttons(
                        t,
                        mouse,
                        buf,
                        hits,
                        r,
                        vec![("OK", Cmd::CloseOverlay, Some(t.badge_head))],
                        top,
                    );
                }
            }
        }
    }
    if let Some(r) = input_area {
        app.areas.input = r;
    }
    cursor
}

/// A row of a `ChoiceDialog`: a box to check, or one of a list to choose
/// from.
struct Choice {
    mark: &'static str,
    label: String,
    fg: Color,
}

impl Choice {
    fn check(on: bool, label: String, fg: Color) -> Choice {
        let mark = if on { "[✕] " } else { "[ ] " };
        Choice { mark, label, fg }
    }

    fn radio(on: bool, label: String, fg: Color) -> Choice {
        let mark = if on { "(•) " } else { "( ) " };
        Choice { mark, label, fg }
    }
}

/// A dialog like the fetch dialog: a heading, a list that scrolls when it
/// doesn't fit, a few options under it, and a button. Its rows are
/// numbered from the top of the list on through the options, and each is
/// a `Target::Checkbox` with its number.
struct ChoiceDialog<'a> {
    title: &'a str,
    heading: &'a Prose,
    list: &'a [Choice],
    options: &'a [Choice],
    selected: usize,
    submit: &'a str,
}

#[allow(clippy::too_many_arguments)]
fn draw_choices(
    t: &Theme,
    mouse: (u16, u16),
    buf: &mut Buffer,
    hits: &mut Hits,
    area: Rect,
    top: bool,
    d: &ChoiceDialog,
    scroll: &mut ListScroll,
) {
    let hover =
        |r: Rect| mouse.0 >= r.x && mouse.0 < r.right() && mouse.1 >= r.y && mouse.1 < r.bottom();
    let longest = d
        .list
        .iter()
        .chain(d.options)
        .map(|c| width(&c.label, 4))
        .max()
        .unwrap_or(0);
    let w = (longest as u16 + 10)
        .max(width(d.heading.as_str(), 4) as u16 + 4)
        .max(48)
        .min(area.width.saturating_sub(4));
    let n = d.list.len();
    let total = n + d.options.len();
    // How many lines there are inside the frame at most. The heading and
    // the buttons take one each, and there's a blank one before the
    // options and one before the buttons.
    let lines = usize::from(area.height.saturating_sub(4));
    let roomy = lines >= n.min(1) + d.options.len() + 4;
    // In a short window, only the list scrolls. In one that is too short
    // for that, the options scroll along with the list, and the blank
    // lines go. Then the heading goes, and then the buttons, which have
    // keys too.
    let (scrolled, heading, blank, buttons) = if roomy {
        (n, 1, 1, 1)
    } else {
        (total, usize::from(lines > 2), 0, usize::from(lines > 1))
    };
    let around = heading + blank + (total - scrolled) + blank + buttons;
    let visible = scrolled.min(lines.saturating_sub(around));
    let first = scroll.fit(d.selected, scrolled, visible);
    let r = centered(area, w, (visible + around + 2) as u16);
    frame(buf, r, t, Some(d.title));
    if top {
        hits.push((r, Target::Overlay));
    }
    let st = Style::default().bg(t.panel).fg(t.dim);
    if heading > 0 {
        put_prose(
            buf,
            r.x + 2,
            r.y + 1,
            d.heading,
            r.width.saturating_sub(4),
            st,
            st.fg(t.code()),
        );
    }
    let list_y = usize::from(r.y) + 1 + heading;
    for i in (first..first + visible).chain(scrolled..total) {
        let c = d.list.get(i).unwrap_or_else(|| &d.options[i - n]);
        let iy = if i < scrolled {
            list_y + i - first
        } else {
            list_y + visible + blank + i - scrolled
        } as u16;
        let ir = Rect::new(r.x + 1, iy, r.width.saturating_sub(2), 1);
        let bg = if i == d.selected {
            t.sel
        } else if hover(ir) {
            t.hover
        } else {
            t.panel
        };
        fill(buf, ir, bg);
        let x = ir.x + 1;
        let max = ir.width.saturating_sub(2);
        let end = put(
            buf,
            x,
            iy,
            c.mark,
            max,
            Style::default().bg(bg).fg(t.accent),
        );
        put(
            buf,
            end,
            iy,
            &c.label,
            max.saturating_sub(end - x),
            Style::default().bg(bg).fg(c.fg),
        );
        if top {
            hits.push((ir, Target::Checkbox(i)));
        }
    }
    draw_dialog_buttons(
        t,
        mouse,
        buf,
        hits,
        if buttons > 0 { r } else { Rect::default() },
        vec![
            ("Cancel (esc)", Cmd::CloseOverlay, None),
            (d.submit, Cmd::SubmitInput, Some(t.badge_head)),
        ],
        top,
    );
}

/// Draw the buttons of a dialog with the frame `dialog`, at the right end
/// of its last line. When they don't all fit, the last one stays, because
/// the others only cancel, which Esc does too.
fn draw_dialog_buttons(
    t: &Theme,
    mouse: (u16, u16),
    buf: &mut Buffer,
    hits: &mut Hits,
    dialog: Rect,
    mut items: Vec<(&str, Cmd, Option<Color>)>,
    active: bool,
) {
    if dialog.height < 3 || dialog.width < 5 {
        return;
    }
    let y = dialog.bottom() - 2;
    let right = dialog.right() - 2;
    let room = dialog.width - 3;
    let total = |items: &[(&str, Cmd, Option<Color>)]| -> u16 {
        items.iter().map(|(l, _, _)| width(l, 4) as u16 + 3).sum()
    };
    while items.len() > 1 && total(&items) > room {
        items.remove(0);
    }
    let mut x = right - total(&items).min(room);
    for (label, cmd, accent) in items {
        let w = (width(label, 4) as u16 + 2).min(right - x - 1);
        let r = Rect::new(x, y, w, 1);
        let hov = mouse.0 >= r.x && mouse.0 < r.right() && mouse.1 == y;
        let bg = if hov {
            t.button_hover
        } else {
            accent.unwrap_or(t.button)
        };
        let fg = if accent.is_some() { t.badge_fg } else { t.fg };
        put(
            buf,
            x,
            y,
            &format!(" {label} "),
            w,
            Style::default().bg(bg).fg(fg),
        );
        if active {
            hits.push((r, Target::Button(cmd)));
        }
        x += w + 1;
    }
}

fn request_visible_highlights(app: &mut App) {
    let a = app.areas.doc;
    let mut files: Vec<(Section, usize)> = Vec::new();
    for row in app
        .detail
        .rows
        .iter()
        .skip(app.detail.scroll)
        .take(usize::from(a.height))
    {
        if let Some(f) = row.file()
            && !files.contains(&f)
        {
            files.push(f);
        }
    }
    let mut budget = DRAW_LEX_BYTES;
    for (sec, file) in files {
        app.request_highlight(sec, file, &mut budget);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code(text: &str, w: u16, skip: usize) -> Vec<String> {
        let mut buf = Buffer::empty(Rect::new(0, 0, w + 1, 1));
        buf[(0, 0)].set_char('|');
        draw_code(
            &mut buf,
            1,
            0,
            w,
            text,
            skip,
            Style::default(),
            None,
            Theme::default().syntax_colors(false),
            None,
            Color::Reset,
            4,
        );
        buf.content()
            .iter()
            .map(|c| c.symbol().to_string())
            .collect()
    }

    #[test]
    fn combining_characters_join_the_previous_cell() {
        assert_eq!(code("e\u{301}x", 4, 0), ["|", "e\u{301}", "x", " ", " "]);
        assert_eq!(code("a\u{301}\u{323}", 2, 0), ["|", "a\u{301}\u{323}", " "]);
        assert_eq!(code("你\u{301}x", 4, 0), ["|", "你\u{301}", "", "x", " "]);
        // The last character that fits still gets its marks.
        assert_eq!(code("ae\u{301}x", 2, 0), ["|", "a", "e\u{301}"]);
    }

    #[test]
    fn emoji_sequences_take_one_wide_cell() {
        assert_eq!(code("❤\u{fe0f}x", 4, 0), ["|", "❤\u{fe0f}", "", "x", " "]);
        let family = "👨\u{200d}👧";
        assert_eq!(code(family, 4, 0), ["|", family, "", " ", " "]);
    }

    #[test]
    fn format_characters_are_dropped() {
        assert_eq!(code("a\u{202e}b\u{200b}c", 4, 0), ["|", "a", "b", "c", " "]);
    }

    #[test]
    fn control_characters_take_a_cell() {
        assert_eq!(code("a\x07b", 4, 0), ["|", "a", "�", "b", " "]);
        assert_eq!(code("\0\u{301}", 2, 0), ["|", "�", " "]);
    }

    #[test]
    fn combining_characters_of_hidden_characters_stay_hidden() {
        // The base character is scrolled off, so its mark must not join the
        // gutter or the next character.
        assert_eq!(code("e\u{301}x", 2, 1), ["|", "x", " "]);
        assert_eq!(code("\u{301}x", 2, 0), ["|", "x", " "]);
    }
}
