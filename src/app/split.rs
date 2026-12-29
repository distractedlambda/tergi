//! Splitting a commit: the mode in which the user picks the changes of a
//! commit that go into a new commit, before or after it.
//!
//! While it lasts, the detail pane shows the commit, and the other panes
//! fade and take no input. Every command goes through `allows`, so only
//! the ones that pick changes, move around the commit or change how it is
//! shown can run. `design/rewriting-history.md` describes the whole of it.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use bstr::{BStr, BString};
use crossterm::event::KeyCode;

use super::cmd::{ActionDef, Cmd, Key, Purpose, Unit, act, all_changed_lines};
use super::doc::{Depth, Section, Source};
use super::{After, App, Focus, Level, Selected};
use crate::git::ObjectId;
use crate::git::diff::{DiffLine, FileDiff, LineKind};
use crate::git::rebase::Outcome;
use crate::git::split::{self, Spec};

/// A changed line, by its number on its own side: the old side for a
/// removed line, and the new side for an added one. Unlike its place in
/// the hunks, that stays the same when the diff loads again with another
/// number of context lines.
type LineKey = (LineKind, u32);

fn key(l: &DiffLine) -> Option<LineKey> {
    match l.kind {
        LineKind::Add => l.new_no.map(|n| (LineKind::Add, n)),
        LineKind::Del => l.old_no.map(|n| (LineKind::Del, n)),
        LineKind::Context => None,
    }
}

/// How much of a file, a hunk or a row is picked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Picked {
    None,
    Some,
    All,
}

/// A commit being split, and the changes picked for the new commit so
/// far. Files are kept by path, which is enough because the pane shows
/// the commit without renames (`commit::load_plain`), so each path is
/// one file.
pub struct Split {
    pub commit: ObjectId,
    /// Files picked as a whole, which are the ones whose changes can only
    /// be split out together (`split::whole_only`). A file that was too
    /// large to show can be picked so, and then loaded in full. Picking
    /// its lines then starts from all of them.
    whole: HashSet<BString>,
    /// The picked lines of the other files.
    lines: HashMap<BString, HashSet<LineKey>>,
    /// The message written for the new commit so far. It is kept while
    /// the editor is closed, so that going back to picking doesn't lose it.
    pub message: Option<String>,
    /// The pane that had focus before the split started, to give it back.
    focus: Focus,
}

impl Split {
    pub fn is_empty(&self) -> bool {
        self.whole.is_empty() && self.lines.is_empty()
    }

    /// Whether line `l` of file `f` is picked.
    pub fn line(&self, f: &FileDiff, l: &DiffLine) -> bool {
        if l.kind == LineKind::Context {
            return false;
        }
        let path = f.path();
        self.whole.contains(path)
            || key(l).is_some_and(|k| self.lines.get(path).is_some_and(|s| s.contains(&k)))
    }

    /// How much of the changed lines in `hunks` of `f` is picked.
    pub fn hunks(&self, f: &FileDiff, hunks: std::ops::Range<usize>) -> Picked {
        if self.whole.contains(f.path()) {
            return Picked::All;
        }
        let Some(set) = self.lines.get(f.path()) else {
            return Picked::None;
        };
        let (mut total, mut picked) = (0, 0);
        for h in f.hunks.get(hunks).unwrap_or_default() {
            for l in &h.lines {
                if let Some(k) = key(l) {
                    total += 1;
                    picked += usize::from(set.contains(&k));
                }
            }
        }
        amount(picked, total)
    }

    /// How much of file `f` is picked.
    pub fn file(&self, f: &FileDiff) -> Picked {
        self.hunks(f, 0..f.hunks.len())
    }

    /// Pick the changed lines `lines` of file `f`, or take them out again
    /// if they are all picked already. A file whose changes can only be
    /// split out together is picked or taken out as a whole.
    fn toggle(&mut self, f: &FileDiff, lines: &[(usize, usize)]) {
        let path = f.path().to_owned();
        if split::whole_only(f) {
            if !self.whole.remove(&path) {
                self.whole.insert(path);
            }
            return;
        }
        let keys: Vec<LineKey> = lines
            .iter()
            .filter_map(|&(h, l)| f.hunks.get(h)?.lines.get(l))
            .filter_map(key)
            .collect();
        let mut set = self.lines.remove(&path).unwrap_or_default();
        if self.whole.remove(&path) {
            set.extend(f.hunks.iter().flat_map(|h| &h.lines).filter_map(key));
        }
        if keys.iter().all(|k| set.contains(k)) {
            for k in &keys {
                set.remove(k);
            }
        } else {
            set.extend(keys);
        }
        if !set.is_empty() {
            self.lines.insert(path, set);
        }
    }

