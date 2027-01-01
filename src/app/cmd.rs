//! Commands and the actions that trigger them.
//!
//! Each pane describes its actions as a list of `ActionDef`s built from the
//! current selection. The same list drives key handling, the right-click
//! menu, the `?` help menu, the hint bar and the command palette.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::ops::Range;
use std::sync::Arc;

use bstr::{BStr, BString, ByteSlice as _};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;

use super::doc::{Depth, Row, Section, Source};
use super::input::Target;
use super::planner::{PlanAction, Planner};
use super::{After, App, AppEvent, Focus, HISTORY_ROW_HEIGHT, Level, Refused, Selected, Suspend};
use crate::config;
use crate::git::ObjectId;
use crate::git::diff::FileDiff;
use crate::git::diff::FileTexts;
use crate::git::ops::{self, ApplyMode, ResetMode};
use crate::git::rebase::{self, Aborted, Action, Outcome, RepoState};
use crate::git::refs::{Branch, Refs, RemoteBranch, Tag, short_ref};
use crate::ui::list::ListScroll;
use crate::ui::prose::{Name, Prose, prose};
use crate::ui::textarea::TextArea;
use crate::util::{fs_path, os_str};

/// Part of the working directory's changes, to stage, unstage or discard.
///
/// A unit can wait in a menu or a confirmation dialog while the status
/// reloads and the file lists change. So it names a file by its path, not
/// by its place in a list. Hunks and lines keep the diff they were chosen
/// from, and the patch is built from that diff. If the file has changed
/// since then where the patch applies, `git apply` refuses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unit {
    Section(Section),
    File(Section, BString),
    /// Files by path. Discarding a whole section turns into this when the
    /// dialog asking about it opens. That way it only discards the files
    /// the dialog names, and not ones that show up while it's open.
    Files(Section, Vec<BString>),
    /// A hunk as the pane shows it, which is one or more of git's.
    Hunk(Section, Arc<FileDiff>, Range<usize>),
    /// `(hunk, line)` indexes into the diff.
    Lines(Section, Arc<FileDiff>, Vec<(usize, usize)>),
}

impl Unit {
    pub fn section(&self) -> Section {
        match self {
            Unit::Section(s)
            | Unit::File(s, _)
            | Unit::Files(s, _)
            | Unit::Hunk(s, ..)
            | Unit::Lines(s, ..) => *s,
        }
    }