    /// The files that have something picked, and the number of changed
    /// lines picked in them.
    pub fn counts(&self, files: &[Arc<FileDiff>]) -> (usize, usize) {
        let (mut n, mut lines) = (0, 0);
        for f in files {
            let path: &BStr = f.path();
            if self.whole.contains(path) {
                let (a, r) = f.added_removed();
                n += 1;
                lines += a + r;
            } else if let Some(set) = self.lines.get(path) {
                n += 1;
                lines += set.len();
            }
        }
        (n, lines)
    }

    /// What to tell git, for the files of the commit's diff.
    fn spec(&self, files: &[Arc<FileDiff>], message: String, before: bool) -> Spec {
        let mut spec = Spec {
            commit: self.commit,
            message,
            before,
            files: Vec::new(),
            lines: Vec::new(),
        };
        for f in files {
            if self.whole.contains(f.path()) {
                spec.files.push(f.clone());
                continue;
            }
            if split::whole_only(f) {
                continue;
            }
            let picked: Vec<(usize, usize)> = all_changed_lines(f, 0..f.hunks.len())
                .into_iter()
                .filter(|&(h, l)| self.line(f, &f.hunks[h].lines[l]))
                .collect();
            if picked.is_empty() {
                continue;
            }
            // With every line picked, the file's mode goes with them, and
            // the whole file is simpler to move than a patch.
            if self.file(f) == Picked::All {
                spec.files.push(f.clone());
            } else {
                spec.lines.push((f.clone(), picked));
            }
        }
        spec
    }
}

/// The changes that the cursor is on: a file, and the changed lines in it,
/// with what to call them.
struct AtCursor {
    file: Arc<FileDiff>,
    lines: Vec<(usize, usize)>,
    /// "file", "hunk", "line" or "lines".
    noun: &'static str,
}

impl AtCursor {
    fn new(file: Arc<FileDiff>, lines: Vec<(usize, usize)>, noun: &'static str) -> AtCursor {
        AtCursor { file, lines, noun }
    }
}

fn amount(picked: usize, total: usize) -> Picked {
    match picked {
        0 => Picked::None,
        n if n == total => Picked::All,
        _ => Picked::Some,
    }
}

/// Whether `cmd` can run while a commit is being split. These pick
/// changes, finish or stop the split, move around the detail pane or
/// change how things are shown. Everything else waits until the split
/// is over.
pub fn allows(cmd: &Cmd) -> bool {
    match cmd {
        Cmd::Confirmed(inner) => allows(inner),
        Cmd::Focus(f) => *f == Focus::Detail,
        Cmd::Quit
        | Cmd::Suspend
        | Cmd::Refresh
        | Cmd::Help
        | Cmd::Palette
        | Cmd::CommandLog
        | Cmd::ContextMenu
        | Cmd::ToggleSidebar
        | Cmd::ToggleZoom
        | Cmd::ToggleSplit
        | Cmd::ChooseTheme
        | Cmd::SetTheme(_)
        | Cmd::PreviewTheme(_)
        | Cmd::RevertTheme
        | Cmd::ChooseContextLines
        | Cmd::ChooseTabWidth
        | Cmd::ChooseTextWidth
        | Cmd::ToggleRelativeDates
        | Cmd::ToggleRainbowIdentifiers
        | Cmd::ToggleVimKeys
        | Cmd::ToggleTerminalTitle
        | Cmd::CloseOverlay
        | Cmd::SubmitInput
        | Cmd::CopyHash(_)
        | Cmd::ToggleFold
        | Cmd::FoldAll
        | Cmd::LoadFull
        | Cmd::OpenInEditor(_)
        | Cmd::StartSelect
        | Cmd::Descend
        | Cmd::Ascend
        | Cmd::NextHunk(_)
        | Cmd::NextFile(_)
        | Cmd::MoveHunkEdge { .. }
        | Cmd::ResetHunkEdges
        | Cmd::TogglePick
        | Cmd::SplitOut(_)
        | Cmd::StopSplit => true,
        _ => false,
    }
}

impl App {
    /// Start splitting commit `id`, which `split::check` found can be
    /// split. If the user has moved on to something else while git was
    /// checking, nothing happens.
    pub fn start_split(&mut self, id: ObjectId) {
        if self.split.is_some()
            || self.history.selected != Selected::Commit(id)
            || !self.overlays.is_empty()
            || self.planner.is_some()
            || self.edit.is_some()
        {
            return;
        }
        self.stop_marking();
        self.split = Some(Split {
            commit: id,
            whole: HashSet::new(),
            lines: HashMap::new(),
            message: None,
            focus: self.focus,
        });
        self.show_source(Source::Split(id));
        self.focus = Focus::Detail;
    }

    /// Stop splitting, and show what the history selects again.
    pub fn end_split(&mut self) {
        let Some(s) = self.split.take() else {
            return;
        };
        self.edit = None;
        self.detail.hide_message = false;
        self.focus = s.focus;
        self.show_selected();
    }

    /// The commit's files, if the pane shows the commit being split.
    fn split_files(&self) -> Option<&[Arc<FileDiff>]> {
        let s = self.split.as_ref()?;
        let c = self.detail.commit.as_ref()?;
        (self.detail.source == Source::Split(s.commit) && c.id == s.commit)
            .then_some(c.files.as_slice())
    }

    /// The changes that the cursor and the line selection are on.
    fn pick_at_cursor(&self) -> Option<AtCursor> {
        let files = self.split_files()?;
        let unit = self.detail.unit_at_cursor(|s| self.section_files(s))?;
        Some(match unit {
            Unit::File(_, path) => {
                let f = files.iter().find(|f| f.path() == path)?.clone();
                let lines = all_changed_lines(&f, 0..f.hunks.len());
                AtCursor::new(f, lines, "file")
            }
            Unit::Hunk(_, f, hunks) => {
                let lines = all_changed_lines(&f, hunks);
                AtCursor::new(f, lines, "hunk")
            }
            Unit::Lines(_, f, lines) => {
                let noun = if lines.len() == 1 { "line" } else { "lines" };
                AtCursor::new(f, lines, noun)
            }
            Unit::Section(_) | Unit::Files(..) => return None,
        })
    }

    fn toggle_pick(&mut self) {
        let Some(AtCursor { file: f, lines, .. }) = self.pick_at_cursor() else {
            return;
        };
        if let Some(s) = &mut self.split {
            s.toggle(&f, &lines);
        }
        self.detail.anchor = None;
    }

    /// The message the editor starts with: the co-author lines of the
    /// commit, below room for a subject.
    fn split_prefill(&self) -> String {
        let message = self
            .detail
            .commit
            .as_ref()
            .map_or("", |c| c.message.as_str());
        let lines = split::co_authors(message);
        if lines.is_empty() {
            String::new()
        } else {
            format!("\n\n{}", lines.join("\n"))
        }
    }

    /// Ask for the message of the new commit, which goes before the commit
    /// or after it.
    fn split_out(&mut self, before: bool) {
        let Some(files) = self.split_files() else {
            self.set_status("Wait for the commit to load", Level::Warn);
            return;
        };
        let Some(s) = &self.split else { return };
        if s.is_empty() {
            self.set_status(
                "Pick the changes for the new commit first (space)",
                Level::Warn,
            );
            return;
        }
        if files.iter().all(|f| s.file(f) == Picked::All) {
            self.set_status(
                "Every change is picked. Leave some of them in the commit.",
                Level::Warn,
            );
            return;
        }
        let short = s.commit.short();
        let saved = s.message.clone();
        let place = if before { "before" } else { "after" };
        let title = format!("New commit {place} {short}");
        let hint = "with the picked changes";
        let prefill = self.split_prefill();
        let initial = saved.unwrap_or_else(|| prefill.clone());
        let shown = self.detail.source;
        self.open_edit(shown, &title, hint, &initial, Purpose::Split { before });
        // The subject goes above the co-authors.
        if initial == prefill
            && let Some(e) = &mut self.edit
        {
            e.input.text.move_to_start();
        }
    }