    fn noun(&self) -> &'static str {
        match self {
            Unit::Section(_) => "all",
            Unit::File(..) => "file",
            Unit::Files(_, p) if p.len() == 1 => "file",
            Unit::Files(..) => "files",
            Unit::Hunk(..) => "hunk",
            Unit::Lines(_, _, l) if l.len() == 1 => "line",
            Unit::Lines(..) => "lines",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullMode {
    Default,
    FfOnly,
    Rebase,
    Merge,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    Quit,
    Suspend,
    Refresh,
    Help,
    Palette,
    CommandLog,
    ContextMenu,
    /// Open the menu of git operations.
    RepoMenu,
    ToggleSidebar,
    /// Make the focused pane fill the window, or show all panes again.
    ToggleZoom,
    ToggleSplit,
    ChooseTheme,
    /// Switch to a theme and save it.
    SetTheme(&'static str),
    /// Show a theme without saving it.
    PreviewTheme(&'static str),
    /// Go back to the saved theme.
    RevertTheme,
    ChooseContextLines,
    ChooseTabWidth,
    ChooseTextWidth,
    ToggleRelativeDates,
    ToggleRainbowIdentifiers,
    ToggleVimKeys,
    ToggleTerminalTitle,
    FocusNext,
    FocusPrev,
    Focus(Focus),
    ShowWorkdir,
    Confirmed(Box<Cmd>),
    /// Close the top dialog. Used by Cancel and OK buttons.
    CloseOverlay,
    SubmitInput,

    /// Open the fetch dialog.
    Fetch,
    /// Open the fetch dialog for one remote, which only asks whether to
    /// prune.
    FetchRemote(BString),
    /// Fetch these remotes, which were configured when the user chose
    /// this.
    FetchRemotes {
        remotes: Vec<BString>,
        prune: bool,
    },
    Pull(PullMode),
    PullMenu,
    /// Push the branch to its upstream. It was checked out when the user
    /// chose this. A branch without an upstream asks which remote to
    /// push to first, and the branch there becomes its upstream.
    Push {
        branch: BString,
        force: bool,
    },
    PushMenu,
    /// Open the dialog that pushes the branch to a remote it names, or to
    /// all of them.
    PushToDialog(BString),
    /// Push the branch to each of these remotes, which were configured
    /// when the user chose this.
    PushTo {
        branch: BString,
        remotes: Vec<BString>,
        opts: ops::PushOpts,
    },

    Reword(ObjectId),
    Squash(ObjectId),
    Fixup(ObjectId),
    Drop(ObjectId),
    Edit(ObjectId),
    /// Take the commit off the branch with its changes staged and its
    /// message in the message box (`rebase::edit_contents`).
    EditContents(ObjectId),
    /// Start splitting the commit in two (`App::start_split`).
    SplitCommit(ObjectId),
    /// Pick the file, hunk or lines at the cursor for the new commit of a
    /// split, or take them out again.
    TogglePick,
    /// Ask for the message of the new commit of a split, which goes before
    /// the commit if this is true, and after it otherwise.
    SplitOut(bool),
    /// Stop splitting the commit, and forget what was picked.
    StopSplit,
    Move(ObjectId, bool),
    Planner(ObjectId),
    CheckoutCommit(ObjectId),
    /// Ask for the name of a new branch at this ref, given by its full
    /// name, or at this commit.
    NewBranch(BString),
    NewTag(ObjectId),
    CherryPick(ObjectId),
    Revert(ObjectId),
    /// Fast-forward the branch, which was checked out when the user chose
    /// this, to the commit.
    FastForward {
        branch: BString,
        to: ObjectId,
    },
    ResetMenu(ObjectId),
    Reset(ObjectId, ResetMode),
    CopyHash(ObjectId),
    /// Copy text, such as a commit message, to the clipboard. `what` names
    /// it in the status bar.
    CopyText {
        text: String,
        what: &'static str,
    },
    /// Start editing a commit message with the cursor at its end or its
    /// start: the message box's, or, with a commit, a new reword's.
    EditMessage {
        commit: Option<ObjectId>,
        at_end: bool,
    },
    AmendInto(ObjectId),
    /// Start a range of commits in the history, or cancel the one that
    /// has started.
    SelectCommits,
    /// Add the selected commit to the selection of commits or take it
    /// out, or keep the range that has started.
    ToggleCommit,
    /// End the selection of commits.
    StopSelecting,
    // These act on several commits, which are listed newest first.
    SquashCommits(Vec<ObjectId>),
    FixupCommits(Vec<ObjectId>),
    DropCommits(Vec<ObjectId>),
    CherryPickCommits(Vec<ObjectId>),
    RevertCommits(Vec<ObjectId>),
    CopyHashes(Vec<ObjectId>),
    JumpTo(ObjectId),

    Stage(Unit),
    Unstage(Unit),
    Discard(Unit),
    /// Take changed lines of the diff that the pane shows for a commit, a
    /// stash or a comparison back out of the working tree. The lines are
    /// sorted `(hunk, line)` indexes into `file`, and `noun` names what
    /// they are.
    RevertChanges {
        file: Arc<FileDiff>,
        lines: Vec<(usize, usize)>,
        noun: &'static str,
    },
    StageAll,
    UnstageAll,
    Commit,
    CommitAll,
    ToggleAmend,
    FocusMessage,
    StashPush,
    /// Ask for a message, then stash the changes to one file.
    StashFile(BString),
    ToggleFold,
    FoldAll,
    LoadFull,
    OpenInEditor(BString),
    TakeSide(BString, bool),
    MarkResolved(BString),
    StartSelect,
    /// Go one level into the detail pane: from a file to its hunks, or
    /// from a hunk to its lines.
    Descend,
    /// Go one level out of the detail pane, and from the files back to
    /// the history.
    Ascend,
    NextHunk(bool),
    NextFile(bool),
    /// Move the top or bottom edge of the hunk at the cursor by one line,
    /// out from its middle or in towards it.
    MoveHunkEdge {
        top: bool,
        out: bool,
    },
    /// Show the hunks of the file at the cursor as git gives them.
    ResetHunkEdges,

    // Ref names needn't be UTF-8, so these keep them as bytes.
    Checkout(BString),
    CheckoutRemote(BString, BString),
    RenameBranch(BString),
    /// Delete a branch, forced (`git branch -D`) if the flag is set. Only
    /// git refusing the unforced one leads to the forced one (`Refused`).
    DeleteBranch(BString, bool),
    DeleteRemoteBranch(BString, BString),
    SetUpstream(BString),
    /// Merge the branch with this full name, such as `refs/heads/main`. A
    /// tag can have the same short name, and git would take that.
    Merge(BString),
    /// Rebase onto the branch with this full name, or onto this commit.
    RebaseOnto(BString),
    DeleteTag(BString),
    PushTag(BString),
    StashApply(ObjectId, bool),
    StashDrop(ObjectId),
    /// Fold or unfold a header or a remote in the sidebar.
    ToggleSideSection(SideKey),
    /// Hide a branch from the history, or show it again. This holds its
    /// full name, such as `refs/heads/main`.
    SetHidden(BString, bool),
    /// Hide a stash from the history, or show it again.
    SetStashHidden(ObjectId, bool),
    ShowAllHidden,

    ContinueOp,
    AbortOp,
    SkipOp,

    PlanSet(PlanAction),
    PlanMove(bool),
    PlanStart,
    PlanCancel,

    /// Open a menu of these actions. Chosen from another menu, it opens
    /// beside that one as a submenu (`Menu::submenu`).
    Submenu {
        title: String,
        items: Vec<ActionDef>,
    },
}

impl Cmd {
    /// What a menu with `Menu::preview` set runs when this item is
    /// selected but not yet chosen.
    pub fn preview(&self) -> Cmd {
        match self {
            Cmd::SetTheme(id) => Cmd::PreviewTheme(id),
            other => other.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Key {
    pub code: KeyCode,
    pub ctrl: bool,
    pub alt: bool,
}

impl Key {
    pub const fn ch(c: char) -> Key {
        Key {
            code: KeyCode::Char(c),
            ctrl: false,
            alt: false,
        }
    }
    pub const fn ctrl(c: char) -> Key {
        Key {
            code: KeyCode::Char(c),
            ctrl: true,
            alt: false,
        }
    }
    pub const fn alt(c: char) -> Key {
        Key {
            code: KeyCode::Char(c),
            ctrl: false,
            alt: true,
        }
    }
    pub const fn code(code: KeyCode) -> Key {
        Key {
            code,
            ctrl: false,
            alt: false,
        }
    }

    pub fn matches(&self, ev: &KeyEvent) -> bool {
        let ctrl = ev.modifiers.contains(KeyModifiers::CONTROL);
        let alt = ev.modifiers.contains(KeyModifiers::ALT);
        let code = match ev.code {
            // Some terminals report Shift+Tab as Tab with Shift.
            KeyCode::Tab if ev.modifiers.contains(KeyModifiers::SHIFT) => KeyCode::BackTab,
            c => c,
        };
        code == self.code && ctrl == self.ctrl && alt == self.alt
    }

    pub fn label(&self) -> String {
        let base = match self.code {
            KeyCode::Char(' ') => "space".to_string(),
            KeyCode::Char(c) => c.to_string(),
            KeyCode::Enter => "enter".into(),
            KeyCode::Esc => "esc".into(),
            KeyCode::Tab => "tab".into(),
            KeyCode::BackTab => "shift+tab".into(),
            KeyCode::Up => "↑".into(),
            KeyCode::Down => "↓".into(),
            KeyCode::F(n) => format!("F{n}"),
            other => format!("{other:?}").to_lowercase(),
        };
        let mut s = String::new();
        if self.ctrl {
            s.push_str("ctrl+");
        }
        if self.alt {
            s.push_str("alt+");
        }
        s.push_str(&base);
        s
    }
}

/// What the user presses before an action's key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
    /// Nothing. The key works by itself.
    Direct,
    /// `.`, which opens the menu for the selection.
    Dot,
    /// `,`, which opens the menu of git operations.
    Comma,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionDef {
    pub key: Option<Key>,
    pub label: String,
    pub cmd: Cmd,
    pub enabled: bool,
    pub via: Via,
    /// Show in the right-click menu, which `.` also opens.
    pub menu: bool,
    /// Show in the hint bar at the bottom.
    pub hint: bool,
}

/// An action on the selection. Its key works in the menu that `.` and the
/// right mouse button open.
pub(super) fn act(key: Option<Key>, label: impl Into<String>, cmd: Cmd) -> ActionDef {
    ActionDef {
        key,
        label: label.into(),
        cmd,
        enabled: true,
        via: Via::Dot,
        menu: true,
        hint: false,
    }
}

impl ActionDef {
    pub(super) fn hint(mut self) -> Self {
        self.hint = true;
        self
    }
    pub(super) fn hint_if(mut self, on: bool) -> Self {
        self.hint = on;
        self
    }
    /// The key works by itself, and the action isn't in the menu.
    pub(super) fn direct(mut self) -> Self {
        self.via = Via::Direct;
        self.menu = false;
        self
    }
    /// The key works by itself, and the action is in the menu too.
    pub(super) fn keyed(mut self) -> Self {
        self.via = Via::Direct;
        self
    }
    fn comma(mut self) -> Self {
        self.via = Via::Comma;
        self.menu = false;
        self
    }
    fn enabled(mut self, on: bool) -> Self {
        self.enabled = on;
        self
    }

    /// The keys to press for this action from the pane, such as `.r` or
    /// `,F`.
    pub fn keys_label(&self) -> Option<String> {
        let k = self.key?.label();
        Some(match self.via {
            Via::Direct => k,
            Via::Dot => format!(".{k}"),
            Via::Comma => format!(",{k}"),
        })
    }
}

pub struct Menu {
    pub title: Option<String>,
    pub items: Vec<ActionDef>,
    pub selected: usize,
    /// Where the menu's top left corner goes. Menus opened from the
    /// keyboard have none and sit in the middle of the screen.
    pub anchor: Option<(u16, u16)>,
    pub scroll: ListScroll,
    /// When set, moving the selection runs the preview of the selected
    /// item's command (`Cmd::preview`) right away, and closing the menu
    /// without choosing runs this one to undo that.
    pub preview: Option<Cmd>,
    /// The `?` list. It shows every key with what comes before it, and
    /// pressing a key there doesn't run anything, because the same key
    /// can mean different things after `.` and after `,`.
    pub help: bool,
    /// Whether this is a submenu of the menu under it in
    /// `App::overlays`. It is drawn beside that menu's selected item,
    /// which opened it, and choosing something in it closes both.
    pub submenu: bool,
    /// Where the menu was last drawn.
    pub area: Rect,
}

impl Menu {
    pub fn new(title: Option<String>, items: Vec<ActionDef>) -> Menu {
        Menu {
            title,
            items,
            selected: 0,
            anchor: None,
            scroll: ListScroll::default(),
            preview: None,
            help: false,
            submenu: false,
            area: Rect::default(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum Purpose {
    NewBranch {
        /// The full name of a ref, or a commit id.
        at: BString,
    },
    RenameBranch(BString),
    NewTag(ObjectId),
    Reword(ObjectId),
    Squash(ObjectId),
    SquashCommits(Vec<ObjectId>),
    StashPush,
    StashFile(BString),
    SetUpstream(BString),
    /// The message for the planner row with this commit.
    PlannerMessage(ObjectId),
    /// The message of the new commit of a split, which goes before the
    /// commit, or after it.
    Split {
        before: bool,
    },
    ContextLines,
    TabWidth,
    TextWidth,
}

impl Purpose {
    /// Whether submitting the text runs an operation, perhaps after a
    /// question.
    fn starts_op(&self) -> bool {
        match self {
            Purpose::NewBranch { .. }
            | Purpose::RenameBranch(_)
            | Purpose::NewTag(_)
            | Purpose::Reword(_)
            | Purpose::Squash(_)
            | Purpose::SquashCommits(_)
            | Purpose::StashPush
            | Purpose::StashFile(_)
            | Purpose::SetUpstream(_)
            | Purpose::Split { .. } => true,
            Purpose::PlannerMessage(_)
            | Purpose::ContextLines
            | Purpose::TabWidth
            | Purpose::TextWidth => false,
        }
    }
}

#[derive(Clone)]
pub struct InputBox {
    pub title: String,
    pub hint: Prose,
    pub text: TextArea,
    pub purpose: Purpose,
}

/// A commit message that the user is editing for a reword or a squash. It
/// is drawn at the top of the detail pane, in place of the message of the
/// commit that the pane shows. While it is open, it gets all the keys.
pub struct MessageEdit {
    pub input: InputBox,
    /// The commit, or the comparison, that the detail pane showed when the
    /// edit started. If the pane moves to something else, the edit ends.
    pub shown: Source,
    /// The pane that had focus before, to give it back afterwards.
    pub focus: Focus,
}

/// What the user wrote for the operation that is running. If that fails,
/// it opens again (`App::reopen_draft`).
pub enum Draft {
    Input(InputBox),
    Edit(MessageEdit),
    Plan(Planner),
}

/// The dialog that `Cmd::Fetch` opens. It has a box to check for each
/// remote, and one more for `--prune`. It starts with the choices that
/// the last fetch from it used (`App::fetch`).
///
/// `Cmd::FetchRemote` opens it for one remote. Then it has no boxes for
/// the remotes, only the one for `--prune`, which shares its choice with
/// the dialog for all remotes.
pub struct FetchDialog {
    /// Each configured remote, and whether to fetch it. Empty when the
    /// dialog is for one remote.
    pub remotes: Vec<(BString, bool)>,
    /// The one remote to fetch, if the dialog is only for it.
    pub single: Option<BString>,
    pub prune: bool,
    /// The row with the cursor: one of the remotes, or the prune box,
    /// which comes after them.
    pub selected: usize,
    /// How far the remotes are scrolled, when they don't all fit.
    pub scroll: ListScroll,
}

impl FetchDialog {
    /// The remotes, and then the prune box.
    pub fn rows(&self) -> usize {
        self.remotes.len() + 1
    }

    /// Whether row `i` is checked.
    pub fn checked(&self, i: usize) -> bool {
        match self.remotes.get(i) {
            Some((_, on)) => *on,
            None => self.prune,
        }
    }

    /// Check or uncheck the box in row `i`.
    pub fn toggle(&mut self, i: usize) {
        let n = self.remotes.len();
        match self.remotes.get_mut(i) {
            Some((_, on)) => *on = !*on,
            None if i == n => self.prune = !self.prune,
            None => {}
        }
    }

    /// The remotes to fetch.
    pub fn chosen(&self) -> Vec<BString> {
        if let Some(r) = &self.single {
            return vec![r.clone()];
        }
        self.remotes
            .iter()
            .filter(|(_, on)| *on)
            .map(|(r, _)| r.clone())
            .collect()
    }
}

/// The dialog that `Cmd::PushToDialog` opens. It lists the configured
/// remotes, and "All remotes" after them when there are several, to
/// choose one of. Then come a box for making the branch on the chosen
/// remote the upstream, and one for `--force-with-lease`. Each time it
/// opens, the boxes start out the same way: the upstream box is checked
/// only for a branch without an upstream, and force is unchecked.
pub struct PushDialog {
    pub branch: BString,
    pub remotes: Vec<BString>,
    /// The chosen row of the list: one of `remotes`, or "All remotes" at
    /// `remotes.len()`.
    pub target: usize,
    pub set_upstream: bool,
    pub force: bool,
    /// The row with the cursor: one of the list, or one of the two boxes,
    /// which come after it.
    pub selected: usize,
    /// How far the list is scrolled, when it doesn't all fit.
    pub scroll: ListScroll,
}

/// A row of the push dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushRow {
    Remote(usize),
    All,
    Upstream,
    Force,
}

impl PushDialog {
    /// The rows of the list: the remotes, and "All remotes" when there
    /// is more than one.
    pub fn list_len(&self) -> usize {
        let n = self.remotes.len();
        n + usize::from(n > 1)
    }

    /// The list, then the two boxes.
    pub fn rows(&self) -> usize {
        self.list_len() + 2
    }

    pub fn row(&self, i: usize) -> PushRow {
        let n = self.remotes.len();
        let l = self.list_len();
        match i {
            i if i < n => PushRow::Remote(i),
            i if i < l => PushRow::All,
            i if i == l => PushRow::Upstream,
            _ => PushRow::Force,
        }
    }

    /// Whether the upstream box applies. A branch has one upstream, so it
    /// doesn't when pushing to all the remotes.
    pub fn upstream_applies(&self) -> bool {
        self.target < self.remotes.len()
    }

    /// Whether row `i` is checked, or chosen.
    pub fn checked(&self, i: usize) -> bool {
        match self.row(i) {
            PushRow::Remote(_) | PushRow::All => self.target == i,
            PushRow::Upstream => self.set_upstream && self.upstream_applies(),
            PushRow::Force => self.force,
        }
    }

    /// Choose row `i` of the list, or check or uncheck its box.
    pub fn toggle(&mut self, i: usize) {
        match self.row(i) {
            PushRow::Remote(_) | PushRow::All => self.target = i,
            PushRow::Upstream if self.upstream_applies() => self.set_upstream = !self.set_upstream,
            PushRow::Upstream => {}
            PushRow::Force => self.force = !self.force,
        }
    }

    /// The command that pushes what the dialog chose.
    pub fn cmd(&self) -> Cmd {
        let remotes = match self.remotes.get(self.target) {
            Some(r) => vec![r.clone()],
            None => self.remotes.clone(),
        };
        Cmd::PushTo {
            branch: self.branch.clone(),
            remotes,
            opts: ops::PushOpts {
                dest: None,
                set_upstream: self.set_upstream && self.upstream_applies(),
                force: self.force,
            },
        }
    }
}

pub enum Overlay {
    Menu(Menu),
    Confirm {
        title: String,
        body: Prose,
        yes: Cmd,
        yes_label: String,
    },
    Input(InputBox),
    Fetch(FetchDialog),
    Push(PushDialog),
    Palette {
        input: TextArea,
        items: Vec<ActionDef>,
        selected: usize,
        scroll: ListScroll,
    },
    Log {
        scroll: usize,
    },
    Message {
        title: String,
        body: Prose,
        scroll: usize,
        error: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SideRow {
    Header {
        key: String,
        title: String,
        count: usize,
    },
    Branch(usize),
    Remote(BString),
    RemoteBranch(usize),
    Tag(usize),
    Stash(usize),
    Empty(String),
}

/// What a sidebar row shows. Rows refer to refs by their place in the
/// lists in `Refs`, which can change when the refs reload. This stays the
/// same. Folded headers and remotes are kept by their key too.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SideKey {
    Header(String),
    Branch(BString),
    Remote(BString),
    RemoteBranch(BString),
    Tag(BString),
    Stash(ObjectId),
}

impl SideRow {
    /// What this row shows, given the refs it was built from.
    pub fn key(&self, refs: &Refs) -> Option<SideKey> {
        match self {
            SideRow::Header { key, .. } => Some(SideKey::Header(key.clone())),
            SideRow::Branch(i) => refs
                .branches
                .get(*i)
                .map(|b| SideKey::Branch(b.name.clone())),
            SideRow::Remote(r) => Some(SideKey::Remote(r.clone())),
            SideRow::RemoteBranch(i) => refs
                .remote_branches
                .get(*i)
                .map(|b| SideKey::RemoteBranch(b.full_name())),
            SideRow::Tag(i) => refs.tags.get(*i).map(|t| SideKey::Tag(t.name.clone())),
            SideRow::Stash(i) => refs.stashes.get(*i).map(|s| SideKey::Stash(s.id)),
            SideRow::Empty(_) => None,
        }
    }
}

pub fn sidebar_rows(refs: &Refs, collapsed: &HashSet<SideKey>) -> Vec<SideRow> {
    let mut rows = Vec::new();
    let header = |rows: &mut Vec<SideRow>, key: &str, title: &str, count: usize| {
        rows.push(SideRow::Header {
            key: key.into(),
            title: title.into(),
            count,
        });
        !collapsed.contains(&SideKey::Header(key.into()))
    };
    if header(&mut rows, "branches", "Branches", refs.branches.len()) {
        if refs.branches.is_empty() {
            rows.push(SideRow::Empty("No branches yet".into()));
        }
        rows.extend((0..refs.branches.len()).map(SideRow::Branch));
    }
    if header(&mut rows, "remotes", "Remotes", refs.remotes.len()) {
        for r in &refs.remotes {
            rows.push(SideRow::Remote(r.clone()));
            if !collapsed.contains(&SideKey::Remote(r.clone())) {
                rows.extend(
                    refs.remote_branches
                        .iter()
                        .enumerate()
                        .filter(|(_, b)| &b.remote == r)
                        .map(|(i, _)| SideRow::RemoteBranch(i)),
                );
            }
        }
    }
    if header(&mut rows, "tags", "Tags", refs.tags.len()) {
        let mut idx: Vec<usize> = (0..refs.tags.len()).collect();
        // Newest-looking versions first.
        idx.reverse();
        rows.extend(idx.into_iter().map(SideRow::Tag));
    }
    if header(&mut rows, "stashes", "Stashes", refs.stashes.len()) {
        rows.extend((0..refs.stashes.len()).map(SideRow::Stash));
    }
    rows
}

/// Which list of actions applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Context {
    Sidebar,
    History,
    Detail,
    Message,
    /// The commit message editor in the detail pane.
    Edit,
    Planner,
    /// Picking the changes to split out of a commit.
    Split,
}

impl App {
    pub fn context(&self) -> Context {
        if self.edit.is_some() {
            return Context::Edit;
        }
        if self.planner.is_some() {
            return Context::Planner;
        }
        if self.split.is_some() {
            return Context::Split;
        }
        match self.focus {
            Focus::Sidebar => Context::Sidebar,
            Focus::History => Context::History,
            Focus::Detail => Context::Detail,
            Focus::Message => Context::Message,
        }
    }

    /// Actions whose keys work in every pane. They are about the app rather
    /// than the repository.
    pub fn global_actions(&self) -> Vec<ActionDef> {
        let mut v = self.app_actions();
        if self.terdiff.is_some() {
            // terdiff has one pane and no history, and its files can
            // change behind its back as the repository's can.
            v.retain(|a| crate::terdiff::allows(&a.cmd));
            let quit = v.iter().position(|a| a.cmd == Cmd::Quit).unwrap_or(v.len());
            v.insert(
                quit,
                act(Some(Key::ch('r')), "Compare again", Cmd::Refresh).direct(),
            );
        }
        v
    }

    fn app_actions(&self) -> Vec<ActionDef> {
        vec![
            act(Some(Key::ch('?')), "Keyboard shortcuts", Cmd::Help)
                .hint()
                .direct(),
            act(Some(Key::ch('.')), "Selection menu", Cmd::ContextMenu)
                .hint()
                .direct(),
            act(Some(Key::ch(',')), "Git menu", Cmd::RepoMenu)
                .hint()
                .direct(),
            act(Some(Key::ctrl('p')), "Command palette", Cmd::Palette).direct(),
            act(
                Some(Key::ch('t')),
                "Toggle side-by-side diff",
                Cmd::ToggleSplit,
            )
            .direct(),
            act(None, "Choose theme…", Cmd::ChooseTheme).direct(),
            act(None, "Set context lines…", Cmd::ChooseContextLines).direct(),
            act(None, "Set tab width…", Cmd::ChooseTabWidth).direct(),
            act(None, "Set commit message width…", Cmd::ChooseTextWidth).direct(),
            act(
                None,
                if self.cfg.relative_dates {
                    "Show full dates in history"
                } else {
                    "Show relative dates in history"
                },
                Cmd::ToggleRelativeDates,
            )
            .direct(),
            act(
                None,
                if self.cfg.rainbow_identifiers {
                    "Stop coloring identifiers by name"
                } else {
                    "Color identifiers by name"
                },
                Cmd::ToggleRainbowIdentifiers,
            )
            .direct(),
            act(
                None,
                if self.cfg.vim_keys {
                    "Stop using vim keys in text boxes"
                } else {
                    "Use vim keys in text boxes"
                },
                Cmd::ToggleVimKeys,
            )
            .direct(),
            act(
                None,
                if self.cfg.terminal_title {
                    "Stop setting the terminal's title"
                } else {
                    "Set the terminal's title"
                },
                Cmd::ToggleTerminalTitle,
            )
            .direct(),
            act(
                None,
                "Show all hidden branches and stashes",
                Cmd::ShowAllHidden,
            )
            .enabled(!self.hidden.is_empty())
            .direct(),
            act(Some(Key::ch('@')), "Command log", Cmd::CommandLog).direct(),
            act(Some(Key::ctrl('b')), "Toggle sidebar", Cmd::ToggleSidebar).direct(),
            // The hint says that the other panes are only hidden.
            act(
                Some(Key::ch('z')),
                if self.zoomed {
                    "Unzoom pane"
                } else {
                    "Zoom pane"
                },
                Cmd::ToggleZoom,
            )
            .hint_if(self.zoomed)
            .direct(),
            act(Some(Key::code(KeyCode::Tab)), "Next pane", Cmd::FocusNext).direct(),
            act(
                Some(Key::code(KeyCode::BackTab)),
                "Previous pane",
                Cmd::FocusPrev,
            )
            .direct(),
            act(
                Some(Key::ch('1')),
                "Focus sidebar",
                Cmd::Focus(Focus::Sidebar),
            )
            .direct(),
            act(
                Some(Key::ch('2')),
                "Focus history",
                Cmd::Focus(Focus::History),
            )
            .direct(),
            act(
                Some(Key::ch('3')),
                "Focus details",
                Cmd::Focus(Focus::Detail),
            )
            .direct(),
            act(Some(Key::ctrl('z')), "Suspend", Cmd::Suspend).direct(),
            act(Some(Key::ch('q')), "Quit", Cmd::Quit).direct(),
        ]
    }

    /// The git operations that act on the whole repository. `,` opens a
    /// menu of these, and their keys work in that menu.
    pub fn repo_actions(&self) -> Vec<ActionDef> {
        let mut v = Vec::new();
        if self.terdiff.is_some() {
            return v;
        }
        if self.repo_state != RepoState::Clean {
            v.push(
                act(Some(Key::ch('C')), "Continue", Cmd::ContinueOp)
                    .hint()
                    .comma(),
            );
            if self.repo_state.can_skip() {
                let what = match self.repo_state {
                    RepoState::Am { .. } => "Skip patch",
                    _ => "Skip commit",
                };
                v.push(act(Some(Key::ch('s')), what, Cmd::SkipOp).comma());
            }
            v.push(
                act(Some(Key::ch('X')), "Abort", Cmd::AbortOp)
                    .hint()
                    .comma(),
            );
        }
        v.extend([
            act(Some(Key::ch('F')), "Fetch…", Cmd::Fetch).comma(),
            act(Some(Key::ch('p')), "Pull…", Cmd::PullMenu).comma(),
            act(Some(Key::ch('P')), "Push…", Cmd::PushMenu).comma(),
            act(Some(Key::ch('S')), "Stash changes…", Cmd::StashPush).comma(),
            act(Some(Key::ch('a')), "Stage all", Cmd::StageAll).comma(),
            act(Some(Key::ch('u')), "Unstage all", Cmd::UnstageAll).comma(),
            act(
                Some(Key::ch('c')),
                "Write commit message",
                Cmd::FocusMessage,
            )
            .comma(),
            act(
                Some(Key::ch('A')),
                if self.amend {
                    "Stop amending"
                } else {
                    "Amend the last commit"
                },
                Cmd::ToggleAmend,
            )
            .comma(),
            act(
                Some(Key::ch('w')),
                "Show working directory",
                Cmd::ShowWorkdir,
            )
            .comma(),
            act(Some(Key::ch('r')), "Refresh", Cmd::Refresh).comma(),
        ]);
        v
    }

    pub fn actions(&self, ctx: Context) -> Vec<ActionDef> {
        // In vim's insert and visual modes, Esc goes to normal mode
        // instead.
        let vim_insert = !matches!(
            self.vim_mode(),
            None | Some(crate::ui::textarea::Mode::Normal)
        );
        match ctx {
            Context::Sidebar => self.sidebar_actions(),
            Context::History => self.history_actions(),
            Context::Detail => self.detail_actions(),
            Context::Split => self.split_actions(),
            Context::Message => vec![
                act(
                    Some(Key {
                        code: KeyCode::Enter,
                        ctrl: true,
                        alt: false,
                    }),
                    "Commit",
                    Cmd::Commit,
                )
                .hint()
                .direct(),
                act(Some(Key::alt('a')), "Toggle amend", Cmd::ToggleAmend)
                    .hint()
                    .direct(),
                act(
                    Some(Key::code(KeyCode::Esc)),
                    "Leave message box",
                    Cmd::Focus(Focus::Detail),
                )
                .hint_if(!vim_insert)
                .direct(),
            ],
            Context::Edit => vec![
                act(
                    Some(Key {
                        code: KeyCode::Enter,
                        ctrl: true,
                        alt: false,
                    }),
                    "Save",
                    Cmd::SubmitInput,
                )
                .hint()
                .direct(),
                act(Some(Key::code(KeyCode::Esc)), "Cancel", Cmd::CloseOverlay)
                    .hint_if(!vim_insert)
                    .direct(),
            ],
            Context::Planner => vec![
                act(Some(Key::ch('p')), "Pick", Cmd::PlanSet(PlanAction::Pick))
                    .hint()
                    .keyed(),
                act(
                    Some(Key::ch('r')),
                    "Reword",
                    Cmd::PlanSet(PlanAction::Reword),
                )
                .hint()
                .keyed(),
                act(
                    Some(Key::ch('s')),
                    "Squash into older",
                    Cmd::PlanSet(PlanAction::Squash),
                )
                .hint()
                .keyed(),
                act(
                    Some(Key::ch('f')),
                    "Fixup into older",
                    Cmd::PlanSet(PlanAction::Fixup),
                )
                .hint()
                .keyed(),
                act(Some(Key::ch('d')), "Drop", Cmd::PlanSet(PlanAction::Drop))
                    .hint()
                    .keyed(),
                act(
                    Some(Key::ch('e')),
                    "Edit (stop here)",
                    Cmd::PlanSet(PlanAction::Edit),
                )
                .hint()
                .keyed(),
                act(Some(Key::ctrl('k')), "Move up (newer)", Cmd::PlanMove(true))
                    .hint()
                    .keyed(),
                act(
                    Some(Key::ctrl('j')),
                    "Move down (older)",
                    Cmd::PlanMove(false),
                )
                .hint()
                .keyed(),
                act(
                    Some(Key::code(KeyCode::Enter)),
                    "Start rebase",
                    Cmd::PlanStart,
                )
                .hint()
                .direct(),
                act(Some(Key::code(KeyCode::Esc)), "Cancel", Cmd::PlanCancel)
                    .hint()
                    .direct(),
            ],
        }
    }

    fn history_actions(&self) -> Vec<ActionDef> {
        if let Some(ids) = self.history.marked() {
            return self.marked_actions(ids);
        }
        let Some(c) = self.history.selected_commit() else {
            return vec![
                act(
                    Some(Key::ch('c')),
                    "Write commit message",
                    Cmd::FocusMessage,
                )
                .hint(),
                act(Some(Key::ch('a')), "Stage all", Cmd::StageAll).hint(),
                act(Some(Key::ch('u')), "Unstage all", Cmd::UnstageAll),
                act(Some(Key::ch('S')), "Stash changes…", Cmd::StashPush),
            ];
        };
        let id = c.id;
        if self.refs.stash(id).is_some() {
            return vec![
                act(
                    Some(Key::ch(' ')),
                    "Apply stash",
                    Cmd::StashApply(id, false),
                )
                .hint(),
                act(Some(Key::ch('g')), "Pop stash", Cmd::StashApply(id, true)).hint(),
                act(Some(Key::ch('d')), "Drop stash", Cmd::StashDrop(id)).hint(),
                self.hide_stash_action(id),
                act(
                    Some(Key::ch('v')),
                    "Select a range of commits",
                    Cmd::SelectCommits,
                )
                .direct(),
                act(Some(Key::ch(' ')), "Select commit", Cmd::ToggleCommit).direct(),
                act(Some(Key::ch('y')), "Copy commit hash", Cmd::CopyHash(id)),
            ];
        }
        let has_parent = !c.parents.is_empty();
        let merge = c.parents.len() > 1;
        let staged = self.workdir.as_ref().is_some_and(|w| w.status.has_staged());
        let fast_forward = match (&self.refs.head_branch, self.refs.head) {
            (Some(branch), Some(head)) if self.history.is_descendant(id, head) => Some(act(
                Some(Key::ch('F')),
                format!("Fast-forward {branch} to here"),
                Cmd::FastForward {
                    branch: branch.clone(),
                    to: id,
                },
            )),
            _ => None,
        };
        // `git rebase` takes any revision, so the commit's hash will do.
        let rebase_onto = self.refs.head_branch.as_ref().map(|branch| {
            act(
                Some(Key::ch('R')),
                format!("Rebase {branch} onto this commit"),
                Cmd::RebaseOnto(id.to_string().into()),
            )
            .enabled(self.refs.head != Some(id))
        });
        let mut v = vec![
            act(Some(Key::ch('r')), "Reword", Cmd::Reword(id))
                .hint()
                .enabled(!merge),
            act(Some(Key::ch('s')), "Squash into parent", Cmd::Squash(id))
                .hint()
                .enabled(has_parent && !merge),
            act(Some(Key::ch('f')), "Fixup into parent", Cmd::Fixup(id))
                .enabled(has_parent && !merge),
            act(Some(Key::ch('e')), "Edit commit", Cmd::Edit(id)).enabled(!merge),
            act(Some(Key::ch('E')), "Edit contents", Cmd::EditContents(id)).enabled(!merge),
            act(Some(Key::ch('S')), "Split commit…", Cmd::SplitCommit(id)).enabled(!merge),
            act(Some(Key::ch('d')), "Drop commit", Cmd::Drop(id))
                .hint()
                .enabled(!merge),
            act(Some(Key::ctrl('k')), "Move up", Cmd::Move(id, true)).enabled(!merge),
            act(Some(Key::ctrl('j')), "Move down", Cmd::Move(id, false))
                .enabled(has_parent && !merge),
            act(
                Some(Key::ch('i')),
                "Edit history from here…",
                Cmd::Planner(id),
            )
            .hint()
            .enabled(!merge),
            act(
                Some(Key::ch('v')),
                "Select a range of commits",
                Cmd::SelectCommits,
            )
            .hint()
            .direct(),
            act(Some(Key::ch(' ')), "Select commit", Cmd::ToggleCommit).direct(),
            act(
                Some(Key::ch('A')),
                "Amend staged changes into this commit",
                Cmd::AmendInto(id),
            )
            .enabled(staged && !merge),
            act(
                Some(Key::ch('b')),
                "New branch here…",
                Cmd::NewBranch(id.to_string().into()),
            ),
            act(Some(Key::ch('t')), "New tag here…", Cmd::NewTag(id)),
        ];
        v.extend(self.branches_action(id));
        v.extend(self.tags_action(id));
        v.extend([
            // Space by itself selects the commit. In the menu it checks
            // the commit out, as it checks out a branch in its menu.
            act(
                Some(Key::ch(' ')),
                "Check out this commit",
                Cmd::CheckoutCommit(id),
            ),
            act(Some(Key::ch('C')), "Cherry-pick", Cmd::CherryPick(id)),
            act(Some(Key::ch('V')), "Revert", Cmd::Revert(id)),
        ]);
        v.extend(fast_forward);
        v.extend(rebase_onto);
        v.extend([
            act(
                Some(Key::ch('X')),
                "Reset current branch to here…",
                Cmd::ResetMenu(id),
            ),
            act(Some(Key::ch('y')), "Copy commit hash", Cmd::CopyHash(id)),
        ]);
        v
    }

    /// The actions on the selected commits, `ids`, newest first.
    fn marked_actions(&self, ids: Vec<ObjectId>) -> Vec<ActionDef> {
        let h = &self.history;
        let range = if h.anchor.is_some() {
            act(Some(Key::ch('v')), "Cancel the range", Cmd::SelectCommits)
        } else {
            act(Some(Key::ch('v')), "Select a range", Cmd::SelectCommits)
        };
        let row = h.current_row();
        let toggle = match h.anchor {
            Some(_) => act(Some(Key::ch(' ')), "Keep the range", Cmd::ToggleCommit),
            None if h.is_marked(row) => {
                act(Some(Key::ch(' ')), "Unselect commit", Cmd::ToggleCommit)
            }
            None => act(Some(Key::ch(' ')), "Select commit", Cmd::ToggleCommit).enabled(row > 0),
        };
        // The history shows a stash with one parent, but git rebases it as
        // the merge it is.
        let merge = ids.iter().any(|id| {
            self.refs.stash(*id).is_some()
                || h.index
                    .get(id)
                    .and_then(|&i| h.commits.get(i))
                    .is_some_and(|c| c.parents.len() > 1)
        });
        let n = ids.len();
        let commits = commits_noun(n);
        vec![
            act(
                Some(Key::code(KeyCode::Esc)),
                "Stop selecting",
                Cmd::StopSelecting,
            )
            .hint()
            .direct(),
            range.hint().direct(),
            toggle.hint().direct(),
            act(
                Some(Key::ch('s')),
                format!("Squash {commits} together…"),
                Cmd::SquashCommits(ids.clone()),
            )
            .hint()
            .enabled(n > 1 && !merge),
            act(
                Some(Key::ch('f')),
                format!("Fixup {commits} into the oldest"),
                Cmd::FixupCommits(ids.clone()),
            )
            .enabled(n > 1 && !merge),
            act(
                Some(Key::ch('d')),
                format!("Drop {commits}"),
                Cmd::DropCommits(ids.clone()),
            )
            .hint()
            .enabled(!merge),
            act(
                Some(Key::ch('C')),
                format!("Cherry-pick {commits}"),
                Cmd::CherryPickCommits(ids.clone()),
            ),
            act(
                Some(Key::ch('V')),
                format!("Revert {commits}"),
                Cmd::RevertCommits(ids.clone()),
            ),
            act(
                Some(Key::ch('y')),
                "Copy commit hashes",
                Cmd::CopyHashes(ids),
            ),
        ]
    }

    /// The actions that move around the detail pane at `depth`, and fold
    /// files and move the edges of hunks.
    pub(super) fn detail_nav_actions(&self, depth: Depth) -> Vec<ActionDef> {
        let (into, out) = match depth {
            Depth::Files if self.terdiff.is_some() => ("Go into the hunks", ""),
            Depth::Files => ("Go into the hunks", "Back to the history"),
            Depth::Hunks => ("Go into the lines", "Back to the files"),
            Depth::Lines => ("", "Back to the hunks"),
        };
        let mut nav = Vec::new();
        if depth != Depth::Lines {
            nav.push(act(Some(Key::ch('l')), into, Cmd::Descend).hint().direct());
        }
        if !out.is_empty() {
            nav.push(act(Some(Key::ch('h')), out, Cmd::Ascend).hint().direct());
        }
        nav.extend([
            act(Some(Key::ch(' ')), "Fold or unfold file", Cmd::ToggleFold)
                .hint()
                .direct(),
            act(Some(Key::ch('Z')), "Fold or unfold all files", Cmd::FoldAll).direct(),
            act(Some(Key::ch(']')), "Next file", Cmd::NextFile(true)).direct(),
            act(Some(Key::ch('[')), "Previous file", Cmd::NextFile(false)).direct(),
            act(Some(Key::ch('}')), "Next hunk", Cmd::NextHunk(true)).direct(),
            act(Some(Key::ch('{')), "Previous hunk", Cmd::NextHunk(false)).direct(),
        ]);
        let in_hunk = self
            .detail
            .rows
            .get(self.detail.cursor)
            .and_then(Row::hunk)
            .is_some_and(|(sec, ..)| super::hunk_edges::side_of(sec).is_some());
        if in_hunk {
            let edge = |key, label, top, out| {
                act(Some(key), label, Cmd::MoveHunkEdge { top, out }).direct()
            };
            nav.extend([
                edge(Key::ch('K'), "Move the hunk's top edge up", true, true),
                edge(Key::ch('J'), "Move the hunk's top edge down", true, false),
                edge(
                    Key::ctrl('j'),
                    "Move the hunk's bottom edge down",
                    false,
                    true,
                ),
                edge(
                    Key::ctrl('k'),
                    "Move the hunk's bottom edge up",
                    false,
                    false,
                ),
            ]);
        }
        if self.hunk_edges_moved() {
            nav.push(act(
                Some(Key::ch('=')),
                "Reset the hunk edges in this file",
                Cmd::ResetHunkEdges,
            ));
        }
        nav
    }

    fn detail_actions(&self) -> Vec<ActionDef> {
        let depth = self.detail.depth();
        let nav = self.detail_nav_actions(depth);
        let source = self.detail.source;
        match source {
            Source::Workdir => {
                let mut v = self.message_actions();
                let unit = self.detail.unit_at_cursor(|s| self.section_files(s));
                let row = self.detail.rows.get(self.detail.cursor);
                if let Some(u) = &unit {
                    let sec = u.section();
                    let noun = u.noun();
                    match sec {
                        Section::Staged => {
                            v.push(
                                act(
                                    Some(Key::ch(' ')),
                                    format!("Unstage {noun}"),
                                    Cmd::Unstage(u.clone()),
                                )
                                .hint(),
                            );
                        }
                        Section::Conflicted => {}
                        _ => {
                            v.push(
                                act(
                                    Some(Key::ch(' ')),
                                    format!("Stage {noun}"),
                                    Cmd::Stage(u.clone()),
                                )
                                .hint(),
                            );
                            v.push(
                                act(
                                    Some(Key::ch('d')),
                                    format!("Discard {noun}"),
                                    Cmd::Discard(u.clone()),
                                )
                                .hint(),
                            );
                        }
                    }
                }
                if let Some((sec, fi)) = row.and_then(Row::file) {
                    let path = self.section_files(sec).get(fi).map(|f| f.path().to_owned());
                    if let Some(p) = path {
                        if sec == Section::Conflicted {
                            v.push(act(
                                Some(Key::ch('O')),
                                "Resolve using ours",
                                Cmd::TakeSide(p.clone(), true),
                            ));
                            v.push(act(
                                Some(Key::ch('T')),
                                "Resolve using theirs",
                                Cmd::TakeSide(p.clone(), false),
                            ));
                            v.push(
                                act(
                                    Some(Key::ch('M')),
                                    "Mark as resolved",
                                    Cmd::MarkResolved(p.clone()),
                                )
                                .hint(),
                            );
                        }
                        if sec != Section::Conflicted {
                            v.push(act(
                                Some(Key::ch('S')),
                                "Stash file…",
                                Cmd::StashFile(p.clone()),
                            ));
                        }
                        v.push(act(
                            Some(Key::ch('o')),
                            "Open in editor",
                            Cmd::OpenInEditor(p),
                        ));
                    }
                }
                if depth != Depth::Files {
                    v.push(
                        act(Some(Key::ch('v')), "Select lines", Cmd::StartSelect)
                            .hint()
                            .direct(),
                    );
                }
                v.extend(nav);
                v
            }
            Source::Commit(_) | Source::Stash(_) | Source::Compare { .. } | Source::Split(_) => {
                let mut v = self.message_actions();
                v.extend(self.revert_at_cursor());
                if let Some(id) = source.commit_id() {
                    // On the message, `y` copies its first line.
                    let key = (!self.detail.on_message()).then_some(Key::ch('y'));
                    v.push(act(key, "Copy commit hash", Cmd::CopyHash(id)));
                }
                if let Some((sec, fi)) =
                    self.detail.rows.get(self.detail.cursor).and_then(Row::file)
                    && let Some(f) = self.section_files(sec).get(fi)
                    && f.new_path.is_some()
                {
                    v.push(act(
                        Some(Key::ch('o')),
                        "Open file in editor",
                        Cmd::OpenInEditor(f.path().to_owned()),
                    ));
                }
                if depth != Depth::Files {
                    v.push(
                        act(Some(Key::ch('v')), "Select lines", Cmd::StartSelect)
                            .hint()
                            .direct(),
                    );
                }
                v.extend(nav);
                v
            }
            // Lines can't be selected, since there's nothing to do with
            // them.
            Source::Paths => {
                let mut v = Vec::new();
                if let Some((sec, fi)) =
                    self.detail.rows.get(self.detail.cursor).and_then(Row::file)
                    && let Some(f) = self.section_files(sec).get(fi)
                    && f.new_path.is_some()
                    && self
                        .terdiff
                        .as_ref()
                        .is_some_and(|t| t.paths.new_file(f.path()).is_some())
                {
                    v.push(act(
                        Some(Key::ch('o')),
                        "Open file in editor",
                        Cmd::OpenInEditor(f.path().to_owned()),
                    ));
                }
                v.extend(nav);
                v
            }
            Source::None => nav,
        }
    }

    /// The actions on the commit message at the cursor, if it's on one:
    /// the working directory's message box, or a commit's message. On a
    /// commit, editing the message starts a reword.
    fn message_actions(&self) -> Vec<ActionDef> {
        if !self.detail.on_message() {
            return Vec::new();
        }
        let (text, commit) = match self.detail.source {
            Source::Workdir => (self.message.text(), None),
            source => {
                let Some(c) = &self.detail.commit else {
                    return Vec::new();
                };
                // As in the history, which doesn't reword merges either.
                let reword = matches!(source, Source::Commit(_)) && c.parents.len() < 2;
                (c.message.trim_end().to_string(), Some((c.id, reword)))
            }
        };
        let first = text.lines().next().unwrap_or("").to_string();
        let edit = |key, label, at_end| {
            let (label, enabled) = match commit {
                None => (format!("Edit message {label}"), true),
                Some((_, reword)) => (format!("Reword {label}"), reword),
            };
            let commit = commit.map(|(id, _)| id);
            act(
                Some(Key::ch(key)),
                label,
                Cmd::EditMessage { commit, at_end },
            )
            .enabled(enabled)
        };
        vec![
            act(
                Some(Key::ch('y')),
                "Copy first line of message",
                Cmd::CopyText {
                    text: first.clone(),
                    what: "the first line of the message",
                },
            )
            .hint()
            .enabled(!first.is_empty()),
            act(
                Some(Key::ch('Y')),
                "Copy message",
                Cmd::CopyText {
                    what: "the message",
                    text,
                },
            )
            .enabled(!first.is_empty()),
            edit('a', "from the end", true).hint(),
            edit('i', "from the start", false),
        ]
    }

    /// The action that reverts the file, hunk or lines at the cursor of a
    /// commit's diff, if there are changed lines there that can be
    /// reverted.
    fn revert_at_cursor(&self) -> Option<ActionDef> {
        let unit = self.detail.unit_at_cursor(|s| self.section_files(s))?;
        let (file, mut lines, noun) = match unit {
            Unit::File(sec, _) => {
                let (_, fi) = self.detail.rows.get(self.detail.cursor)?.file()?;
                let f = self.section_files(sec).get(fi)?.clone();
                let lines = all_changed_lines(&f, 0..f.hunks.len());
                (f, lines, "file")
            }
            Unit::Hunk(_, f, hunks) => {
                let lines = all_changed_lines(&f, hunks);
                (f, lines, "hunk")
            }
            Unit::Lines(_, f, lines) => {
                let noun = if lines.len() == 1 { "line" } else { "lines" };
                (f, lines, noun)
            }
            Unit::Section(_) | Unit::Files(..) => return None,
        };
        // `git apply` doesn't touch submodules in the working tree.
        let submodule = |m: &Option<String>| m.as_deref() == Some("160000");
        if lines.is_empty() || submodule(&file.old_mode) || submodule(&file.new_mode) {
            return None;
        }
        lines.sort_unstable();
        lines.dedup();
        Some(
            act(
                Some(Key::ch('V')),
                format!("Revert {noun}"),
                Cmd::RevertChanges { file, lines, noun },
            )
            .hint(),
        )
    }

    fn sidebar_actions(&self) -> Vec<ActionDef> {
        let Some(row) = self.sidebar.rows.get(self.sidebar.selected) else {
            return Vec::new();
        };
        let refs = &self.refs;
        match row {
            SideRow::Header { key, .. } => vec![
                act(
                    Some(Key::ch(' ')),
                    "Fold or unfold",
                    Cmd::ToggleSideSection(SideKey::Header(key.clone())),
                )
                .hint()
                .direct(),
            ],
            SideRow::Remote(r) => vec![
                act(
                    Some(Key::ch(' ')),
                    "Fold or unfold",
                    Cmd::ToggleSideSection(SideKey::Remote(r.clone())),
                )
                .hint()
                .direct(),
                act(
                    Some(Key::ch('F')),
                    "Fetch this remote…",
                    Cmd::FetchRemote(r.clone()),
                )
                .enabled(refs.remotes[..refs.configured_remotes].contains(r)),
            ],
            SideRow::Branch(i) => self.branch_actions(&refs.branches[*i]),
            SideRow::RemoteBranch(i) => self.remote_branch_actions(&refs.remote_branches[*i]),
            SideRow::Tag(i) => tag_actions(&refs.tags[*i]),
            SideRow::Stash(i) => {
                let id = refs.stashes[*i].id;
                vec![
                    act(Some(Key::ch(' ')), "Apply", Cmd::StashApply(id, false)).hint(),
                    act(Some(Key::ch('g')), "Pop", Cmd::StashApply(id, true)).hint(),
                    act(Some(Key::ch('d')), "Drop", Cmd::StashDrop(id)).hint(),
                    self.hide_stash_action(id),
                ]
            }
            SideRow::Empty(_) => Vec::new(),
        }
    }

    /// The actions on a local branch, in the sidebar and in its submenu in
    /// the history.
    fn branch_actions(&self, b: &Branch) -> Vec<ActionDef> {
        let is_current = b.is_head;
        let name = b.name.clone();
        let mut v = vec![
            act(Some(Key::ch(' ')), "Check out", Cmd::Checkout(name.clone()))
                .hint()
                .enabled(!is_current),
            act(
                Some(Key::ch('b')),
                "New branch from here…",
                Cmd::NewBranch(b.refname()),
            )
            .hint(),
            act(
                Some(Key::ch('m')),
                "Rename…",
                Cmd::RenameBranch(name.clone()),
            ),
            act(
                Some(Key::ch('d')),
                "Delete",
                Cmd::DeleteBranch(name.clone(), false),
            )
            .hint()
            .enabled(!is_current),
            act(Some(Key::ch('u')), "Set upstream…", Cmd::SetUpstream(name)),
            // The checked out branch always shows, so it can't be
            // hidden. If it was hidden before it was checked out,
            // it can still be shown again.
            self.hide_action(b.refname())
                .enabled(!is_current || self.hidden.refs.contains(&b.refname())),
        ];
        if let Some(cur) = &self.refs.head_branch
            && !is_current
        {
            v.push(act(
                Some(Key::ch('M')),
                format!("Merge into {cur}"),
                Cmd::Merge(b.refname()),
            ));
            v.push(act(
                Some(Key::ch('R')),
                format!("Rebase {cur} onto this"),
                Cmd::RebaseOnto(b.refname()),
            ));
        }
        v
    }

    /// The actions on a remote branch, in the sidebar and in its submenu
    /// in the history.
    fn remote_branch_actions(&self, rb: &RemoteBranch) -> Vec<ActionDef> {
        let mut v = vec![
            act(
                Some(Key::ch(' ')),
                "Check out",
                Cmd::CheckoutRemote(rb.remote.clone(), rb.name.clone()),
            )
            .hint(),
            act(
                Some(Key::ch('b')),
                "New branch from here…",
                Cmd::NewBranch(rb.refname()),
            )
            .hint(),
            act(
                Some(Key::ch('d')),
                "Delete on remote",
                Cmd::DeleteRemoteBranch(rb.remote.clone(), rb.name.clone()),
            ),
            self.hide_action(rb.refname()),
        ];
        if let Some(cur) = &self.refs.head_branch {
            v.push(act(
                Some(Key::ch('M')),
                format!("Merge into {cur}"),
                Cmd::Merge(rb.refname()),
            ));
            v.push(act(
                Some(Key::ch('R')),
                format!("Rebase {cur} onto this"),
                Cmd::RebaseOnto(rb.refname()),
            ));
        }
        v
    }

    /// The submenu for the branches whose head is the commit `id`, if
    /// there are any, local branches first (`ref_submenu`).
    fn branches_action(&self, id: ObjectId) -> Option<ActionDef> {
        let refs = &self.refs;
        let mut subs: Vec<(String, String, Vec<ActionDef>)> = Vec::new();
        for b in refs.branches.iter().filter(|b| b.target == id) {
            let name = b.name.to_string();
            subs.push((format!("Branch {name}"), name, self.branch_actions(b)));
        }
        for rb in refs.remote_branches.iter().filter(|rb| rb.target == id) {
            let name = rb.full_name().to_string();
            subs.push((
                format!("Remote branch {name}"),
                name,
                self.remote_branch_actions(rb),
            ));
        }
        ref_submenu(Key::ch('B'), "Branches", subs)
    }

    /// The submenu for the tags at the commit `id`, if there are any
    /// (`ref_submenu`).
    fn tags_action(&self, id: ObjectId) -> Option<ActionDef> {
        let subs = self
            .refs
            .tags
            .iter()
            .filter(|t| t.target == id)
            .map(|t| {
                let name = t.name.to_string();
                (format!("Tag {name}"), name, tag_actions(t))
            })
            .collect();
        ref_submenu(Key::ch('T'), "Tags", subs)
    }

    /// Hide the branch with this full name from the history, or show it
    /// again if it is hidden.
    fn hide_action(&self, refname: BString) -> ActionDef {
        if self.hidden.refs.contains(&refname) {
            act(
                Some(Key::ch('H')),
                "Show in history",
                Cmd::SetHidden(refname, false),
            )
        } else {
            act(
                Some(Key::ch('H')),
                "Hide from history",
                Cmd::SetHidden(refname, true),
            )
        }
    }

    /// Hide the stash with this commit id from the history, or show it
    /// again if it is hidden.
    fn hide_stash_action(&self, id: ObjectId) -> ActionDef {
        let hide = !self.hidden.stashes.contains(&id);
        let label = if hide {
            "Hide from history"
        } else {
            "Show in history"
        };
        act(Some(Key::ch('H')), label, Cmd::SetStashHidden(id, hide))
    }

    /// Actions for the focused pane, then the global ones, then the git
    /// menu.
    pub fn all_actions(&self) -> Vec<ActionDef> {
        let mut v = self.actions(self.context());
        for g in self.global_actions().into_iter().chain(self.repo_actions()) {
            // A pane can offer a global command too, sometimes without a
            // key. List it once, with the key.
            match v.iter_mut().find(|p| p.cmd == g.cmd) {
                Some(p) if p.key.is_none() => {
                    p.key = g.key;
                    p.via = g.via;
                }
                Some(p) if p.key == g.key && p.via == g.via => {}
                _ => v.push(g),
            }
        }
        if self.split.is_some() {
            v.retain(|a| super::split::allows(&a.cmd));
        }
        if self.terdiff.is_some() {
            v.retain(|a| crate::terdiff::allows(&a.cmd));
        }
        v
    }

    fn confirm_for(&self, cmd: &Cmd) -> Option<(String, Prose, String)> {
        let s = |a: &str, b: Prose, c: &str| Some((a.to_string(), b, c.to_string()));
        match cmd {
            Cmd::Discard(u) => {
                let what = match u {
                    Unit::Section(Section::Untracked) => {
                        "all untracked files will be deleted".into()
                    }
                    Unit::Section(_) => "all unstaged changes will be lost".into(),
                    Unit::File(sec, p) => discard_what(*sec, std::slice::from_ref(p)),
                    Unit::Files(sec, paths) => discard_what(*sec, paths),
                    Unit::Hunk(..) => "this hunk's changes will be lost".into(),
                    Unit::Lines(..) => "the selected changes will be lost".into(),
                };
                s(
                    "Discard changes?",
                    prose!["This can't be undone: ", what, "."],
                    "Discard",
                )
            }
            Cmd::Drop(id) => s(
                "Drop commit?",
                prose![
                    "Commit ",
                    Name(short(id)),
                    " will be removed from the branch."
                ],
                "Drop",
            ),
            Cmd::DropCommits(ids) => s(
                &format!("Drop {}?", commits_noun(ids.len())),
                prose![list_commits(ids), " will be removed from the branch."],
                "Drop",
            ),
            Cmd::Reset(id, ResetMode::Hard) => s(
                "Hard reset?",
                prose![
                    "The branch moves to ",
                    Name(short(id)),
                    " and all uncommitted changes are lost."
                ],
                "Reset",
            ),
            Cmd::DeleteBranch(name, false) => s(
                "Delete branch?",
                prose!["Delete the branch ", Name(name), "?"],
                "Delete",
            ),
            // Asked after git refused to delete it (`offer_force`).
            Cmd::DeleteBranch(name, true) => s(
                "Delete unmerged branch?",
                prose![
                    Name(name),
                    " isn't fully merged. Its commits may be lost if nothing else points at them."
                ],
                "Delete anyway",
            ),
            Cmd::DeleteRemoteBranch(r, b) => s(
                "Delete remote branch?",
                prose!["This deletes ", Name(b), " on ", Name(r), " for everyone."],
                "Delete",
            ),
            Cmd::DeleteTag(t) => s(
                "Delete tag?",
                prose!["Delete the tag ", Name(t), "?"],
                "Delete",
            ),
            Cmd::StashDrop(id) => {
                // The color shows where a stash's message starts and ends,
                // as it does for code in commit messages, so it needs no
                // quotes.
                let what = match self.refs.stashes.iter().find(|st| st.id == *id) {
                    Some(st) => st.message.clone(),
                    None => short(id),
                };
                s(
                    "Drop stash?",
                    prose!["Stash ", Name(what), " will be deleted."],
                    "Drop",
                )
            }
            Cmd::StopSplit if self.split.as_ref().is_some_and(|s| !s.is_empty()) => s(
                "Stop splitting?",
                "The changes picked so far will be forgotten.".into(),
                "Stop",
            ),
            Cmd::AbortOp
                if rebase::abort_keeps_commits(
                    &self.repo.git_dir,
                    &self.repo_state,
                    self.refs.head,
                ) =>
            {
                s(
                    "Abort?",
                    "The branch has changed since the operation stopped, so the commits made so \
                     far stay. Only the rest is called off."
                        .into(),
                    "Abort",
                )
            }
            Cmd::AbortOp => s(
                "Abort?",
                "Everything done since the operation started will be undone.".into(),
                "Abort",
            ),
            Cmd::CommitAll => s(
                "Nothing is staged",
                "Stage all changes and commit them?".into(),
                "Stage all and commit",
            ),
            _ => None,
        }
    }

    /// Say why git refused to do something (`Refused`), and ask whether
    /// to force it, with the question that `confirm_for` has for the
    /// command that forces it.
    pub(super) fn offer_force(&mut self, refused: Refused) {
        self.set_status(refused.why, Level::Warn);
        // The operation ends after the user may have moved on. If a menu
        // or dialog opened in the meantime, the question would go on top
        // of it, and a key meant for that one, such as Enter, would answer
        // it. So it's only asked when nothing else is open. Otherwise the
        // status bar says why nothing happened, and the user can try again.
        if !self.overlays.is_empty() {
            return;
        }
        if let Some((title, body, yes_label)) = self.confirm_for(&refused.force) {
            self.overlays.push(Overlay::Confirm {
                title,
                body,
                yes: Cmd::Confirmed(Box::new(refused.force)),
                yes_label,
            });
        }
    }

    pub fn run_cmd(&mut self, cmd: Cmd) {
        // Nothing offers these in terdiff, but the tests can still send
        // them.
        if self.terdiff.is_some() && !crate::terdiff::allows(&cmd) {
            return;
        }
        if self.split.is_some() && !super::split::allows(&cmd) {
            self.set_status(
                "Finish splitting the commit (b or a), or stop (Esc) first",
                Level::Warn,
            );
            return;
        }
        let cmd = match cmd {
            Cmd::Confirmed(inner) => *inner,
            other => {
                let other = match other {
                    Cmd::Discard(Unit::Section(sec)) => {
                        let mut seen = HashSet::new();
                        let paths: Vec<BString> = self
                            .section_files(sec)
                            .iter()
                            .map(|f| f.path().to_owned())
                            .filter(|p| seen.insert(p.clone()))
                            .collect();
                        if paths.is_empty() {
                            self.set_status("There's nothing to discard", Level::Info);
                            return;
                        }
                        Cmd::Discard(Unit::Files(sec, paths))
                    }
                    other => other,
                };
                if let Some((title, body, yes_label)) = self.confirm_for(&other) {
                    self.overlays.push(Overlay::Confirm {
                        title,
                        body,
                        yes: Cmd::Confirmed(Box::new(other)),
                        yes_label,
                    });
                    return;
                }
                other
            }
        };
        // These end a selection, or the edit of a commit's contents, and
        // then run an operation. If it can't start, they shouldn't do
        // either.
        if matches!(
            cmd,
            Cmd::FixupCommits(_)
                | Cmd::DropCommits(_)
                | Cmd::CherryPickCommits(_)
                | Cmd::RevertCommits(_)
                | Cmd::Stage(_)
                | Cmd::Unstage(_)
                | Cmd::Discard(_)
                | Cmd::RevertChanges { .. }
                | Cmd::ContinueOp
                | Cmd::AbortOp
                | Cmd::SkipOp
        ) && !self.can_start_op()
        {
            return;
        }
        let exe = self.repo.exe.clone();
        let has_head = self
            .workdir
            .as_ref()
            .is_none_or(|w| w.status.head_oid.is_some());
        match cmd {
            Cmd::Quit => self.quit = true,
            Cmd::Suspend => self.suspend = Some(Suspend::Stop),
            Cmd::Refresh => {
                self.refresh(super::REFRESH_ALL);
                self.set_status("Refreshed", Level::Info);
            }
            Cmd::Help => {
                let items: Vec<ActionDef> = self.all_actions();
                self.overlays.push(Overlay::Menu(Menu {
                    help: true,
                    ..Menu::new(Some("Keyboard shortcuts".into()), items)
                }));
            }
            Cmd::Palette => {
                let items = self
                    .all_actions()
                    .into_iter()
                    .filter(|a| a.enabled)
                    .collect();
                let mut input = TextArea::new(false);
                input.placeholder = "Type to search commands".into();
                self.overlays.push(Overlay::Palette {
                    input,
                    items,
                    selected: 0,
                    scroll: ListScroll::default(),
                });
            }
            Cmd::CommandLog => self.overlays.push(Overlay::Log { scroll: usize::MAX }),
            Cmd::ContextMenu => self.open_context_menu(None),
            // A submenu chosen from a menu opens beside it
            // (`open_submenu`). From anywhere else, such as the palette, it
            // opens on its own.
            Cmd::Submenu { title, items } => self.open_menu(&title, items, None),
            Cmd::RepoMenu => {
                let items = self.repo_actions();
                self.overlays
                    .push(Overlay::Menu(Menu::new(Some("Git".into()), items)));
            }
            // The user asks for a sidebar that the zoomed pane hides.
            Cmd::ToggleSidebar if self.hidden_by_zoom(Focus::Sidebar) => {
                self.zoomed = false;
                self.sidebar_visible = Some(true);
            }
            Cmd::ToggleSidebar => {
                self.sidebar_visible = Some(!self.sidebar_shown());
                self.leave_hidden_sidebar();
            }
            Cmd::ToggleZoom => {
                self.zoomed = !self.zoomed;
                // What was being dragged may be gone or somewhere else.
                self.drag = None;
            }
            Cmd::ToggleSplit => {
                self.split_diff = !self.split_diff;
                self.rebuild_doc();
            }
            Cmd::ChooseTheme => {
                let current = self.theme.id;
                let items: Vec<ActionDef> = crate::theme::Theme::list()
                    .map(|(id, name)| act(None, name, Cmd::SetTheme(id)))
                    .collect();
                let selected = items
                    .iter()
                    .position(|a| a.cmd == Cmd::SetTheme(current))
                    .unwrap_or(0);
                self.overlays.push(Overlay::Menu(Menu {
                    selected,
                    preview: Some(Cmd::RevertTheme),
                    ..Menu::new(Some("Theme".into()), items)
                }));
            }
            Cmd::SetTheme(id) => self.change_config(|c| c.theme = id.to_string()),
            Cmd::PreviewTheme(id) => self.set_theme(id),
            Cmd::RevertTheme => {
                let id = self.cfg.theme.clone();
                self.set_theme(&id);
            }
            Cmd::ChooseContextLines => {
                let hint = format!(
                    "Lines to show around each change, from 0 to {}",
                    config::MAX_CONTEXT_LINES
                );
                let current = self.cfg.context_lines.to_string();
                self.open_input(
                    "Context lines",
                    hint,
                    false,
                    &current,
                    Purpose::ContextLines,
                );
            }
            Cmd::ChooseTabWidth => {
                let hint = format!("Columns per tab, from 1 to {}", config::MAX_TAB_WIDTH);
                let current = self.cfg.tab_width.to_string();
                self.open_input("Tab width", hint, false, &current, Purpose::TabWidth);
            }
            Cmd::ChooseTextWidth => {
                let hint = format!(
                    "Columns that commit messages wrap at, from 0 to {}. 0 hides the guide.",
                    config::MAX_TEXT_WIDTH
                );
                let current = self.cfg.text_width.to_string();
                self.open_input(
                    "Commit message width",
                    hint,
                    false,
                    &current,
                    Purpose::TextWidth,
                );
            }
            Cmd::ToggleRelativeDates => {
                self.change_config(|c| c.relative_dates = !c.relative_dates);
            }
            Cmd::ToggleRainbowIdentifiers => {
                self.change_config(|c| c.rainbow_identifiers = !c.rainbow_identifiers);
            }
            Cmd::ToggleVimKeys => self.change_config(|c| c.vim_keys = !c.vim_keys),
            Cmd::ToggleTerminalTitle => {
                self.change_config(|c| c.terminal_title = !c.terminal_title);
            }
            Cmd::FocusNext | Cmd::FocusPrev => {
                let mut order = Vec::new();
                if self.sidebar_shown() {
                    order.push(Focus::Sidebar);
                }
                order.push(Focus::History);
                order.push(Focus::Detail);
                if self.detail.source == Source::Workdir {
                    order.push(Focus::Message);
                }
                let i = order.iter().position(|f| *f == self.focus).unwrap_or(0);
                let n = order.len();
                let j = if cmd == Cmd::FocusNext {
                    (i + 1) % n
                } else {
                    (i + n - 1) % n
                };
                self.set_focus(order[j]);
            }
            Cmd::Focus(f) => {
                if f == Focus::Sidebar && !self.sidebar_shown() {
                    self.sidebar_visible = Some(true);
                }
                if f == Focus::Message && self.detail.source != Source::Workdir {
                    self.select_workdir();
                }
                self.set_focus(f);
            }
            Cmd::ShowWorkdir => {
                self.select_workdir();
            }
            Cmd::FocusMessage => {
                if self.detail.source != Source::Workdir {
                    self.select_workdir();
                }
                self.focus = Focus::Message;
            }
            // Dialogs handle these themselves. Without one, they come from
            // the hint bar of the message editor.
            Cmd::SubmitInput if self.overlays.is_empty() => self.submit_edit(),
            Cmd::CloseOverlay if self.overlays.is_empty() => self.cancel_edit(),
            Cmd::Confirmed(_) | Cmd::CloseOverlay | Cmd::SubmitInput => {}

            Cmd::Fetch => {
                let remotes: Vec<(BString, bool)> = self.refs.remotes
                    [..self.refs.configured_remotes]
                    .iter()
                    .map(|r| (r.clone(), !self.fetch.skip.contains(r)))
                    .collect();
                if remotes.is_empty() {
                    self.set_status("There are no remotes to fetch from", Level::Info);
                    return;
                }
                self.overlays.push(Overlay::Fetch(FetchDialog {
                    remotes,
                    single: None,
                    prune: self.fetch.prune,
                    selected: 0,
                    scroll: ListScroll::default(),
                }));
            }
            Cmd::FetchRemote(remote) => {
                self.overlays.push(Overlay::Fetch(FetchDialog {
                    remotes: Vec::new(),
                    single: Some(remote),
                    prune: self.fetch.prune,
                    selected: 0,
                    scroll: ListScroll::default(),
                }));
            }
            Cmd::FetchRemotes { remotes, prune } => {
                self.spawn_op("Fetch", After::Nothing, move |r, progress| async move {
                    let prune = if prune { "--prune" } else { "--no-prune" };
                    let mut args: Vec<&OsStr> = [
                        "fetch",
                        "--multiple",
                        "--progress",
                        prune,
                        "--end-of-options",
                    ]
                    .map(OsStr::new)
                    .into();
                    args.extend(remotes.iter().map(|r| os_str(r)));
                    r.git
                        .run_streaming(&args, &crate::git::cli::RunOpts::default(), |l| {
                            progress(l.to_string());
                        })
                        .await
                        .map(|_| match remotes.as_slice() {
                            [one] => format!("Fetched {one}"),
                            _ => "Fetched".to_string(),
                        })
                });
            }
            Cmd::PullMenu => {
                let items = vec![
                    act(
                        Some(Key::ch('p')),
                        "Pull (use git config)",
                        Cmd::Pull(PullMode::Default),
                    ),
                    act(
                        Some(Key::ch('f')),
                        "Pull, fast-forward only",
                        Cmd::Pull(PullMode::FfOnly),
                    ),
                    act(
                        Some(Key::ch('r')),
                        "Pull with rebase",
                        Cmd::Pull(PullMode::Rebase),
                    ),
                    act(
                        Some(Key::ch('m')),
                        "Pull with merge",
                        Cmd::Pull(PullMode::Merge),
                    ),
                ];
                self.open_menu("Pull", items, Some(&Cmd::PullMenu));
            }
            Cmd::Pull(mode) => {
                self.spawn_op("Pull", After::Nothing, move |r, progress| async move {
                    let mut args = vec!["pull", "--progress"];
                    match mode {
                        PullMode::Default => {}
                        PullMode::FfOnly => args.push("--ff-only"),
                        PullMode::Rebase => args.extend(["--rebase", "--autostash"]),
                        PullMode::Merge => args.extend(["--no-rebase", "--no-edit"]),
                    }
                    r.git
                        .run_streaming(&args, &crate::git::cli::RunOpts::default(), |l| {
                            progress(l.to_string());
                        })
                        .await
                        .map(|_| "Pulled".to_string())
                });
            }
            Cmd::PushMenu => {
                let Some(branch) = self.refs.current_branch().map(|b| b.name.clone()) else {
                    self.set_status("Can't push: no branch is checked out", Level::Error);
                    return;
                };
                let items = vec![
                    act(
                        Some(Key::ch('P')),
                        "Push",
                        Cmd::Push {
                            branch: branch.clone(),
                            force: false,
                        },
                    ),
                    act(
                        Some(Key::ch('f')),
                        "Push --force-with-lease",
                        Cmd::Push {
                            branch: branch.clone(),
                            force: true,
                        },
                    ),
                    act(
                        Some(Key::ch('t')),
                        "Push to…",
                        Cmd::PushToDialog(branch.clone()),
                    ),
                ];
                self.open_menu(&format!("Push {branch}"), items, Some(&Cmd::PushMenu));
            }
            Cmd::Push { branch, force } => {
                let Some(branch) = self.refs.branch(branch.as_ref()).cloned() else {
                    self.set_status(
                        format!("Can't push: {branch} doesn't exist any more"),
                        Level::Error,
                    );
                    return;
                };
                // Without an upstream, git would have nowhere to push to,
                // so ask which remote.
                if branch.upstream.is_none() || branch.upstream_gone {
                    self.choose_push_remote(branch.name, force);
                    return;
                }
                self.spawn_op("Push", After::Nothing, move |r, progress| async move {
                    // Without a refspec, git pushes whatever is checked out
                    // when it runs. We leave the refspec out so that settings
                    // like pushRemote work, so check the branch instead.
                    if ops::head_branch(&r.git).await.as_ref() != Some(&branch.name) {
                        return Err(prose![
                            Name(&branch.name),
                            " isn't checked out any more, so nothing was pushed."
                        ]
                        .into());
                    }
                    let mut args = vec!["push", "--progress"];
                    if force {
                        args.push("--force-with-lease");
                    }
                    r.git
                        .run_streaming(&args, &crate::git::cli::RunOpts::default(), |l| {
                            progress(l.to_string());
                        })
                        .await
                        .map(|_| "Pushed".to_string())
                });
            }
            Cmd::PushToDialog(branch) => {
                let Some(b) = self.refs.branch(branch.as_ref()) else {
                    self.set_status(
                        format!("Can't push: {branch} doesn't exist any more"),
                        Level::Error,
                    );
                    return;
                };
                let set_upstream = b.upstream.is_none() || b.upstream_gone;
                let remotes = self.refs.remotes[..self.refs.configured_remotes].to_vec();
                if remotes.is_empty() {
                    self.set_status("This repository has no remotes to push to", Level::Error);
                    return;
                }
                // Start on the remote that a plain push would go to.
                self.spawn_read(
                    {
                        let remotes = remotes.clone();
                        move |r| async move { ops::push_remote(&r.git, &remotes).await }
                    },
                    move |app, guess| {
                        if !app.overlays.is_empty() {
                            return;
                        }
                        let target = guess
                            .and_then(|g| remotes.iter().position(|r| *r == g))
                            .unwrap_or(0);
                        app.overlays.push(Overlay::Push(PushDialog {
                            branch,
                            remotes,
                            target,
                            set_upstream,
                            force: false,
                            selected: target,
                            scroll: ListScroll::default(),
                        }));
                    },
                );
            }
            Cmd::PushTo {
                branch,
                remotes,
                opts,
            } => {
                self.spawn_op("Push", After::Nothing, move |r, progress| async move {
                    let mut done: Vec<&BString> = Vec::new();
                    for remote in &remotes {
                        let pushed = ops::push_branch(&r.git, &branch, remote, &opts, |l| {
                            progress(l.to_string());
                        })
                        .await;
                        if let Err(e) = pushed {
                            return Err(match done.as_slice() {
                                [] => e,
                                _ => e.context(prose![
                                    Name(&branch),
                                    " was pushed to ",
                                    Prose::join(done.iter().map(Name), ", "),
                                    ", but not to ",
                                    Name(remote),
                                    "."
                                ]),
                            });
                        }
                        done.push(remote);
                    }
                    let to = match remotes.as_slice() {
                        [one] => one.to_string(),
                        _ => "all remotes".to_string(),
                    };
                    Ok(match &opts.dest {
                        Some(d) => format!("Pushed {branch} to {to} as {d}"),
                        None => format!("Pushed {branch} to {to}"),
                    } + if opts.set_upstream {
                        " and set its upstream"
                    } else {
                        ""
                    })
                });
            }

            // The message editors below open once git has answered. If the
            // detail pane shows another commit by then, or a dialog opened,
            // the user has moved on, so we don't.
            Cmd::Reword(id) => self.reword(id, true),
            Cmd::EditMessage {
                commit: Some(id),
                at_end,
            } => self.reword(id, at_end),
            Cmd::EditMessage {
                commit: None,
                at_end,
            } => {
                if self.detail.source != Source::Workdir {
                    self.select_workdir();
                }
                self.focus = Focus::Message;
                self.message.set_vim_mode(crate::ui::textarea::Mode::Insert);
                if at_end {
                    self.message.move_to_end();
                } else {
                    self.message.move_to_start();
                }
            }
            Cmd::Squash(id) => {
                let shown = self.detail.source;
                self.spawn_read(
                    move |r| async move {
                        let this = ops::commit_message(&r.git, &id.to_string())
                            .await
                            .unwrap_or_default();
                        let parent = ops::commit_message(&r.git, &format!("{id}^"))
                            .await
                            .unwrap_or_default();
                        format!("{parent}\n\n{this}")
                    },
                    move |app, msg| {
                        app.open_edit(
                            shown,
                            "Squash into parent",
                            "Message for the combined commit",
                            &msg,
                            Purpose::Squash(id),
                        );
                    },
                );
            }
            Cmd::Fixup(id) => self.rebase_op("Fixup", move |r| async move {
                rebase::single(&r.git, &exe, id, Action::Fixup).await
            }),
            Cmd::Drop(id) => self.rebase_op("Drop commit", move |r| async move {
                rebase::single(&r.git, &exe, id, Action::Drop).await
            }),
            Cmd::Edit(id) => self.rebase_op("Edit commit", move |r| async move {
                rebase::single(&r.git, &exe, id, Action::Edit).await
            }),
            Cmd::EditContents(id) => self.edit_contents(id),
            Cmd::SplitCommit(id) => self.spawn_read(
                move |r| async move { crate::git::split::check(&r.git, id).await },
                move |app, checked| match checked {
                    Ok(()) => app.start_split(id),
                    Err(e) => app.show_error("Can't split this commit", &e),
                },
            ),
            Cmd::TogglePick | Cmd::SplitOut(_) | Cmd::StopSplit => self.run_split_cmd(&cmd),
            Cmd::Move(id, newer) => self.rebase_op("Move commit", move |r| async move {
                rebase::move_commit(&r.git, &exe, id, newer).await
            }),
            Cmd::Planner(id) => self.spawn_read(
                move |r| async move { rebase::plan_from(&r.git, id).await },
                |app, plan| match plan {
                    Ok(plan) => {
                        if app.planner.is_none() && app.overlays.is_empty() && app.edit.is_none() {
                            app.planner = Some(Planner::new(plan));
                        }
                    }
                    Err(e) => app.show_error("Can't edit history here", &e),
                },
            ),
            Cmd::CheckoutCommit(id) => {
                let s = id.to_string();
                self.spawn_op("Checkout", After::Nothing, move |r, _| async move {
                    ops::checkout(&r.git, &s)
                        .await
                        .map(|()| "Checked out (detached HEAD)".into())
                });
            }
            Cmd::NewBranch(at) => {
                self.open_input(
                    "New branch",
                    prose![
                        "Created at ",
                        Name(short_name(at.as_ref())),
                        " and checked out"
                    ],
                    false,
                    "",
                    Purpose::NewBranch { at },
                );
            }
            Cmd::NewTag(id) => self.open_input(
                "New tag",
                prose!["At ", Name(short(&id))],
                false,
                "",
                Purpose::NewTag(id),
            ),
            Cmd::CherryPick(id) => {
                let s = id.to_string();
                self.spawn_op("Cherry-pick", After::Nothing, move |r, _| async move {
                    ops::cherry_pick(&r.git, &[s])
                        .await
                        .map(|()| "Cherry-picked".into())
                });
            }
            Cmd::Revert(id) => {
                let s = id.to_string();
                self.spawn_op("Revert", After::Nothing, move |r, _| async move {
                    ops::revert(&r.git, &[s]).await.map(|()| "Reverted".into())
                });
            }
            Cmd::FastForward { branch, to } => {
                self.spawn_op("Fast-forward", After::Nothing, move |r, _| async move {
                    // git fast-forwards whatever is checked out when it runs.
                    if ops::head_branch(&r.git).await.as_ref() != Some(&branch) {
                        return Err(prose![
                            Name(&branch),
                            " isn't checked out any more, so nothing was fast-forwarded."
                        ]
                        .into());
                    }
                    ops::fast_forward(&r.git, &to.to_string())
                        .await
                        .map(|()| format!("Fast-forwarded {branch} to {}", short(&to)))
                });
            }
            Cmd::ResetMenu(id) => {
                let items = vec![
                    act(
                        Some(Key::ch('s')),
                        "Soft: keep changes staged",
                        Cmd::Reset(id, ResetMode::Soft),
                    ),
                    act(
                        Some(Key::ch('m')),
                        "Mixed: keep changes unstaged",
                        Cmd::Reset(id, ResetMode::Mixed),
                    ),
                    act(
                        Some(Key::ch('h')),
                        "Hard: discard all changes",
                        Cmd::Reset(id, ResetMode::Hard),
                    ),
                ];
                self.open_menu(&format!("Reset to {}", short(&id)), items, None);
            }
            Cmd::Reset(id, mode) => {
                let s = id.to_string();
                self.spawn_op("Reset", After::Nothing, move |r, _| async move {
                    ops::reset(&r.git, &s, mode).await.map(|()| "Reset".into())
                });
            }
            Cmd::CopyHash(id) => self.copy_to_clipboard(&id.to_string()),
            Cmd::CopyText { text, what } => {
                self.clipboard = Some(text);
                self.set_status(format!("Copied {what}"), Level::Info);
            }
            Cmd::SelectCommits => {
                if self.history.anchor.is_some() {
                    self.drop_range();
                } else {
                    self.start_marking();
                    self.show_selected();
                }
            }
            Cmd::ToggleCommit => match (self.history.anchor, self.history.selected) {
                (Some(_), _) => self.keep_range(),
                (None, Selected::Commit(id)) => self.toggle_marked(id),
                (None, Selected::Workdir) => {}
            },
            Cmd::StopSelecting => self.stop_marking(),
            Cmd::SquashCommits(ids) => {
                let shown = self.detail.source;
                self.spawn_read(
                    {
                        let ids = ids.clone();
                        move |r| async move {
                            let mut msgs = Vec::new();
                            for id in ids.iter().rev() {
                                msgs.push(
                                    ops::commit_message(&r.git, &id.to_string())
                                        .await
                                        .unwrap_or_default(),
                                );
                            }
                            msgs.join("\n\n")
                        }
                    },
                    move |app, msg| {
                        let title = format!("Squash {}", commits_noun(ids.len()));
                        app.open_edit(
                            shown,
                            &title,
                            "Message for the combined commit",
                            &msg,
                            Purpose::SquashCommits(ids),
                        );
                    },
                );
            }
            Cmd::FixupCommits(ids) => {
                self.stop_marking();
                self.rebase_op("Fixup", move |r| async move {
                    rebase::several(&r.git, &exe, &ids, Action::Fixup).await
                });
            }
            Cmd::DropCommits(ids) => {
                self.stop_marking();
                self.rebase_op("Drop commits", move |r| async move {
                    rebase::several(&r.git, &exe, &ids, Action::Drop).await
                });
            }
            Cmd::CherryPickCommits(ids) => {
                self.stop_marking();
                // Git applies them in the order given, so the oldest goes first.
                let revs: Vec<String> = ids.iter().rev().map(ObjectId::to_string).collect();
                self.spawn_op("Cherry-pick", After::Nothing, move |r, _| async move {
                    ops::cherry_pick(&r.git, &revs)
                        .await
                        .map(|()| "Cherry-picked".into())
                });
            }
            Cmd::RevertCommits(ids) => {
                self.stop_marking();
                // Undo the newest first, as undoing them one by one would.
                let revs: Vec<String> = ids.iter().map(ObjectId::to_string).collect();
                self.spawn_op("Revert", After::Nothing, move |r, _| async move {
                    ops::revert(&r.git, &revs).await.map(|()| "Reverted".into())
                });
            }
            Cmd::CopyHashes(ids) => {
                self.stop_marking();
                let text: Vec<String> = ids.iter().map(ObjectId::to_string).collect();
                self.copy_to_clipboard(&text.join("\n"));
            }
            Cmd::AmendInto(id) => self.rebase_op("Amend into commit", move |r| async move {
                rebase::fixup_staged_into(&r.git, &r.exe, id).await
            }),
            Cmd::SetHidden(name, hide) => self.set_hidden(name, hide),
            Cmd::SetStashHidden(id, hide) => self.set_stash_hidden(id, hide),
            Cmd::ShowAllHidden => self.show_all_hidden(),
            Cmd::JumpTo(id) => {
                if !self.jump_to(id) {
                    self.set_status("That commit isn't loaded in the history yet", Level::Info);
                }
            }

            Cmd::Stage(u) if u.section() == Section::Staged => self.run_cmd(Cmd::Unstage(u)),
            Cmd::Stage(u) => self.apply_unit(u, ApplyMode::Stage, has_head),
            Cmd::Unstage(u) => self.apply_unit(u, ApplyMode::Unstage, has_head),
            Cmd::Discard(u) => self.apply_unit(u, ApplyMode::Discard, has_head),
            Cmd::RevertChanges { file, lines, noun } => {
                self.detail.anchor = None;
                self.spawn_op("Revert", After::Nothing, move |r, _| async move {
                    let selected = |h, l| lines.binary_search(&(h, l)).is_ok();
                    ops::apply_lines(&r.git, &file, ApplyMode::Revert, &selected).await?;
                    Ok(format!("Reverted {noun}"))
                });
            }
            Cmd::StageAll => {
                let after = After::MoveFolds {
                    files: self.workdir_files(&[
                        Section::Conflicted,
                        Section::Untracked,
                        Section::Unstaged,
                    ]),
                    to: vec![Section::Staged],
                };
                self.spawn_op("Stage all", after, move |r, _| async move {
                    ops::stage_all(&r.git)
                        .await
                        .map(|()| "Staged everything".into())
                });
            }
            Cmd::UnstageAll => {
                let after = After::MoveFolds {
                    files: self.workdir_files(&[Section::Staged]),
                    to: vec![Section::Unstaged, Section::Untracked],
                };
                self.spawn_op("Unstage all", after, move |r, _| async move {
                    ops::unstage_all(&r.git, has_head)
                        .await
                        .map(|()| "Unstaged everything".into())
                });
            }
            Cmd::Commit | Cmd::CommitAll => {
                let all = cmd == Cmd::CommitAll;
                let msg = self.message.text();
                if msg.trim().is_empty() {
                    self.set_status("Write a commit message first", Level::Warn);
                    self.focus = Focus::Message;
                    if self.detail.source != Source::Workdir {
                        self.select_workdir();
                    }
                    return;
                }
                let amend = self.amend;
                if all || amend || self.workdir.as_ref().is_some_and(|w| w.status.has_staged()) {
                    self.start_commit(msg, amend, all);
                    return;
                }
                // The status we have may be from before the last stage, since
                // it reloads in the background. So before saying that nothing
                // is staged, ask git. It exits with 1 when something is.
                self.spawn_read(
                    |r| async move { r.git.read(&["diff", "--cached", "--quiet"]).await.is_err() },
                    move |app, staged| {
                        // If the message or amend changed while git answered,
                        // the user did something else in the meantime.
                        if app.amend || app.message.text() != msg {
                            return;
                        }
                        if staged {
                            app.start_commit(msg, false, false);
                        } else if app.workdir.as_ref().is_some_and(|w| !w.status.is_clean()) {
                            app.run_cmd(Cmd::CommitAll);
                        } else {
                            app.set_status("There's nothing to commit", Level::Warn);
                        }
                    },
                );
            }
            Cmd::ToggleAmend => self.toggle_amend(),
            Cmd::StashPush => self.open_input(
                "Stash changes",
                "Optional message. Untracked files are included.",
                false,
                "",
                Purpose::StashPush,
            ),
            Cmd::StashFile(p) => {
                let what = match self.renamed_from(Section::Staged, std::slice::from_ref(&p))[..] {
                    [ref from] => format!("{from} → {p}"),
                    _ => p.to_string(),
                };
                self.open_input(
                    &format!("Stash {what}"),
                    "Optional message. Staged and unstaged changes are both stashed.",
                    false,
                    "",
                    Purpose::StashFile(p),
                );
            }
            Cmd::ToggleFold => self.toggle_fold(),
            Cmd::FoldAll => self.fold_all(),
            Cmd::LoadFull => self.load_full(),
            Cmd::OpenInEditor(p) => {
                let file = match &self.terdiff {
                    Some(t) => t.paths.new_file(&p),
                    None => Some(self.repo.workdir.join(fs_path(&p))),
                };
                self.suspend = file.map(Suspend::Edit);
            }
            Cmd::TakeSide(p, ours) => {
                self.spawn_op("Resolve", After::Nothing, move |r, _| async move {
                    ops::take_side(&r.git, &p, ours)
                        .await
                        .map(|()| format!("Resolved {p}"))
                });
            }
            Cmd::MarkResolved(p) => {
                self.spawn_op("Mark resolved", After::Nothing, move |r, _| async move {
                    ops::stage_paths(&r.git, &[&p])
                        .await
                        .map(|()| format!("Marked {p} as resolved"))
                });
            }
            Cmd::StartSelect => {
                if self.detail.depth() == Depth::Hunks {
                    self.descend(false);
                }
                if self.detail.depth() == Depth::Lines {
                    self.detail.anchor = match self.detail.anchor {
                        Some(_) => None,
                        None => Some(self.detail.cursor),
                    };
                }
            }
            Cmd::Descend => self.descend(false),
            Cmd::Ascend => self.ascend(),
            Cmd::NextHunk(fwd) => {
                self.detail.anchor = None;
                self.detail.jump(fwd, |r| matches!(r, Row::Hunk { .. }));
                self.ensure_doc_visible();
            }
            Cmd::NextFile(fwd) => {
                self.detail.anchor = None;
                self.detail.jump(fwd, |r| matches!(r, Row::File { .. }));
                self.ensure_doc_visible();
            }
            Cmd::MoveHunkEdge { top, out } => self.move_edge_at_cursor(top, out),
            Cmd::ResetHunkEdges => self.reset_hunk_edges(),

            Cmd::Checkout(b) => self.spawn_op("Checkout", After::Nothing, move |r, _| async move {
                ops::checkout(&r.git, &b)
                    .await
                    .map(|()| format!("Switched to {b}"))
            }),
            Cmd::CheckoutRemote(remote, name) => {
                let exists = self.refs.branch(name.as_ref()).is_some();
                self.spawn_op("Checkout", After::Nothing, move |r, _| async move {
                    ops::checkout_remote(&r.git, &remote, &name, exists)
                        .await
                        .map(|()| format!("Switched to {name}"))
                });
            }
            Cmd::RenameBranch(b) => {
                let initial = b.to_str_lossy().into_owned();
                self.open_input(
                    "Rename branch",
                    prose!["New name for ", Name(&b)],
                    false,
                    &initial,
                    Purpose::RenameBranch(b),
                );
            }
            Cmd::DeleteBranch(b, force) => {
                self.spawn_op("Delete branch", After::Nothing, move |r, _| async move {
                    match ops::delete_branch(&r.git, &b, force).await {
                        Ok(()) => Ok(format!("Deleted {b}")),
                        // Whether a branch is merged is git's to say. It checks
                        // against the upstream or HEAD, by rules that have
                        // changed between versions, so ask once it has refused.
                        Err(e) if !force && format!("{e:#}").contains("not fully merged") => {
                            Err(Refused {
                                why: format!("{b} isn't fully merged, so it wasn't deleted"),
                                force: Cmd::DeleteBranch(b, true),
                            }
                            .into())
                        }
                        Err(e) => Err(e),
                    }
                });
            }
            Cmd::DeleteRemoteBranch(remote, name) => {
                self.spawn_op(
                    "Delete remote branch",
                    After::Nothing,
                    move |r, _| async move {
                        ops::delete_remote_branch(&r.git, &remote, &name)
                            .await
                            .map(|()| format!("Deleted {name} on {remote}"))
                    },
                );
            }
            Cmd::SetUpstream(b) => {
                let configured = &self.refs.remotes[..self.refs.configured_remotes];
                let remote = configured
                    .iter()
                    .find(|r| *r == "origin")
                    .or(configured.first());
                let guess = match self
                    .refs
                    .branch(b.as_ref())
                    .and_then(|b| b.upstream.as_ref())
                {
                    Some(up) => up.to_string(),
                    None => format!(
                        "{}/{b}",
                        remote.map_or("origin".into(), |r| r.to_str_lossy())
                    ),
                };
                self.open_input(
                    "Set upstream",
                    prose!["Remote branch for ", Name(&b), " to track"],
                    false,
                    &guess,
                    Purpose::SetUpstream(b),
                );
            }
            Cmd::Merge(b) => self.spawn_op("Merge", After::Nothing, move |r, _| async move {
                ops::merge(&r.git, &b)
                    .await
                    .map(|()| format!("Merged {}", short_name(b.as_ref())))
            }),
            Cmd::RebaseOnto(b) => self.rebase_op("Rebase", move |r| async move {
                rebase::rebase_onto(&r.git, &b).await
            }),
            Cmd::DeleteTag(t) => {
                self.spawn_op("Delete tag", After::Nothing, move |r, _| async move {
                    ops::delete_tag(&r.git, &t)
                        .await
                        .map(|()| format!("Deleted tag {t}"))
                });
            }
            Cmd::PushTag(t) => {
                let remotes = self.refs.remotes[..self.refs.configured_remotes].to_vec();
                self.spawn_op("Push tag", After::Nothing, move |r, p| async move {
                    let Some(remote) = ops::push_remote(&r.git, &remotes).await else {
                        return Err(prose![
                            "This repository has no remotes, so ",
                            Name(&t),
                            " wasn't pushed."
                        ]
                        .into());
                    };
                    let refspec = [b"refs/tags/", t.as_bytes()].concat();
                    r.git
                        .run_streaming(
                            &[
                                os_str(b"push"),
                                os_str(b"--progress"),
                                os_str(b"--end-of-options"),
                                os_str(&remote),
                                os_str(&refspec),
                            ],
                            &crate::git::cli::RunOpts::default(),
                            |l| p(l.to_string()),
                        )
                        .await
                        .map(|_| format!("Pushed {t} to {remote}"))
                });
            }
            Cmd::StashApply(id, pop) => self.spawn_op(
                if pop { "Pop stash" } else { "Apply stash" },
                After::Nothing,
                move |r, _| async move {
                    ops::stash_apply(&r.git, id, pop)
                        .await
                        .map(|()| if pop { "Popped stash" } else { "Applied stash" }.into())
                },
            ),
            Cmd::StashDrop(id) => {
                self.spawn_op("Drop stash", After::Nothing, move |r, _| async move {
                    ops::stash_drop(&r.git, id)
                        .await
                        .map(|()| "Dropped stash".into())
                });
            }
            Cmd::ToggleSideSection(key) => {
                if !self.sidebar.collapsed.remove(&key) {
                    self.sidebar.collapsed.insert(key);
                }
                self.rebuild_sidebar(None);
            }

            Cmd::ContinueOp => {
                self.editing = None;
                let st = self.repo_state.clone();
                self.rebase_op("Continue", move |r| async move {
                    rebase::continue_op(&r.git, &st).await
                });
            }
            Cmd::AbortOp => {
                self.editing = None;
                let st = self.repo_state.clone();
                self.spawn_op("Abort", After::Nothing, move |r, _| async move {
                    Ok(match rebase::abort_op(&r.git, &st).await? {
                        Aborted::Undone => "Aborted".into(),
                        Aborted::Kept => "Aborted. The commits made so far stay.".into(),
                    })
                });
            }
            Cmd::SkipOp => {
                self.editing = None;
                let st = self.repo_state.clone();
                self.rebase_op("Skip", move |r| async move {
                    rebase::skip_op(&r.git, &st).await
                });
            }

            Cmd::PlanSet(a) => self.planner_set(a),
            Cmd::PlanMove(up) => {
                if let Some(p) = &mut self.planner {
                    p.move_selected(up);
                }
            }
            Cmd::PlanStart => self.planner_start(),
            Cmd::PlanCancel => self.planner = None,
        }
    }

    fn start_commit(&mut self, msg: String, amend: bool, all: bool) {
        // Stay in the message box if the commit has to wait.
        if !self.can_start_op() {
            return;
        }
        self.focus = Focus::Detail;
        let after = After::ClearMessage(msg.clone());
        if let Some(editing) = self.editing.clone().filter(|_| !amend) {
            let tx = self.tx.clone();
            self.spawn_op("Commit", after, move |r, _| async move {
                if all {
                    ops::stage_all(&r.git).await?;
                }
                let c = rebase::commit_edited(&r.git, &msg, &editing).await?;
                let status = match (c.outcome, &c.editing) {
                    (Some(Outcome::Done), _) => format!("{}. The rebase finished.", c.summary),
                    (Some(Outcome::Stopped), _) => {
                        format!("{}. The rebase stopped again.", c.summary)
                    }
                    (None, Some(_)) => {
                        format!("{}. Commit the rest, then continue (,C).", c.summary)
                    }
                    (None, None) => c.summary,
                };
                // This reaches the app before the op's result does.
                let _ = tx.send(AppEvent::ReadDone(Box::new(move |app: &mut App| {
                    app.editing = c.editing;
                })));
                Ok(status)
            });
            return;
        }
        self.spawn_op(
            if amend { "Amend" } else { "Commit" },
            after,
            move |r, _| async move {
                if all {
                    ops::stage_all(&r.git).await?;
                }
                ops::commit(&r.git, &msg, amend).await
            },
        );
    }

    /// Start editing the contents of commit `id`. When git has taken it off
    /// the branch, its message goes into the message box, replacing what
    /// was there.
    fn edit_contents(&mut self, id: ObjectId) {
        let exe = self.repo.exe.clone();
        let tx = self.tx.clone();
        self.spawn_op("Edit contents", After::Nothing, move |r, _| async move {
            let (editing, message) = rebase::edit_contents(&r.git, &exe, id).await?;
            let _ = tx.send(AppEvent::ReadDone(Box::new(move |app: &mut App| {
                app.amend = false;
                app.message_before_amend = None;
                app.message.set_text(&message);
                app.editing = Some(editing);
                // A split that started while git ran keeps the detail
                // pane and the focus.
                if app.split.is_none() {
                    app.select_workdir();
                    app.focus = Focus::Message;
                }
            })));
            Ok("Change what you like, then commit it (Ctrl+Enter)".to_string())
        });
    }

    fn rebase_op<F>(
        &mut self,
        label: &str,
        f: impl FnOnce(std::sync::Arc<super::Repo>) -> F + Send + 'static,
    ) where
        F: Future<Output = anyhow::Result<Outcome>> + Send + 'static,
    {
        self.spawn_op(label, After::Nothing, move |r, _| async move {
            Ok(match f(r).await? {
                Outcome::Done => "Done".to_string(),
                Outcome::Stopped => "Stopped. Make your changes, then continue (,C).".to_string(),
            })
        });
    }

    /// Open a menu. When the mouse opened it, it goes below the button for
    /// `from` if that's on screen, and at the mouse pointer otherwise.
    fn open_menu(&mut self, title: &str, items: Vec<ActionDef>, from: Option<&Cmd>) {
        let anchor = self.by_mouse.then(|| {
            let button = from.and_then(|cmd| {
                self.hits.iter().find_map(|(r, t)| match t {
                    Target::Button(c) if c == cmd => Some((r.x, r.y + 1)),
                    _ => None,
                })
            });
            button.unwrap_or(self.mouse)
        });
        self.overlays.push(Overlay::Menu(Menu {
            anchor,
            ..Menu::new(Some(title.to_string()), items)
        }));
    }

    /// Open the right-click menu for the pane that takes the keys, at `at`
    /// or near the selected row. Unlike other menus, it stays near the row
    /// when the keyboard opens it, because it acts on that row.
    pub fn open_context_menu(&mut self, at: Option<(u16, u16)>) {
        let items: Vec<ActionDef> = self
            .actions(self.context())
            .into_iter()
            .filter(|a| a.menu)
            .collect();
        if items.is_empty() {
            return;
        }
        let anchor = at.unwrap_or_else(|| {
            // The message box is drawn above the rows, so its menu goes
            // under it.
            let m = self.areas.message;
            let context = self.context();
            if context == Context::Detail && self.doc_top() > self.detail.cursor && m.height > 0 {
                return (m.x + 3, m.bottom());
            }
            let a = match context {
                Context::Planner => (
                    self.areas.planner_rows,
                    self.planner
                        .as_ref()
                        .map_or(0, |p| p.selected.saturating_sub(p.scroll.offset())),
                ),
                Context::Sidebar => (
                    self.areas.sidebar,
                    self.sidebar.selected.saturating_sub(self.sidebar.scroll),
                ),
                Context::History => (
                    self.areas.history,
                    // The menu goes below the second row of the entry.
                    ((self.history.current_row() + 1) * usize::from(HISTORY_ROW_HEIGHT))
                        .saturating_sub(self.history.scroll + 1),
                ),
                _ => (
                    self.areas.doc,
                    self.detail.cursor.saturating_sub(self.detail.scroll),
                ),
            };
            (
                a.0.x + 4,
                a.0.y + (a.1 as u16).min(a.0.height.saturating_sub(1)) + 1,
            )
        });
        self.overlays.push(Overlay::Menu(Menu {
            anchor: Some(anchor),
            ..Menu::new(None, items)
        }));
    }

    /// Ask which remote to push `branch`, which has no upstream, to, and
    /// make the branch there its upstream. The menu starts on the remote
    /// that a plain `git push` would go to.
    fn choose_push_remote(&mut self, branch: BString, force: bool) {
        let remotes = self.refs.remotes[..self.refs.configured_remotes].to_vec();
        if remotes.is_empty() {
            self.set_status(
                format!("{branch} has no upstream, and this repository has no remotes to push to"),
                Level::Error,
            );
            return;
        }
        self.spawn_read(
            {
                let remotes = remotes.clone();
                move |r| async move { ops::push_remote(&r.git, &remotes).await }
            },
            move |app, guess| {
                if !app.overlays.is_empty() {
                    return;
                }
                let selected = guess
                    .and_then(|g| remotes.iter().position(|r| *r == g))
                    .unwrap_or(0);
                let opts = ops::PushOpts {
                    dest: None,
                    set_upstream: true,
                    force,
                };
                let items = remotes
                    .iter()
                    .map(|r| {
                        let cmd = Cmd::PushTo {
                            branch: branch.clone(),
                            remotes: vec![r.clone()],
                            opts: opts.clone(),
                        };
                        act(None, r.to_str_lossy(), cmd)
                    })
                    .collect();
                let title = format!("{branch} has no upstream. Push to:");
                app.overlays.push(Overlay::Menu(Menu {
                    selected,
                    ..Menu::new(Some(title), items)
                }));
            },
        );
    }

    /// Fetch what the fetch dialog chose, and remember the choices for
    /// next time. With no remote chosen, the dialog stays open. The
    /// dialog for one remote only changes the prune choice.
    fn submit_fetch(&mut self, d: FetchDialog) {
        let remotes = d.chosen();
        if remotes.is_empty() {
            self.set_status("Choose a remote to fetch from", Level::Warn);
            self.overlays.push(Overlay::Fetch(d));
            return;
        }
        let skip = if d.single.is_some() {
            self.fetch.skip.clone()
        } else {
            d.remotes
                .iter()
                .filter(|(_, on)| !on)
                .map(|(r, _)| r.clone())
                .collect()
        };
        self.set_fetch_choices(crate::state::FetchChoices {
            prune: d.prune,
            skip,
        });
        self.run_cmd(Cmd::FetchRemotes {
            remotes,
            prune: d.prune,
        });
    }

    fn open_input(
        &mut self,
        title: &str,
        hint: impl Into<Prose>,
        multiline: bool,
        initial: &str,
        purpose: Purpose,
    ) {
        let mut text = TextArea::with_text(multiline, initial);
        if multiline {
            text.text_width = self.cfg.message_width();
        }
        self.overlays.push(Overlay::Input(InputBox {
            title: title.into(),
            hint: hint.into(),
            text,
            purpose,
        }));
    }

    /// Read the message of commit `id` and open it in the editor for a
    /// reword, with the cursor at its end or its start.
    fn reword(&mut self, id: ObjectId, at_end: bool) {
        let shown = self.detail.source;
        self.spawn_read(
            move |r| async move {
                ops::commit_message(&r.git, &id.to_string())
                    .await
                    .unwrap_or_default()
            },
            move |app, msg| {
                if app.open_edit(shown, "Reword commit", "", &msg, Purpose::Reword(id))
                    && !at_end
                    && let Some(e) = &mut app.edit
                {
                    e.input.text.move_to_start();
                }
            },
        );
    }

    /// Start editing a commit message in the detail pane, with the cursor
    /// at the end. `shown` is what the pane showed when the command ran, a
    /// commit or a comparison. If it shows something else now, or
    /// something else has taken over the screen, the user has moved on and
    /// we do nothing. Returns whether the editor opened.
    pub(super) fn open_edit(
        &mut self,
        shown: Source,
        title: &str,
        hint: impl Into<Prose>,
        initial: &str,
        purpose: Purpose,
    ) -> bool {
        if !shown.is_commit()
            || self.detail.source != shown
            || !self.overlays.is_empty()
            || self.planner.is_some()
            || self.edit.is_some()
        {
            return false;
        }
        let mut text = TextArea::with_text(true, initial);
        text.text_width = self.cfg.message_width();
        self.edit = Some(MessageEdit {
            input: InputBox {
                title: title.into(),
                hint: hint.into(),
                text,
                purpose,
            },
            shown,
            focus: self.focus,
        });
        self.detail.hide_message = true;
        self.rebuild_doc();
        true
    }

    /// Close the message editor and give back what it took over.
    fn close_edit(&mut self) -> Option<MessageEdit> {
        let e = self.edit.take()?;
        self.focus = e.focus;
        self.detail.hide_message = false;
        self.rebuild_doc();
        Some(e)
    }

    /// Do what the message editor is for, and close it. If that has to wait
    /// for another operation, the editor stays open.
    pub fn submit_edit(&mut self) {
        let starts_op = self
            .edit
            .as_ref()
            .is_some_and(|e| e.input.purpose.starts_op());
        if starts_op && !self.can_start_op() {
            return;
        }
        if let Some(e) = self.close_edit() {
            self.submit_input(e.input.clone());
            if starts_op {
                self.keep_draft(Draft::Edit(e));
            }
        }
    }

    pub fn cancel_edit(&mut self) {
        if let Some(e) = self.close_edit() {
            self.cancel_input(&e.input);
        }
    }

    /// Keep what the user wrote until the operation that it started is
    /// done. Submitting it may have started none, for example because it
    /// was blank. The message of a split stays with the split
    /// (`Split::message`).
    pub(super) fn keep_draft(&mut self, draft: Draft) {
        let split = match &draft {
            Draft::Input(b) | Draft::Edit(MessageEdit { input: b, .. }) => {
                matches!(b.purpose, Purpose::Split { .. })
            }
            Draft::Plan(_) => false,
        };
        if self.busy.is_some() && !split {
            self.draft = Some(draft);
        }
    }

    /// Open what the user wrote again after its operation failed. The user
    /// may have moved on while it ran, so it goes under any dialogs that
    /// are open now. A message whose commit isn't on the screen any more
    /// opens in a dialog instead of the detail pane.
    pub(super) fn reopen_draft(&mut self, draft: Draft) {
        let taken = self.planner.is_some() || self.edit.is_some() || self.split.is_some();
        match draft {
            Draft::Plan(p) => {
                self.failed_plan = Some(p);
                self.reopen_plan();
            }
            Draft::Edit(e) if !taken && self.detail.source == e.shown => {
                self.edit = Some(MessageEdit {
                    focus: self.focus,
                    ..e
                });
                self.detail.hide_message = true;
                self.rebuild_doc();
            }
            Draft::Edit(MessageEdit { input, .. }) | Draft::Input(input) => {
                self.overlays.insert(0, Overlay::Input(input));
            }
        }
    }

    /// Open the plan of a rebase that failed again, unless something else
    /// has taken over the panes. Then it waits until that is done.
    pub(super) fn reopen_plan(&mut self) {
        if self.planner.is_none() && self.edit.is_none() && self.split.is_none() {
            self.planner = self.failed_plan.take();
        }
    }

    /// Do what the top dialog is for, and close it. If that has to wait for
    /// another operation, the dialog stays open as it is, so that nothing
    /// that was written or chosen in it is lost.
    pub fn submit_dialog(&mut self) {
        let starts_op = match self.overlays.last() {
            Some(Overlay::Input(b)) => b.purpose.starts_op(),
            Some(Overlay::Fetch(_) | Overlay::Push(_)) => true,
            // All the questions are about operations, except for this one.
            Some(Overlay::Confirm { yes, .. }) => {
                !matches!(yes, Cmd::Confirmed(cmd) if **cmd == Cmd::StopSplit)
            }
            _ => return,
        };
        if starts_op && !self.can_start_op() {
            return;
        }
        match self.overlays.pop() {
            Some(Overlay::Input(b)) => {
                self.submit_input(b.clone());
                if starts_op {
                    self.keep_draft(Draft::Input(b));
                }
            }
            Some(Overlay::Fetch(d)) => self.submit_fetch(d),
            Some(Overlay::Push(d)) => self.run_cmd(d.cmd()),
            Some(Overlay::Confirm { yes, .. }) => self.run_cmd(yes),
            _ => {}
        }
    }

    fn submit_input(&mut self, b: InputBox) {
        let text = b.text.text();
        let exe = self.repo.exe.clone();
        let name = text.trim().to_string();
        match b.purpose {
            _ if name.is_empty()
                && !matches!(
                    b.purpose,
                    Purpose::StashPush | Purpose::StashFile(_) | Purpose::Split { .. }
                ) =>
            {
                self.set_status("Nothing entered", Level::Warn);
                self.cancel_input(&b);
            }
            Purpose::NewBranch { at } => {
                self.spawn_op("New branch", After::Nothing, move |r, _| async move {
                    ops::create_branch(&r.git, &name, &at, true)
                        .await
                        .map(|()| format!("Created and switched to {name}"))
                });
            }
            Purpose::RenameBranch(old) => {
                self.spawn_op("Rename branch", After::Nothing, move |r, _| async move {
                    ops::rename_branch(&r.git, &old, &name)
                        .await
                        .map(|()| format!("Renamed {old} to {name}"))
                });
            }
            Purpose::NewTag(id) => {
                self.spawn_op("New tag", After::Nothing, move |r, _| async move {
                    ops::create_tag(&r.git, &name, &id.to_string(), None)
                        .await
                        .map(|()| format!("Created tag {name}"))
                });
            }
            Purpose::SetUpstream(branch) => {
                // git won't track a branch that doesn't exist. When the
                // name is a branch of a remote that we haven't seen there,
                // offer to create it by pushing.
                let exists = self.refs.branch(name.as_bytes().as_bstr()).is_some()
                    || self.refs.remote_branch(name.as_bytes().as_bstr()).is_some();
                if !exists
                    && let Some((remote, dest)) = self.refs.split_remote_branch(name.as_bytes())
                {
                    let (remote, dest) = (BString::from(remote), BString::from(dest));
                    self.overlays.push(Overlay::Confirm {
                        title: "Create remote branch?".into(),
                        body: prose![
                            Name(&remote),
                            " has no branch ",
                            Name(&dest),
                            ". Push ",
                            Name(&branch),
                            " to create it there, and make it the upstream?"
                        ],
                        yes: Cmd::PushTo {
                            branch,
                            remotes: vec![remote],
                            opts: ops::PushOpts {
                                dest: Some(dest),
                                set_upstream: true,
                                force: false,
                            },
                        },
                        yes_label: "Push".into(),
                    });
                    return;
                }
                self.spawn_op("Set upstream", After::Nothing, move |r, _| async move {
                    ops::set_upstream(&r.git, &branch, &name)
                        .await
                        .map(|()| format!("{branch} now tracks {name}"))
                });
            }
            Purpose::Reword(id) => self.rebase_op("Reword", move |r| async move {
                rebase::reword(&r.git, &exe, id, &text).await
            }),
            Purpose::Squash(id) => self.rebase_op("Squash", move |r| async move {
                rebase::single(&r.git, &exe, id, Action::Squash(text)).await
            }),
            Purpose::SquashCommits(ids) => {
                self.stop_marking();
                self.rebase_op("Squash", move |r| async move {
                    rebase::several(&r.git, &exe, &ids, Action::Squash(text)).await
                });
            }
            Purpose::StashPush => self.spawn_op("Stash", After::Nothing, move |r, _| async move {
                ops::stash_push(&r.git, &name, true, false)
                    .await
                    .map(|()| "Stashed changes".into())
            }),
            Purpose::StashFile(p) => {
                // A staged rename takes the file it deleted along.
                let mut paths = vec![p.clone()];
                paths.extend(self.renamed_from(Section::Staged, &paths));
                self.spawn_op("Stash file", After::Nothing, move |r, _| async move {
                    ops::stash_file(&r.git, &paths, &name)
                        .await
                        .map(|()| format!("Stashed {p}"))
                });
            }
            Purpose::Split { before } => self.finish_split(before, text),
            Purpose::PlannerMessage(id) => {
                if let Some(p) = &mut self.planner
                    && let Some(r) = p.rows.iter_mut().find(|r| r.id == id)
                {
                    r.message = Some(text);
                }
            }
            Purpose::ContextLines => match name.parse::<u32>() {
                Ok(n) if n <= config::MAX_CONTEXT_LINES => {
                    self.change_config(|c| c.context_lines = n);
                }
                _ => self.set_status(
                    format!(
                        "Context lines must be a number from 0 to {}",
                        config::MAX_CONTEXT_LINES
                    ),
                    Level::Error,
                ),
            },
            Purpose::TabWidth => match name.parse::<usize>() {
                Ok(n) if (1..=config::MAX_TAB_WIDTH).contains(&n) => {
                    self.change_config(|c| c.tab_width = n);
                }
                _ => self.set_status(
                    format!(
                        "The tab width must be a number from 1 to {}",
                        config::MAX_TAB_WIDTH
                    ),
                    Level::Error,
                ),
            },
            Purpose::TextWidth => match name.parse::<usize>() {
                Ok(n) if n <= config::MAX_TEXT_WIDTH => {
                    self.change_config(|c| c.text_width = n);
                }
                _ => self.set_status(
                    format!(
                        "The commit message width must be a number from 0 to {}",
                        config::MAX_TEXT_WIDTH
                    ),
                    Level::Error,
                ),
            },
        }
    }

    pub fn cancel_input(&mut self, b: &InputBox) {
        if let Purpose::Split { .. } = b.purpose {
            self.keep_split_message(b.text.text());
        }
        // Without a message, reword and squash make no sense.
        if let Purpose::PlannerMessage(id) = b.purpose
            && let Some(p) = &mut self.planner
            && let Some(r) = p.rows.iter_mut().find(|r| r.id == id)
            && r.message.is_none()
        {
            r.action = PlanAction::Pick;
        }
    }

    fn apply_unit(&mut self, unit: Unit, mode: ApplyMode, has_head: bool) {
        let (label, past) = match mode {
            ApplyMode::Stage => ("Stage", "Staged"),
            ApplyMode::Unstage => ("Unstage", "Unstaged"),
            ApplyMode::Discard => ("Discard", "Discarded"),
            ApplyMode::Revert => ("Revert", "Reverted"),
        };
        let noun = unit.noun();
        let done = format!("{past} {noun}");
        let paths: Vec<BString> = match &unit {
            Unit::Section(sec) => self
                .section_files(*sec)
                .iter()
                .map(|f| f.path().to_owned())
                .collect(),
            Unit::File(_, path) => vec![path.clone()],
            Unit::Files(_, paths) => paths.clone(),
            _ => Vec::new(),
        };
        // A file that is staged or unstaged as a whole keeps its fold.
        let moved = || paths.iter().map(|p| (unit.section(), p.clone())).collect();
        let after = match (&unit, mode) {
            (Unit::Section(_) | Unit::File(..) | Unit::Files(..), ApplyMode::Stage) => {
                After::MoveFolds {
                    files: moved(),
                    to: vec![Section::Staged],
                }
            }
            (Unit::Section(_) | Unit::File(..) | Unit::Files(..), ApplyMode::Unstage) => {
                After::MoveFolds {
                    files: moved(),
                    to: vec![Section::Unstaged, Section::Untracked],
                }
            }
            _ => After::Nothing,
        };
        // Unstaging a rename also puts back the file that it deleted.
        let mut paths = paths;
        if mode == ApplyMode::Unstage {
            paths.extend(self.renamed_from(unit.section(), &paths));
        }
        self.detail.anchor = None;
        self.spawn_op(label, after, move |r, _| async move {
            let git = &r.git;
            match (&unit, mode) {
                (Unit::Section(Section::Staged), ApplyMode::Unstage) => {
                    ops::unstage_all(git, has_head).await?;
                }
                (Unit::Section(_) | Unit::File(..) | Unit::Files(..), ApplyMode::Stage) => {
                    ops::stage_paths(git, &paths).await?;
                }
                (Unit::Section(_) | Unit::File(..) | Unit::Files(..), ApplyMode::Unstage) => {
                    ops::unstage_paths(git, &paths, has_head).await?;
                }
                (
                    Unit::Section(s) | Unit::File(s, _) | Unit::Files(s, _),
                    ApplyMode::Discard | ApplyMode::Revert,
                ) => {
                    if *s == Section::Untracked {
                        ops::delete_untracked(git, &paths).await?;
                    } else {
                        ops::discard_paths(git, &paths).await?;
                    }
                }
                (Unit::Hunk(_, f, hunks), _) => {
                    ops::apply_lines(git, f, mode, &|h, _| hunks.contains(&h)).await?;
                }
                (Unit::Lines(_, f, set), _) => {
                    ops::apply_lines(git, f, mode, &|h, l| set.contains(&(h, l))).await?;
                }
            }
            Ok(done)
        });
    }

    /// The paths that the files at `paths` in `sec` were renamed from. A
    /// command on a whole renamed file names that path too, because the
    /// rename deleted it. The files are looked up when the command runs,
    /// so it takes the file as the user sees it then.
    fn renamed_from(&self, sec: Section, paths: &[BString]) -> Vec<BString> {
        self.section_files(sec)
            .iter()
            .filter(|f| paths.iter().any(|p| p.as_bstr() == f.path()))
            .filter_map(|f| f.renamed_from().map(ToOwned::to_owned))
            .collect()
    }

    /// The section and path of each file in these sections of the working
    /// directory.
    fn workdir_files(&self, sections: &[Section]) -> Vec<(Section, BString)> {
        sections
            .iter()
            .flat_map(|&sec| {
                self.section_files(sec)
                    .iter()
                    .map(move |f| (sec, f.path().to_owned()))
            })
            .collect()
    }

    fn toggle_fold(&mut self) {
        let row = self.detail.rows.get(self.detail.cursor).cloned();
        match row {
            Some(Row::Section(s)) => {
                if !self.detail.collapsed_sections.remove(&s) {
                    self.detail.collapsed_sections.insert(s);
                }
            }
            Some(r) => {
                if let Some((sec, fi)) = r.file()
                    && let Some(f) = self.section_files(sec).get(fi)
                {
                    let path = f.path().to_owned();
                    let fold = !self.detail.collapsed.contains(&(sec, path.clone()));
                    self.set_folded([(sec, path, fold)]);
                    // Keep the cursor on the file header.
                    if let Some(i) = self
                        .detail
                        .rows
                        .iter()
                        .position(|r| *r == Row::File { sec, file: fi })
                    {
                        self.detail.cursor = i;
                    }
                }
            }
            None => {}
        }
        self.detail.anchor = None;
        self.rebuild_doc();
        // A file folded from inside, or from its header at the top of the
        // pane, has its header above the rows on screen. Put the header
        // at the top.
        let d = &mut self.detail;
        if matches!(d.rows.get(d.cursor), Some(Row::File { .. })) && d.cursor < d.scroll {
            d.scroll = d.cursor;
        }
    }

    fn fold_all(&mut self) {
        let keys: Vec<(Section, BString)> = self
            .detail
            .rows
            .iter()
            .filter_map(|r| match r {
                Row::File { sec, file } => self
                    .section_files(*sec)
                    .get(*file)
                    .map(|f| (*sec, f.path().to_owned())),
                _ => None,
            })
            .collect();
        let all_folded = keys.iter().all(|k| self.detail.collapsed.contains(k));
        self.set_folded(keys.into_iter().map(|(sec, path)| (sec, path, !all_folded)));
        self.rebuild_doc();
    }

    fn load_full(&mut self) {
        let Some((sec, fi)) = self.detail.rows.get(self.detail.cursor).and_then(Row::file) else {
            return;
        };
        let Some(f) = self.section_files(sec).get(fi) else {
            return;
        };
        if !f.too_large {
            return;
        }
        let ctx = self.cfg.context_lines;
        match sec {
            Section::Unstaged | Section::Staged => {
                let f = f.clone();
                self.spawn_read(
                    move |r| async move {
                        crate::git::workdir::load_full_diff(&r.git, &f, sec == Section::Staged, ctx)
                            .await
                    },
                    move |app, full| match full {
                        Ok(Some((full, texts))) => app.put_full_diff(sec, full, texts),
                        Ok(None) => {}
                        Err(e) => app.show_error("Loading the diff failed", &e),
                    },
                );
            }
            Section::Untracked => {
                let path = f.path().to_owned();
                self.spawn_read(
                    move |r| async move {
                        crate::git::workdir::load_full_untracked(&r.git, path.as_bstr(), ctx).await
                    },
                    move |app, (full, texts)| app.put_full_diff(sec, full, texts),
                );
            }
            // terdiff loads everything again, and from then on shows
            // every diff in full, however often the files change.
            Section::Commit if self.detail.source == Source::Paths => {
                if let Some(t) = &mut self.terdiff {
                    t.full = true;
                    self.request_commit();
                }
            }
            Section::Commit => {
                let Some((id, base)) = self
                    .detail
                    .commit
                    .as_ref()
                    .map(|c| (c.id, c.base.as_ref().map(|b| b.id)))
                else {
                    return;
                };
                let source = self.detail.source;
                let renames = !matches!(source, Source::Split(_));
                self.spawn_read(
                    move |r| async move {
                        crate::git::commit::load_with(&r.git, id, base, ctx, usize::MAX, renames)
                            .await
                    },
                    move |app, full| {
                        if app.detail.source != source
                            || app.detail.commit.as_ref().is_none_or(|c| c.id != id)
                        {
                            return;
                        }
                        match full {
                            Ok(full) => {
                                app.detail.set_commit(Arc::new(full));
                                app.rebuild_doc();
                            }
                            Err(e) => app.show_error("Loading the diff failed", &e),
                        }
                    },
                );
            }
            Section::Conflicted => {}
        }
    }

    /// Show the whole diff of a working directory file in place of the
    /// shortened one. The status may have reloaded while git worked, so
    /// look the file up again by its paths. If it's gone, or no longer cut
    /// short, leave it alone.
    fn put_full_diff(&mut self, sec: Section, full: FileDiff, texts: FileTexts) {
        let Some(w) = &mut self.workdir else { return };
        let (list, all_texts) = match sec {
            Section::Staged => (&mut w.staged, &mut w.staged_texts),
            Section::Unstaged => (&mut w.unstaged, &mut w.unstaged_texts),
            Section::Untracked => (&mut w.untracked, &mut w.untracked_texts),
            Section::Commit | Section::Conflicted => return,
        };
        let Some(i) = list.iter().position(|f| {
            f.too_large && f.old_path == full.old_path && f.new_path == full.new_path
        }) else {
            return;
        };
        list[i] = Arc::new(full);
        if let Some(t) = all_texts.get_mut(i) {
            *t = texts;
        }
        if self.detail.source == Source::Workdir {
            self.detail.reset_for_reload();
            self.rebuild_doc();
        }
    }
}

/// The `(hunk, line)` indexes of the changed lines in these hunks of `f`.
pub(super) fn all_changed_lines(f: &FileDiff, hunks: Range<usize>) -> Vec<(usize, usize)> {
    f.hunks
        .get(hunks.clone())
        .unwrap_or_default()
        .iter()
        .zip(hunks)
        .flat_map(|(h, hi)| h.changed_lines().map(move |li| (hi, li)))
        .collect()
}

/// What discarding `paths` in `sec` does, for the dialog that asks first.
fn discard_what(sec: Section, paths: &[BString]) -> Prose {
    let paths: Vec<String> = paths
        .iter()
        .map(|p| p.to_str_lossy().into_owned())
        .collect();
    let list = name_list(&paths, "other files");
    if sec == Section::Untracked {
        prose![list, " will be deleted"]
    } else {
        prose!["unstaged changes to ", list, " will be lost"]
    }
}

/// The actions on a tag, in the sidebar and in its submenu in the
/// history.
fn tag_actions(t: &Tag) -> Vec<ActionDef> {
    vec![
        act(
            Some(Key::ch('d')),
            "Delete tag",
            Cmd::DeleteTag(t.name.clone()),
        )
        .hint(),
        act(Some(Key::ch('P')), "Push tag", Cmd::PushTag(t.name.clone())),
        act(
            Some(Key::ch('b')),
            "New branch from here…",
            Cmd::NewBranch(t.refname()),
        ),
    ]
}

/// A menu item, with the key `key`, for the refs at a commit, given as
/// their labels, names and actions. With one ref, it opens a submenu of
/// that ref's actions, labelled as given. With more, it is labelled
/// `plural` and opens a submenu with a submenu for each of them, named
/// by their names.
fn ref_submenu(
    key: Key,
    plural: &str,
    mut subs: Vec<(String, String, Vec<ActionDef>)>,
) -> Option<ActionDef> {
    if subs.len() > 1 {
        let items = subs
            .into_iter()
            .enumerate()
            .map(|(i, (_, name, items))| {
                // The first nine get the keys 1 to 9.
                let key = char::from_digit(i as u32 + 1, 10).map(Key::ch);
                act(key, name.clone(), Cmd::Submenu { title: name, items })
            })
            .collect();
        return Some(act(
            Some(key),
            plural,
            Cmd::Submenu {
                title: plural.into(),
                items,
            },
        ));
    }
    let (label, title, items) = subs.pop()?;
    Some(act(Some(key), label, Cmd::Submenu { title, items }))
}

/// "1 commit" or "3 commits".
fn commits_noun(n: usize) -> String {
    if n == 1 {
        "1 commit".to_string()
    } else {
        format!("{n} commits")
    }
}

/// The commits that dropping `ids` removes, for the dialog that asks first.
fn list_commits(ids: &[ObjectId]) -> Prose {
    let ids: Vec<String> = ids.iter().map(short).collect();
    match ids.len() {
        0 => Prose::default(),
        1 => prose!["Commit ", name_list(&ids, "others")],
        _ => prose!["Commits ", name_list(&ids, "others")],
    }
}

/// Names in a sentence, as in "a, b and c". When there are more than
/// five, the first four are named and the rest only counted, as in
/// "a, b, c, d and 3 {others}".
fn name_list(names: &[String], others: &str) -> Prose {
    const SHOWN: usize = 5;
    match names {
        [] => Prose::default(),
        [one] => Name(one).into(),
        [rest @ .., last] if names.len() <= SHOWN => {
            prose![
                Prose::join(rest.iter().map(Name), ", "),
                " and ",
                Name(last)
            ]
        }
        _ => prose![
            Prose::join(names[..SHOWN - 1].iter().map(Name), ", "),
            format!(" and {} {others}", names.len() - (SHOWN - 1))
        ],
    }
}

pub fn short(id: &ObjectId) -> String {
    id.short()
}

/// The name to show for a ref, given by its full name, or for a commit id.
fn short_name(s: &BStr) -> String {
    // Ids have 64 digits in a SHA-256 repository.
    if matches!(s.len(), 40 | 64) && s.iter().all(u8::is_ascii_hexdigit) {
        s[..7].to_str_lossy().into_owned()
    } else {
        short_ref(s).to_str_lossy().into_owned()
    }
}