    /// Split the commit, with `message` for the new commit, which the
    /// editor gave back.
    pub(super) fn finish_split(&mut self, before: bool, message: String) {
        let prefill = self.split_prefill();
        let Some(s) = &mut self.split else { return };
        s.message = Some(message.clone());
        if message.trim() == prefill.trim() {
            self.set_status("Write a message for the new commit", Level::Warn);
            self.split_out(before);
            return;
        }
        let (Some(files), Some(s)) = (self.split_files(), &self.split) else {
            return;
        };
        let spec = s.spec(files, message, before);
        let exe = self.repo.exe.clone();
        let short = s.commit.short();
        self.spawn_op("Split commit", After::EndSplit, move |r, _| async move {
            Ok(match split::split(&r.git, &exe, &spec).await? {
                Outcome::Done => format!("Split {short} in two"),
                Outcome::Stopped => "Stopped. Make your changes, then continue (,C).".to_string(),
            })
        });
    }

    /// Keep what the editor had, for when it opens again.
    pub(super) fn keep_split_message(&mut self, text: String) {
        if let Some(s) = &mut self.split {
            s.message = Some(text);
        }
    }

    pub(super) fn run_split_cmd(&mut self, cmd: &Cmd) {
        match cmd {
            Cmd::TogglePick => self.toggle_pick(),
            Cmd::SplitOut(before) => self.split_out(*before),
            Cmd::StopSplit => {
                self.end_split();
                self.set_status("Stopped splitting", Level::Info);
            }
            _ => {}
        }
    }

    /// The actions while a commit is being split.
    pub(super) fn split_actions(&self) -> Vec<ActionDef> {
        let mut v = Vec::new();
        if let (
            Some(AtCursor {
                file: f,
                lines,
                noun,
            }),
            Some(s),
        ) = (self.pick_at_cursor(), &self.split)
        {
            let picked = if split::whole_only(&f) {
                s.file(&f) == Picked::All
            } else {
                lines
                    .iter()
                    .filter_map(|&(h, l)| f.hunks.get(h)?.lines.get(l))
                    .all(|l| s.line(&f, l))
            };
            let noun = if split::whole_only(&f) { "file" } else { noun };
            let label = if picked {
                format!("Unpick {noun}")
            } else {
                format!("Pick {noun}")
            };
            v.push(
                act(Some(Key::ch(' ')), label, Cmd::TogglePick)
                    .hint()
                    .keyed(),
            );
        }
        v.extend([
            act(Some(Key::ch('b')), "Split out before", Cmd::SplitOut(true))
                .hint()
                .keyed(),
            act(Some(Key::ch('a')), "Split out after", Cmd::SplitOut(false))
                .hint()
                .keyed(),
        ]);
        // Esc goes back out of the hunks and lines first.
        let depth = self.detail.depth();
        let stop = act(
            Some(Key::code(KeyCode::Esc)),
            "Stop splitting",
            Cmd::StopSplit,
        )
        .direct();
        v.push(stop.hint_if(depth == Depth::Files));
        if depth != Depth::Files {
            v.push(
                act(Some(Key::ch('v')), "Select lines", Cmd::StartSelect)
                    .hint()
                    .direct(),
            );
        }
        // Space, which folds elsewhere, picks here.
        v.push(act(Some(Key::ch('f')), "Fold or unfold file", Cmd::ToggleFold).direct());
        v.extend(
            self.detail_nav_actions(depth)
                .into_iter()
                .filter(|a| !matches!(a.cmd, Cmd::ToggleFold))
                .filter(|a| !(a.cmd == Cmd::Ascend && depth == Depth::Files)),
        );
        if let Source::Split(id) = self.detail.source {
            v.push(act(
                Some(Key::ch('y')),
                "Copy commit hash",
                Cmd::CopyHash(id),
            ));
        }
        if let Some((sec, fi)) = self
            .detail
            .rows
            .get(self.detail.cursor)
            .and_then(|r| r.file())
            && sec == Section::Commit
            && let Some(f) = self.section_files(sec).get(fi)
            && f.new_path.is_some()
        {
            v.push(act(
                Some(Key::ch('o')),
                "Open file in editor",
                Cmd::OpenInEditor(f.path().to_owned()),
            ));
        }
        v
    }

    /// Whether line `l` of file `f` is picked for the new commit. It never
    /// is when no commit is being split.
    pub fn split_line(&self, f: &FileDiff, l: &DiffLine) -> bool {
        self.split.as_ref().is_some_and(|s| s.line(f, l))
    }
}
