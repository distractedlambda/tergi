//! Application state and the event loop.

pub mod cmd;
pub mod doc;
mod hunk_edges;
pub mod input;
pub mod planner;
pub mod run;
pub mod split;
pub mod tab;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::Result;
use bstr::{BStr, BString, ByteSlice as _};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use tokio::runtime::Handle;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::task::JoinSet;

use crate::config::Config;
use crate::exe::Running;
use crate::git::ObjectId;
use crate::git::cli::{Git, RunOpts};
use crate::git::commit::CommitDetail;
use crate::git::diff::{DEFAULT_LINE_LIMIT, FileDiff};
use crate::git::graph::GraphRow;
use crate::git::log::{self, CommitInfo};
use crate::git::rebase::{self, RepoState};
use crate::git::refs::{Hidden, Label, Refs};
use crate::git::workdir::Workdir;
use crate::highlight::{self, FileHighlight, Highlighter};
use crate::state::{self, Store};
use crate::terdiff;
use crate::theme::{TerminalColors, Theme};
use crate::ui::edge::EdgeScroll;
use crate::ui::prose::Prose;
use crate::ui::textarea::{Register, TextArea};
use crate::ui::wheel::Wheel;
use crate::util::Generation;
use crate::watch;

pub use cmd::Cmd;
use doc::{Detail, Row};
pub use hunk_edges::side_of;
use planner::Planner;

/// Everything about the repository that background tasks need.
pub struct Repo {
    pub git: Git,
    pub workdir: PathBuf,
    pub git_dir: PathBuf,
    pub common_dir: PathBuf,
    /// Our own executable, which git calls back into as a sequence editor.
    pub exe: PathBuf,
}

impl Repo {
    /// Open the repository that `path` is in.
    pub async fn open(path: &std::path::Path) -> Result<Repo> {
        if !path.exists() {
            anyhow::bail!("{} doesn't exist", path.display());
        }
        let shown = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        // Git runs in a folder, so start from the one a file is in.
        let dir = if shown.is_dir() {
            shown.clone()
        } else {
            shown.parent().map_or(shown.clone(), Path::to_path_buf)
        };
        let probe = Git::new(&dir);
        // We look for one message below, so ask for it in English.
        let opts = RunOpts {
            env: vec![("LC_ALL", "C".into())],
            ..RunOpts::default()
        };
        let args = [
            "rev-parse",
            "--is-bare-repository",
            "--is-inside-git-dir",
            "--absolute-git-dir",
            "--git-common-dir",
        ];
        let out = probe.read_opts(&args, &opts).await.map_err(|e| {
            if e.to_string().contains("not a git repository") {
                anyhow::anyhow!("{} is not inside a git repository", shown.display())
            } else {
                anyhow::anyhow!("could not open the repository: {e:#}")
            }
        })?;
        let out = out.stdout;
        let lines: Vec<&[u8]> = out
            .strip_suffix(b"\n")
            .unwrap_or(&out)
            .split(|&b| b == b'\n')
            .collect();
        let [bare, inside_git_dir, git_dir, common_dir] = lines[..] else {
            anyhow::bail!(
                "could not open the repository: git rev-parse printed something unexpected"
            );
        };
        if bare == b"true" {
            anyhow::bail!("bare repositories aren't supported");
        }
        if inside_git_dir == b"true" {
            anyhow::bail!(
                "{} is inside the git folder, not the working tree",
                shown.display()
            );
        }
        let git_dir = crate::util::fs_path(git_dir).to_path_buf();
        // Git gives the common folder relative to where it ran.
        let common_dir = dir.join(crate::util::fs_path(common_dir));
        let common_dir = common_dir.canonicalize().unwrap_or(common_dir);
        let top = probe
            .read(&["rev-parse", "--show-toplevel"])
            .await
            .map_err(|e| anyhow::anyhow!("could not open the repository: {e:#}"))?
            .stdout;
        let workdir = crate::util::fs_path(top.strip_suffix(b"\n").unwrap_or(&top)).to_path_buf();
        let workdir = workdir.canonicalize().unwrap_or(workdir);
        Ok(Repo {
            git: Git::new(&workdir),
            workdir,
            git_dir,
            common_dir,
            exe: std::env::current_exe().unwrap_or_else(|_| PathBuf::from("tergi")),
        })
    }

    /// A folder that needn't be in a repository, for terdiff. It runs git
    /// there only to find the user's editor, which works anywhere.
    pub fn folder(dir: &Path) -> Repo {
        Repo {
            git: Git::new(dir),
            workdir: dir.to_path_buf(),
            git_dir: dir.to_path_buf(),
            common_dir: dir.to_path_buf(),
            exe: std::env::current_exe().unwrap_or_else(|_| PathBuf::from("tergi")),
        }
    }
}

pub enum AppEvent {
    Input(crossterm::event::Event),
    History(log::Batch),
    HistoryError(u64, String),
    Refs(Result<Refs>),
    Workdir(Box<Result<Workdir>>),
    Commit(Box<LoadedCommit>),
    Highlight(highlight::Key, FileHighlight),
    OpDone(OpResult),
    Progress(String),
    Watch(watch::Event),
    /// The config file changed. This holds the new config, or why the
    /// change can't be used.
    ConfigChanged(Result<Config, String>),
    /// Whether another program is now where the running executable was
    /// started from.
    Updated(bool),
    /// A read started by `App::spawn_read` finished. This applies its
    /// result.
    ReadDone(Box<dyn FnOnce(&mut App) + Send>),
    /// Saving a change to the hidden branches and stashes or the folds
    /// failed.
    SaveFailed(String),
    Tick,
}

/// A commit or comparison that the detail pane asked for.
pub struct LoadedCommit {
    request: u64,
    source: doc::Source,
    commit: Result<CommitDetail>,
    /// The files that were folded the last time the user changed the folds
    /// in this commit, if the store remembers them, or why reading them
    /// failed.
    folded: Result<Option<HashSet<BString>>, String>,
}

/// Reports progress lines from a running operation.
pub type Progress = Arc<dyn Fn(String) + Send + Sync>;

pub struct OpResult {
    pub label: String,
    pub result: Result<String>,
    pub after: After,
}

/// What an operation fails with when git refused to do something that it
/// would do if forced, such as deleting a branch that isn't fully merged.
/// `on_op_done` doesn't count it as a failure. It asks whether to run
/// `force`, the command that forces it, with the question that
/// `confirm_for` has for that command (`App::offer_force`).
#[derive(Debug)]
pub struct Refused {
    /// Why nothing happened, for the status bar.
    pub why: String,
    pub force: Cmd,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.why)
    }
}

impl std::error::Error for Refused {}

/// What to do in the UI once an operation succeeds.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum After {
    #[default]
    Nothing,
    /// Stop amending, and empty the message box if it still holds this
    /// message, which was committed. If the user typed in it while the
    /// commit ran, it keeps what's there.
    ClearMessage(String),
    OpenPlannerDone,
    /// Stop splitting the commit, which the operation split.
    EndSplit,
    /// Give each file the fold it had in its section, in each section of
    /// `to`, and unfold it where it was. This is for files that were
    /// staged or unstaged as a whole. A file that gets unstaged may end up
    /// unstaged or untracked, so it gets its fold in both. The next load of
    /// the working directory drops the folds of files that aren't in their
    /// section.
    MoveFolds {
        files: Vec<(doc::Section, BString)>,
        to: Vec<doc::Section>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Sidebar,
    History,
    Detail,
    Message,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Ok,
    Warn,
    Error,
}

pub struct Busy {
    pub label: String,
    pub progress: String,
    pub since: Instant,
}

/// The loaded history.
/// Each entry in the history takes this many rows on screen. The first
/// row has the summary and the second has the author and the date.
pub const HISTORY_ROW_HEIGHT: u16 = 2;

/// How long the detail pane keeps showing its old contents unchanged while
/// new ones load. Most commits load faster than this, and then the pane
/// goes straight from one to the other. After this, the old contents fade.
pub const DETAIL_GRACE: Duration = Duration::from_millis(150);

#[derive(Default)]
pub struct History {
    pub commits: Vec<CommitInfo>,
    pub rows: Vec<GraphRow>,
    pub index: HashMap<ObjectId, usize>,
    /// Numbers the walks. The running walk holds a clone and stops once a
    /// newer walk starts.
    pub generation: Generation,
    pub loading: bool,
    /// Where HEAD was when the walk started. The graph is laid out around
    /// it.
    pub head: Option<ObjectId>,
    pub tips: Vec<ObjectId>,
    /// The stashes the walk started from, apart from `tips`.
    pub stashes: Vec<ObjectId>,
    /// We keep the selected commit rather than its row, because a reload
    /// can move rows around. Row 0 is the working directory, and row
    /// `i + 1` is `commits[i]`.
    pub selected: Selected,
    /// The row the selection was last seen in. While the selected commit
    /// isn't loaded, moving with the keys starts from here. If the commit
    /// is gone after a reload, the row stays selected instead.
    pub last_row: usize,
    /// Where a range of commits started, while one is being selected
    /// with `v`, Shift or the mouse. The range runs from here to the
    /// selected row, and follows it as it moves.
    pub anchor: Option<ObjectId>,
    /// Commits selected one at a time, with Space or Ctrl and the mouse,
    /// and the commits of ranges that were kept. The selection of
    /// commits is these and the range together.
    pub picked: HashSet<ObjectId>,
    /// How far the list is scrolled, in screen rows rather than entries.
    /// The top entry can be cut off.
    pub scroll: usize,
    /// The new walk replaces the list once it has enough commits to fill
    /// the pane where it is scrolled to. The old list stays on screen until
    /// then.
    pub replace_on_next: bool,
    /// What the new walk has sent so far, while that isn't enough to
    /// replace the list.
    held: Option<log::Batch>,
    /// Why the last walk failed, if it did. While another walk runs, this
    /// stays until that one replaces the list.
    pub error: Option<String>,
    /// Whether the running walk tries a failed one again, with the same
    /// tips.
    retrying: bool,
    /// Whether a refresh came while the running walk was already under way.
    /// If that walk fails, it may have read git's files before the refresh,
    /// so another one tries again right away.
    try_again: bool,
    /// The last answer of `is_descendant`, because the actions ask it
    /// for every frame. It is cleared whenever the list changes.
    descendant_memo: std::cell::Cell<Option<(ObjectId, ObjectId, bool)>>,
}

impl History {
    /// Whether `ancestor` is reachable from `descendant` (and isn't the
    /// same commit), going only through the commits in the list. It says
    /// no when it can't tell, such as while the walk hasn't reached them.
    pub fn is_descendant(&self, descendant: ObjectId, ancestor: ObjectId) -> bool {
        if let Some((d, a, yes)) = self.descendant_memo.get()
            && (d, a) == (descendant, ancestor)
        {
            return yes;
        }
        let yes = self.find_descendant(descendant, ancestor);
        self.descendant_memo.set(Some((descendant, ancestor, yes)));
        yes
    }

    fn find_descendant(&self, descendant: ObjectId, ancestor: ObjectId) -> bool {
        let (Some(&start), Some(&end)) = (self.index.get(&descendant), self.index.get(&ancestor))
        else {
            return false;
        };
        // The list is in topological order, so every descendant of
        // `ancestor` comes before it. Commits after it can't lead to it.
        let mut seen = HashSet::from([start]);
        let mut todo = vec![start];
        while let Some(i) = todo.pop() {
            let Some(c) = self.commits.get(i) else {
                continue;
            };
            for p in &c.parents {
                match self.index.get(p) {
                    Some(&j) if j == end => return true,
                    Some(&j) if j < end && seen.insert(j) => todo.push(j),
                    _ => {}
                }
            }
        }
        false
    }

    /// The number of rows, counting the working directory row.
    pub fn row_count(&self) -> usize {
        self.commits.len() + 1
    }

    /// The row of the selection, or `None` while the selected commit isn't
    /// in the list, for example while a reload hasn't reached it yet.
    pub fn selected_row(&self) -> Option<usize> {
        match self.selected {
            Selected::Workdir => Some(0),
            Selected::Commit(id) => self.index.get(&id).map(|i| i + 1),
        }
    }

    /// The row of the selection, or the row it was last in.
    pub fn current_row(&self) -> usize {
        self.selected_row().unwrap_or(self.last_row)
    }

    /// The first and last row of the range that runs from the anchor, if
    /// there is one. The working directory row is never part of it.
    pub fn range_rows(&self) -> Option<(usize, usize)> {
        let a = self.index.get(&self.anchor?)? + 1;
        let c = self.current_row();
        Some((a.min(c).max(1), a.max(c)))
    }

    /// Whether some commits are selected, or a range has started. The
    /// selected commits may not be loaded yet.
    pub fn marking(&self) -> bool {
        self.anchor.is_some() || !self.picked.is_empty()
    }

    /// Whether the commit in `row` is selected.
    pub fn is_marked(&self, row: usize) -> bool {
        if self
            .range_rows()
            .is_some_and(|(lo, hi)| (lo..=hi).contains(&row))
        {
            return true;
        }
        let c = row.checked_sub(1).and_then(|i| self.commits.get(i));
        c.is_some_and(|c| self.picked.contains(&c.id))
    }

    /// The rows of the selected commits that are loaded, from the top.
    pub fn marked_rows(&self) -> Vec<usize> {
        let mut rows: Vec<usize> = self
            .picked
            .iter()
            .filter_map(|id| self.index.get(id).map(|i| i + 1))
            .collect();
        if let Some((lo, hi)) = self.range_rows() {
            rows.extend(lo..=hi);
        }
        rows.sort_unstable();
        rows.dedup();
        rows
    }

    /// The first and last row of the selected commits that are loaded.
    pub fn marked_ends(&self) -> Option<(usize, usize)> {
        let picked = self.picked.iter().filter_map(|id| self.index.get(id));
        let mut ends = picked.fold(None, |ends: Option<(usize, usize)>, &i| {
            let r = i + 1;
            Some(ends.map_or((r, r), |(lo, hi)| (lo.min(r), hi.max(r))))
        });
        if let Some((a, b)) = self.range_rows() {
            ends = Some(ends.map_or((a, b), |(lo, hi)| (lo.min(a), hi.max(b))));
        }
        ends
    }

    /// The newest and the oldest of the selected commits, older first, if
    /// they differ. Only the row lower down in the list counts as older.
    /// The commits may be on different branches.
    pub fn compared(&self) -> Option<(ObjectId, ObjectId)> {
        let (lo, hi) = self.marked_ends()?;
        let (newer, older) = (self.commits.get(lo - 1)?, self.commits.get(hi - 1)?);
        (lo != hi).then_some((older.id, newer.id))
    }

    /// The selected commits that are loaded, newest first, if there are
    /// any.
    pub fn marked(&self) -> Option<Vec<ObjectId>> {
        let ids: Vec<ObjectId> = self
            .marked_rows()
            .into_iter()
            .filter_map(|r| self.commits.get(r - 1).map(|c| c.id))
            .collect();
        (!ids.is_empty()).then_some(ids)
    }

    pub fn selected_commit(&self) -> Option<&CommitInfo> {
        match self.selected {
            Selected::Workdir => None,
            Selected::Commit(id) => self.index.get(&id).and_then(|&i| self.commits.get(i)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Selected {
    #[default]
    Workdir,
    Commit(ObjectId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Splitter {
    Sidebar,
    History,
}

#[derive(Debug, Clone)]
pub enum Drag {
    Splitter(Splitter),
    DiffSelect,
    Planner(usize),
    /// An edge of the hunk that the pane shows with git's hunk `hunk` of
    /// the file at `path` in it, with the row the mouse was on last.
    HunkEdge {
        sec: doc::Section,
        path: BString,
        hunk: usize,
        top: bool,
        y: u16,
    },
}

/// Screen areas from the last frame, for mouse handling.
#[derive(Debug, Clone, Copy, Default)]
pub struct Areas {
    /// The insides of the panes. Each pane has a border around it, and
    /// the `_frame` areas include that border. While a pane is zoomed, the
    /// frames of the hidden panes are empty, but their insides are as large
    /// as if they were the zoomed one, so that scrolling a hidden pane
    /// leaves it right for when it shows.
    pub sidebar: Rect,
    pub history: Rect,
    pub detail: Rect,
    pub sidebar_frame: Rect,
    pub history_frame: Rect,
    pub detail_frame: Rect,
    pub planner_frame: Rect,
    pub doc: Rect,
    pub message: Rect,
    pub input: Rect,
    pub planner: Rect,
    /// The part of the planner that its list of commits scrolls in.
    pub planner_rows: Rect,
    pub body: Rect,
    /// Whether the window is too narrow for the history and the detail
    /// pane side by side. They have the same place then, and `App::hidden`
    /// says which one shows.
    pub narrow: bool,
}

pub struct App {
    pub repo: Arc<Repo>,
    /// What terdiff compares, when the App runs as terdiff rather than as
    /// tergi. The detail pane then fills the window and shows only that
    /// (`Source::Paths`), and the App leaves the repository alone.
    /// `design/terdiff.md` explains it.
    pub terdiff: Option<Terdiff>,
    pub tx: UnboundedSender<AppEvent>,
    rx: UnboundedReceiver<AppEvent>,
    /// The runtime that background tasks run on.
    rt: Handle,
    /// Every background task. Dropping the App aborts them, and a task that
    /// panics makes `next` and `try_recv` panic too.
    tasks: JoinSet<()>,
    pub cfg: Config,
    /// Where the config file is. Without one, settings aren't saved or
    /// watched.
    pub config_path: Option<PathBuf>,
    config_watcher: Option<notify::RecommendedWatcher>,
    /// The running executable, for noticing when it's updated. `start`
    /// takes it. Without it, updates go unnoticed.
    pub running: Option<Running>,
    /// Whether the executable was updated since it was started, which the
    /// top bar warns about.
    pub updated: bool,
    pub theme: Theme,
    /// The colors the terminal reported, for the terminal theme.
    pub terminal_colors: Option<TerminalColors>,
    pub quit: bool,

    pub refs: Refs,
    pub labels: HashMap<ObjectId, Vec<Label>>,
    refs_load: Reload,
    /// The branches and stashes hidden from the history. These stay here
    /// when the branch or stash is gone, so that it stays hidden if it
    /// comes back, for example after a fetch.
    pub hidden: Hidden,
    /// Where the hidden branches and stashes and the folds are saved.
    /// Without it, they aren't.
    pub store: Option<Store>,
    /// Sends changes to the hidden branches and stashes and the folds to
    /// the task that saves them.
    save_tx: Option<UnboundedSender<state::Change>>,
    /// Closes once that task has saved everything it was sent.
    saved: Option<tokio::sync::oneshot::Receiver<()>>,
    /// What the fetch dialog starts with: what it last fetched with.
    pub fetch: state::FetchChoices,

    pub history: History,

    pub workdir: Option<Workdir>,
    workdir_load: Reload,
    /// How many operations have finished. A working directory load that
    /// started before the last one finished may show files where they
    /// were before it, so it doesn't drop folds.
    ops_done: u64,
    /// `ops_done` when the running working directory load started, or
    /// `None` if an operation was running then.
    workdir_load_ops: Option<u64>,

    pub repo_state: RepoState,
    pub focus: Focus,
    pub sidebar: SidebarState,
    pub detail: Detail,
    detail_tx: tokio::sync::watch::Sender<Option<DetailRequest>>,
    /// The folded files of each commit whose folds changed in this run,
    /// by `Source::fold_key`. When the user comes back to such a commit,
    /// these win over what the store reads, because the store may not
    /// have saved them yet.
    commit_folds: HashMap<Vec<u8>, HashSet<BString>>,
    pub highlighter: Highlighter,

    pub overlays: Vec<cmd::Overlay>,
    pub planner: Option<Planner>,
    /// A reword or squash message being edited in the detail pane.
    pub edit: Option<cmd::MessageEdit>,
    /// What the user wrote for the operation that is running.
    draft: Option<cmd::Draft>,
    /// The plan of a rebase that failed, while it can't open again yet.
    failed_plan: Option<Planner>,
    pub message: TextArea,
    /// What vim's `p` puts in any of the text boxes.
    pub register: Register,
    pub amend: bool,
    /// The message the box had before amend filled in HEAD's message.
    message_before_amend: Option<String>,
    /// The commit whose contents are being edited, which the next commit
    /// replaces.
    pub editing: Option<rebase::Editing>,
    /// The commit being split, and the changes picked for the new commit.
    /// While this is set, only the detail pane takes input.
    pub split: Option<split::Split>,

    pub split_diff: bool,
    /// Whether the user has shown or hidden the sidebar. `None` means it
    /// depends on the terminal width.
    pub sidebar_visible: Option<bool>,
    /// Whether the focused pane fills the window, with the others hidden.
    /// It stays set when the focus moves, and the pane that gets the focus
    /// then takes the window over.
    pub zoomed: bool,
    pub sidebar_width: u16,
    pub history_frac: f32,

    pub busy: Option<Busy>,
    /// How the last operation ended, while the terminal's tab should still
    /// say so: until the user next does something in tergi. Only failures
    /// and operations that took a while are kept (see `tab.rs`).
    pub finished: Option<tab::Finished>,
    pub status: Option<(String, Level, Instant)>,
    pub animating: Arc<AtomicBool>,

    pub areas: Areas,
    pub hits: Vec<(Rect, input::Target)>,
    /// When the detail pane started waiting for its contents to load, if
    /// it is waiting.
    pub detail_wait: Option<Instant>,
    /// The detail pane as it was last drawn with its contents loaded.
    /// Drawing shows it again while the pane waits.
    pub detail_picture: Option<Buffer>,
    pub mouse: (u16, u16),
    /// Whether the input event being handled came from the mouse. Menus
    /// that the keyboard opens go in the middle of the screen instead of
    /// next to the pointer.
    pub by_mouse: bool,
    pub drag: Option<Drag>,
    last_click: Option<(Instant, u16, u16)>,
    wheel: Wheel,
    /// Scrolls the detail pane while a drag over its lines is held past
    /// an edge.
    edge: EdgeScroll,
    pub size: (u16, u16),

    /// Something the event loop has to do outside of `handle`, such as
    /// running an editor in the terminal.
    pub suspend: Option<Suspend>,
    /// Text for the event loop to copy to the clipboard. `handle` never
    /// writes to the terminal itself, so the tests can run any command.
    pub clipboard: Option<String>,
    watcher: Option<watch::Handle>,
    pub watch_degraded: bool,
    last_poll: Instant,
}

pub enum Suspend {
    /// Stop the process, as for Ctrl+Z in a shell.
    Stop,
    Edit(PathBuf),
}

/// Keeps a background load, such as reading the refs, to one copy at a
/// time. A request that comes in while the load runs makes it run once more
/// afterwards. Running two copies at once could deliver their results out
/// of order. Cancelling the running copy instead could mean that, while
/// files keep changing, a load never gets to finish.
#[derive(Debug, Default)]
struct Reload {
    running: bool,
    again: bool,
}

impl Reload {
    /// Ask for a load. Returns true if the caller should start one now.
    fn request(&mut self) -> bool {
        if self.running {
            self.again = true;
            false
        } else {
            self.running = true;
            true
        }
    }

    /// The running load finished. Returns true if the caller should start
    /// another one.
    fn finish(&mut self) -> bool {
        if std::mem::take(&mut self.again) {
            true
        } else {
            self.running = false;
            false
        }
    }
}

#[derive(Default)]
pub struct SidebarState {
    pub rows: Vec<cmd::SideRow>,
    pub selected: usize,
    pub scroll: usize,
    pub collapsed: HashSet<cmd::SideKey>,
}

/// What the App compares when it runs as terdiff (`crate::terdiff`).
pub struct Terdiff {
    pub paths: Arc<terdiff::Paths>,
    /// Whether the pane shows large diffs in full, which it does once the
    /// user asks for one of them.
    pub full: bool,
    /// Keeps loads of the comparison to one at a time, as `refs_load`
    /// does the refs. The detail worker would drop a load for a newer
    /// one, so while the files kept changing, none might finish.
    load: Reload,
}

impl Terdiff {
    pub fn new(paths: terdiff::Paths) -> Terdiff {
        Terdiff {
            paths: Arc::new(paths),
            full: false,
            load: Reload::default(),
        }
    }
}

/// The longest message in the status bar, in bytes.
const MAX_STATUS: usize = 1000;

const REFRESH_REFS: u8 = 1;
const REFRESH_WORKDIR: u8 = 2;
pub const REFRESH_ALL: u8 = REFRESH_REFS | REFRESH_WORKDIR;

impl App {
    /// Must be called from inside a Tokio runtime, which is where the App's
    /// background tasks will run.
    pub fn new(repo: Repo, cfg: Config, config_error: Option<String>) -> App {
        let rt = Handle::current();
        let mut tasks = JoinSet::new();
        let (tx, rx) = unbounded_channel();
        // The config checked the name when it loaded.
        let theme = Theme::named(&cfg.theme).unwrap_or_default();
        let detail = Detail::default();
        let tx2 = tx.clone();
        let (highlighter, highlight) = Highlighter::new(detail.generation.clone(), move |k, h| {
            let _ = tx2.send(AppEvent::Highlight(k, h));
        });
        tasks.spawn_on(highlight, &rt);
        let repo = Arc::new(repo);
        let (detail_tx, detail_rx) = tokio::sync::watch::channel(None);
        tasks.spawn_on(detail_worker(repo.clone(), detail_rx, tx.clone()), &rt);
        let mut message = TextArea::new(true);
        message.placeholder = "Commit message (Ctrl+Enter to commit)".into();
        message.text_width = cfg.message_width();
        let mut collapsed = HashSet::new();
        collapsed.insert(cmd::SideKey::Header("tags".into()));
        let mut app = App {
            repo,
            terdiff: None,
            tx,
            rx,
            rt,
            tasks,
            cfg,
            config_path: None,
            config_watcher: None,
            running: None,
            updated: false,
            theme,
            terminal_colors: None,
            quit: false,
            refs: Refs::default(),
            labels: HashMap::new(),
            refs_load: Reload::default(),
            hidden: Hidden::default(),
            store: None,
            fetch: state::FetchChoices::default(),
            save_tx: None,
            saved: None,
            history: History::default(),
            workdir: None,
            workdir_load: Reload::default(),
            ops_done: 0,
            workdir_load_ops: None,
            repo_state: RepoState::Clean,
            focus: Focus::History,
            sidebar: SidebarState {
                collapsed,
                ..Default::default()
            },
            detail,
            detail_tx,
            commit_folds: HashMap::new(),
            highlighter,
            overlays: Vec::new(),
            draft: None,
            failed_plan: None,
            planner: None,
            edit: None,
            message,
            register: Register::default(),
            amend: false,
            message_before_amend: None,
            editing: None,
            split: None,
            split_diff: false,
            sidebar_visible: None,
            zoomed: false,
            sidebar_width: 28,
            history_frac: 0.45,
            busy: None,
            finished: None,
            status: None,
            animating: Arc::new(AtomicBool::new(false)),
            areas: Areas::default(),
            hits: Vec::new(),
            detail_wait: None,
            detail_picture: None,
            mouse: (0, 0),
            by_mouse: false,
            drag: None,
            last_click: None,
            wheel: Wheel::default(),
            edge: EdgeScroll::default(),
            size: (80, 24),
            suspend: None,
            clipboard: None,
            watcher: None,
            watch_degraded: false,
            last_poll: Instant::now(),
        };
        if let Some(e) = config_error {
            app.set_status(format!("Config error: {e}"), Level::Error);
        }
        app
    }

    pub fn start(&mut self) {
        if self.terdiff.is_some() {
            return self.start_terdiff();
        }
        let tx = self.tx.clone();
        match watch::start(
            &self.repo.workdir,
            &self.repo.git_dir,
            &self.repo.common_dir,
            move |e| {
                let _ = tx.send(AppEvent::Watch(e));
            },
        ) {
            Ok((h, run)) => {
                self.watcher = Some(h);
                self.spawn(run);
            }
            Err(e) => {
                self.watch_degraded = true;
                self.set_status(format!("File watching is off: {e:#}"), Level::Warn);
            }
        }
        self.spawn_ticker();
        self.watch_config();
        if let Some(running) = self.running.take() {
            let tx = self.tx.clone();
            self.spawn(running.watch(move |updated| {
                let _ = tx.send(AppEvent::Updated(updated));
            }));
        }
        self.open_store();
        self.read_repo_state();
        self.refresh(REFRESH_ALL);
        self.select_history(0);
    }

    /// Start comparing what terdiff compares, and watching it for
    /// changes, which go through `refresh` as the repository's do.
    fn start_terdiff(&mut self) {
        let Some(t) = &self.terdiff else { return };
        let tx = self.tx.clone();
        let watching = terdiff::watch::watch(&t.paths, move || {
            let _ = tx.send(AppEvent::Watch(watch::Event::Changed(watch::WORKTREE)));
        });
        match watching {
            Ok(run) => self.spawn(run),
            Err(e) => {
                self.watch_degraded = true;
                self.set_status(format!("File watching is off: {e:#}"), Level::Warn);
            }
        }
        self.focus = Focus::Detail;
        self.spawn_ticker();
        self.watch_config();
        self.detail.set_source(doc::Source::Paths);
        self.refresh(REFRESH_ALL);
        self.rebuild_doc();
    }

    fn spawn_ticker(&mut self) {
        let tx = self.tx.clone();
        let animating = self.animating.clone();
        self.spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(120)).await;
                let anim = animating.load(Ordering::Relaxed);
                if anim && tx.send(AppEvent::Tick).is_err() {
                    break;
                }
                if !anim {
                    // Still tick now and then so status messages expire
                    // and polling can happen.
                    tokio::time::sleep(Duration::from_millis(880)).await;
                    if tx.send(AppEvent::Tick).is_err() {
                        break;
                    }
                }
            }
        });
    }

    /// Start watching the config file, unless we already are. Its folder
    /// has to exist, so this is tried again after saving creates it.
    fn watch_config(&mut self) {
        let Some(path) = &self.config_path else {
            return;
        };
        if self.config_watcher.is_some() || !path.parent().is_some_and(std::path::Path::is_dir) {
            return;
        }
        let tx = self.tx.clone();
        match crate::config::watch(path, move |c| {
            let _ = tx.send(AppEvent::ConfigChanged(c));
        }) {
            Ok((w, run)) => {
                self.config_watcher = Some(w);
                self.spawn(run);
            }
            Err(e) => self.set_status(
                format!("Changes to the config file won't be picked up: {e:#}"),
                Level::Warn,
            ),
        }
    }

    /// Read the hidden branches and stashes, the folds in the working
    /// directory and the fetch settings, and start the task that saves
    /// changes to them. The first
    /// history walk needs to know what to leave out, so this reads them
    /// right away rather than in the background. The database is small and
    /// the read is quick.
    fn open_store(&mut self) {
        let Some(store) = self.store.clone() else {
            return;
        };
        match store.hidden() {
            Ok(h) => self.hidden.refs = h,
            Err(e) => self.set_status(
                format!("Couldn't read the hidden branches: {e:#}"),
                Level::Warn,
            ),
        }
        match store.hidden_stashes() {
            Ok(h) => self.hidden.stashes = h,
            Err(e) => self.set_status(
                format!("Couldn't read the hidden stashes: {e:#}"),
                Level::Warn,
            ),
        }
        let names: Vec<&'static str> = doc::Section::WORKDIR
            .iter()
            .filter_map(|s| s.store_name())
            .collect();
        match store.workdir_folds(&names) {
            Ok(folds) => {
                for (name, path) in folds {
                    if let Some(sec) = doc::Section::from_store_name(name) {
                        self.detail.collapsed.insert((sec, path));
                    }
                }
            }
            Err(e) => self.set_status(
                format!("Couldn't read the folded files: {e:#}"),
                Level::Warn,
            ),
        }
        match store.fetch_choices() {
            Ok(c) => self.fetch = c,
            Err(e) => self.set_status(
                format!("Couldn't read the last fetch settings: {e:#}"),
                Level::Warn,
            ),
        }
        let (tx, mut rx) = unbounded_channel();
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        let events = self.tx.clone();
        self.spawn(async move {
            while let Some(first) = rx.recv().await {
                // Save everything that is waiting in one transaction.
                let mut changes = vec![first];
                while let Ok(c) = rx.try_recv() {
                    changes.push(c);
                }
                let store = store.clone();
                let r = crate::util::blocking(move || store.apply(&changes)).await;
                if let Err(e) = r {
                    let _ = events.send(AppEvent::SaveFailed(format!("{e:#}")));
                }
            }
            let _ = done_tx.send(());
        });
        self.save_tx = Some(tx);
        self.saved = Some(done_rx);
    }

    /// Wait until the hidden branches and stashes and the folds are saved, but not for
    /// long. The event loop calls this before it exits, since a change made
    /// just before quitting could still be on its way.
    pub async fn finish_saving(&mut self) {
        self.save_tx = None;
        if let Some(done) = self.saved.take() {
            let _ = tokio::time::timeout(Duration::from_secs(3), done).await;
        }
    }

    /// Hide a branch from the history, or show it again. `name` is its full
    /// name, such as `refs/heads/main`.
    pub fn set_hidden(&mut self, name: BString, hide: bool) {
        let changed = if hide {
            self.hidden.refs.insert(name.clone())
        } else {
            self.hidden.refs.remove(&name)
        };
        if !changed {
            return;
        }
        self.save(if hide {
            state::Change::Hide(name)
        } else {
            state::Change::Show(name)
        });
        self.update_tips();
    }

    /// Hide the stash with this commit id from the history, or show it
    /// again.
    pub fn set_stash_hidden(&mut self, id: ObjectId, hide: bool) {
        let changed = if hide {
            self.hidden.stashes.insert(id)
        } else {
            self.hidden.stashes.remove(&id)
        };
        if !changed {
            return;
        }
        self.save(if hide {
            state::Change::HideStash(id)
        } else {
            state::Change::ShowStash(id)
        });
        self.update_tips();
    }

    pub fn show_all_hidden(&mut self) {
        if self.hidden.is_empty() {
            return;
        }
        self.hidden = Hidden::default();
        self.save(state::Change::ShowAll);
        self.update_tips();
    }

    /// Remember what the fetch dialog fetched with, so that it starts with
    /// the same choices next time.
    pub fn set_fetch_choices(&mut self, choices: state::FetchChoices) {
        if choices == self.fetch {
            return;
        }
        self.fetch = choices.clone();
        self.save(state::Change::Fetch(choices));
    }

    fn save(&mut self, change: state::Change) {
        if let Some(tx) = &self.save_tx {
            let _ = tx.send(change);
        }
    }

    /// Fold or unfold files in the detail pane, and save the change. Each
    /// item is a section, a path, and whether to fold the file. Returns
    /// whether any file changed.
    pub fn set_folded(
        &mut self,
        files: impl IntoIterator<Item = (doc::Section, BString, bool)>,
    ) -> bool {
        let mut any = false;
        let mut commit_changed = false;
        for (sec, path, fold) in files {
            let key = (sec, path);
            let changed = if fold {
                self.detail.collapsed.insert(key.clone())
            } else {
                self.detail.collapsed.remove(&key)
            };
            if !changed {
                continue;
            }
            any = true;
            let (sec, path) = key;
            match sec.store_name() {
                Some(name) if fold => self.save(state::Change::Fold(name, path)),
                Some(name) => self.save(state::Change::Unfold(name, path)),
                None => commit_changed = true,
            }
        }
        if commit_changed {
            self.save_commit_folds();
        }
        any
    }

    /// Save the folds of the commit the pane shows. A commit whose folds
    /// are the ones it starts with is left out of the store, so that it
    /// doesn't keep growing with every commit the user looks at.
    fn save_commit_folds(&mut self) {
        let (Some(key), Some(c)) = (self.detail.source.fold_key(), &self.detail.commit) else {
            return;
        };
        let folded: HashSet<BString> = self
            .detail
            .collapsed
            .iter()
            .filter(|(sec, _)| *sec == doc::Section::Commit)
            .map(|(_, path)| path.clone())
            .collect();
        let paths = (folded != doc::default_folds(&c.files)).then(|| {
            let mut paths: Vec<BString> = folded.iter().cloned().collect();
            paths.sort_unstable();
            paths
        });
        self.save(state::Change::CommitFolds(key.clone(), paths));
        self.commit_folds.insert(key, folded);
    }

    /// Unfold the files that are no longer in their section of the working
    /// directory, so that the change that replaces them, if any, starts out
    /// unfolded, and the store doesn't keep growing.
    fn drop_stale_folds(&mut self) {
        let Some(w) = &self.workdir else {
            return;
        };
        let present: HashSet<(doc::Section, &BStr)> = doc::Section::WORKDIR
            .into_iter()
            .flat_map(|sec| {
                doc::section_files(Some(w), None, sec)
                    .iter()
                    .map(move |f| (sec, f.path()))
            })
            .collect();
        let gone: Vec<_> = self
            .detail
            .collapsed
            .iter()
            .filter(|(sec, path)| {
                *sec != doc::Section::Commit && !present.contains(&(*sec, path.as_ref()))
            })
            .map(|(sec, path)| (*sec, path.clone(), false))
            .collect();
        self.set_folded(gone);
    }

    /// Run `fut` in the background, as one of the App's tasks.
    fn spawn(&mut self, fut: impl Future<Output = ()> + Send + 'static) {
        self.spawn_boxed(Box::pin(fut));
    }

    /// The futures are boxed because Tokio's code for running a task is
    /// compiled again for every type of future, which adds up with this
    /// many of them.
    fn spawn_boxed(&mut self, fut: Pin<Box<dyn Future<Output = ()> + Send>>) {
        self.tasks.spawn_on(fut, &self.rt);
    }

    /// Wait for the next event. If a background task panicked, this panics
    /// with the same payload.
    pub async fn next(&mut self) -> Option<AppEvent> {
        loop {
            tokio::select! {
                ev = self.rx.recv() => return ev,
                Some(done) = self.tasks.join_next() => check_task(done),
            }
        }
    }

    /// Take the next event if there is one. If a background task panicked,
    /// this panics with the same payload.
    pub fn try_recv(&mut self) -> Option<AppEvent> {
        while let Some(done) = self.tasks.try_join_next() {
            check_task(done);
        }
        self.rx.try_recv().ok()
    }

    /// Show `msg` in the status bar, on one line, though git's errors can
    /// have several.
    pub fn set_status(&mut self, msg: impl AsRef<str>, level: Level) {
        let msg = crate::util::one_line(msg.as_ref(), MAX_STATUS);
        self.status = Some((msg, level, Instant::now()));
    }

    pub fn show_error(&mut self, title: &str, err: &anyhow::Error) {
        self.overlays.push(cmd::Overlay::Message {
            title: title.to_string(),
            body: Prose::from_error(err),
            scroll: 0,
            error: true,
        });
    }

    /// Whether nothing is running in the background that will change what
    /// the app shows: no operation, no load of the refs or the working
    /// directory, no history walk and no commit load. The file watcher may
    /// still report a change later.
    pub fn idle(&self) -> bool {
        self.busy.is_none()
            && !self.refs_load.running
            && !self.workdir_load.running
            && !self.history.loading
            && !self.detail.loading
    }

    /// Whether the detail pane is waiting for what it should show.
    pub fn detail_waiting(&self) -> bool {
        match self.detail.source {
            doc::Source::None => false,
            doc::Source::Workdir => self.workdir.is_none(),
            _ => self.detail.loading && self.detail.commit.is_none(),
        }
    }

    /// Note when the detail pane starts or stops waiting. Drawing calls
    /// this. When the wait starts, a tick is sent once `DETAIL_GRACE` has
    /// passed, so the screen changes then even if nothing else happens.
    pub fn update_detail_wait(&mut self) {
        if !self.detail_waiting() {
            self.detail_wait = None;
        } else if self.detail_wait.is_none() {
            self.detail_wait = Some(Instant::now());
            let tx = self.tx.clone();
            self.spawn(async move {
                tokio::time::sleep(DETAIL_GRACE).await;
                let _ = tx.send(AppEvent::Tick);
            });
        }
    }

    fn update_animating(&self) {
        let anim = self.busy.is_some() || self.history.loading || self.detail.loading;
        self.animating.store(anim, Ordering::Relaxed);
    }

    // ----- Refreshing -----

    pub fn refresh(&mut self, what: u8) {
        // terdiff has only its comparison to load again.
        if let Some(t) = &mut self.terdiff {
            if t.load.request() {
                self.request_commit();
            }
            return;
        }
        // The git processes that load commits read the config, the
        // mailmap and the replace refs when they started, and any of those
        // may have changed since.
        self.repo.git.stop_processes();
        if what & REFRESH_REFS != 0 && self.refs_load.request() {
            self.load_refs();
        }
        if what & REFRESH_WORKDIR != 0 && self.workdir_load.request() {
            self.load_workdir();
        }
        self.read_repo_state();
    }

    fn load_refs(&mut self) {
        let repo = self.repo.clone();
        let tx = self.tx.clone();
        self.spawn(async move {
            let r = Refs::load(&repo.git).await;
            let _ = tx.send(AppEvent::Refs(r));
        });
    }

    fn load_workdir(&mut self) {
        self.workdir_load_ops = self.busy.is_none().then_some(self.ops_done);
        let repo = self.repo.clone();
        let tx = self.tx.clone();
        let ctx = self.cfg.context_lines;
        let updates = self.watcher.as_ref().map(watch::Handle::updates);
        self.spawn(async move {
            let r = Workdir::load(&repo.git, ctx, DEFAULT_LINE_LIMIT).await;
            if let (Ok(w), Some(updates)) = (&r, updates) {
                updates.send(&w.status);
            }
            let _ = tx.send(AppEvent::Workdir(Box::new(r)));
        });
    }

    fn start_history_walk(&mut self, tips: Vec<ObjectId>, stashes: Vec<ObjectId>) {
        let generation = self.history.generation.next();
        self.history.loading = true;
        self.history.replace_on_next = true;
        self.history.held = None;
        self.history.try_again = false;
        let head = self.refs.head;
        self.history.head = head;
        self.history.tips = tips.clone();
        self.history.stashes = stashes.clone();
        let repo = self.repo.clone();
        let tx = self.tx.clone();
        let walks = self.history.generation.clone();
        self.spawn(async move {
            let r = log::walk(&repo.git, head, &tips, &stashes, generation, &walks, |b| {
                let _ = tx.send(AppEvent::History(b));
            })
            .await;
            if let Err(e) = r {
                let _ = tx.send(AppEvent::HistoryError(generation, format!("{e:#}")));
            }
        });
    }

    // ----- Event handling -----

    /// Handle one event. This never waits for git or anything else slow.
    /// Work like that goes to a background task, which sends its result
    /// back as another event.
    pub fn handle(&mut self, ev: AppEvent) {
        match ev {
            AppEvent::Input(e) => self.handle_input(e),
            AppEvent::ReadDone(apply) => apply(self),
            AppEvent::SaveFailed(e) => {
                self.set_status(
                    format!("Couldn't save the hidden branches and stashes or folds: {e}"),
                    Level::Error,
                );
            }
            AppEvent::History(batch) => self.on_history(batch),
            AppEvent::HistoryError(generation, e) => {
                if self.history.generation.is_current(generation) {
                    self.history.loading = false;
                    self.history.error = Some(e);
                    if self.history.try_again {
                        self.update_tips();
                    }
                }
            }
            AppEvent::Refs(r) => {
                match r {
                    Ok(refs) => self.on_refs(refs),
                    Err(e) => self.set_status(format!("Reading refs failed: {e:#}"), Level::Error),
                }
                if self.refs_load.finish() {
                    self.load_refs();
                }
            }
            AppEvent::Workdir(r) => {
                match *r {
                    Ok(w) => self.on_workdir(w),
                    Err(e) => {
                        self.set_status(format!("Reading status failed: {e:#}"), Level::Error);
                    }
                }
                if self.workdir_load.finish() {
                    self.load_workdir();
                }
            }
            AppEvent::Commit(loaded) => {
                let LoadedCommit {
                    request,
                    source,
                    commit,
                    folded,
                } = *loaded;
                // terdiff loads its comparison again whenever the files
                // change, and the folds stay as the user left them.
                let reload = source == doc::Source::Paths && self.detail.commit.is_some();
                if request == self.detail.request && self.detail.source == source {
                    self.detail.loading = false;
                    match commit {
                        Ok(c) if reload => {
                            self.detail.set_commit(Arc::new(c));
                            self.rebuild_doc();
                        }
                        Ok(c) => {
                            let stored = folded.unwrap_or_else(|e| {
                                self.set_status(
                                    format!("Couldn't read the folded files: {e}"),
                                    Level::Warn,
                                );
                                None
                            });
                            let folded = source
                                .fold_key()
                                .and_then(|k| self.commit_folds.get(&k).cloned())
                                .or(stored)
                                .unwrap_or_else(|| doc::default_folds(&c.files));
                            self.detail.set_commit(Arc::new(c));
                            self.detail.set_commit_folds(folded);
                            self.rebuild_doc();
                            // Nothing in the commit's header can be picked,
                            // so a split starts at the first file.
                            if matches!(source, doc::Source::Split(_))
                                && let Some(Row::Meta(_)) = self.detail.rows.get(self.detail.cursor)
                                && let Some(i) = self
                                    .detail
                                    .rows
                                    .iter()
                                    .position(|r| matches!(r, Row::File { .. }))
                            {
                                self.detail.cursor = i;
                            }
                        }
                        // A comparison that loaded before stays as it was.
                        Err(e) if reload => {
                            self.set_status(format!("Comparing failed: {e:#}"), Level::Error);
                        }
                        Err(e) => {
                            self.detail.commit = None;
                            // Replace the "Loading…" row.
                            self.rebuild_doc();
                            let what = if source == doc::Source::Paths {
                                "Comparing"
                            } else {
                                "Loading commit"
                            };
                            self.set_status(format!("{what} failed: {e:#}"), Level::Error);
                        }
                    }
                }
                if source == doc::Source::Paths
                    && let Some(t) = &mut self.terdiff
                    && t.load.finish()
                {
                    self.request_commit();
                }
            }
            AppEvent::Highlight(key, hl) => {
                if self.detail.generation.is_current(key.generation) {
                    self.detail
                        .highlights
                        .insert((key.section, key.file), Arc::new(hl));
                }
            }
            AppEvent::OpDone(r) => self.on_op_done(r),
            AppEvent::Progress(p) => {
                if let Some(b) = &mut self.busy {
                    b.progress = p;
                }
            }
            AppEvent::Watch(watch::Event::Changed(flags)) => {
                let mut what = 0;
                if flags & (watch::WORKTREE | watch::INDEX) != 0 {
                    what |= REFRESH_WORKDIR;
                }
                if flags & watch::REFS != 0 {
                    what |= REFRESH_REFS;
                }
                // While our own operation runs, its changes will be picked up
                // when it finishes.
                if self.busy.is_none() {
                    self.refresh(what);
                }
            }
            AppEvent::Watch(watch::Event::Degraded(msg)) => {
                self.watch_degraded = true;
                self.set_status(msg, Level::Warn);
            }
            AppEvent::ConfigChanged(Ok(cfg)) => {
                if cfg != self.cfg {
                    self.apply_config(cfg);
                    self.set_status("Reloaded the settings from the config file", Level::Info);
                }
            }
            AppEvent::ConfigChanged(Err(e)) => {
                // A TOML error goes on to show where it is over several
                // lines, which the status bar has no room for.
                let first = e.lines().next().unwrap_or_default();
                self.set_status(
                    format!("Ignored the change to the config file: {first}"),
                    Level::Warn,
                );
            }
            AppEvent::Updated(updated) => self.updated = updated,
            AppEvent::Tick => {
                if let Some((_, level, t)) = &self.status {
                    let ttl = if *level == Level::Error { 12 } else { 6 };
                    if t.elapsed() > Duration::from_secs(ttl) {
                        self.status = None;
                    }
                }
                if self.watch_degraded
                    && self.busy.is_none()
                    && self.last_poll.elapsed() > Duration::from_secs(3)
                {
                    self.last_poll = Instant::now();
                    self.refresh(REFRESH_WORKDIR);
                }
            }
        }
        self.reopen_plan();
        self.leave_hidden_sidebar();
        self.update_animating();
    }

    fn on_refs(&mut self, refs: Refs) {
        self.rebuild_sidebar(Some(refs));
        // The refs can say that something is in progress.
        self.read_repo_state();
        self.update_tips();
    }

    /// Work out the labels and the tips of the history from the refs and
    /// the hidden branches and stashes. Walk the history again if the tips
    /// or HEAD changed. A checkout can move HEAD between two commits that
    /// are tips anyway, but the graph has to be laid out again.
    ///
    /// This also tries a walk that failed again, since what was wrong may
    /// be gone. That can't go on by itself, because a failed walk changes
    /// nothing that the watcher reports. A walk that is still running goes
    /// on, so that frequent refreshes can't keep it from finishing, and
    /// if it fails, one more follows it.
    fn update_tips(&mut self) {
        let tips = self.refs.tips(&self.hidden);
        let stashes = self.refs.stash_tips(&self.hidden);
        let labels = self.refs.labels(&self.hidden);
        let changed_labels = labels != self.labels;
        self.labels = labels;
        // The commit details list the labels too.
        if changed_labels && self.detail.source.is_commit() {
            self.rebuild_doc();
        }
        let differ = |a: &[ObjectId], b: &[ObjectId]| {
            let (mut a, mut b) = (a.to_vec(), b.to_vec());
            a.sort_unstable();
            b.sort_unstable();
            a != b
        };
        let changed_tips =
            differ(&tips, &self.history.tips) || differ(&stashes, &self.history.stashes);
        let changed_head = self.refs.head != self.history.head;
        let changed = changed_tips || changed_head || self.history.generation.current() == 0;
        if !changed && self.history.loading {
            self.history.try_again = true;
        } else if changed || self.history.error.is_some() {
            self.start_history_walk(tips, stashes);
            self.history.retrying = !changed;
        }
    }

    fn on_history(&mut self, mut batch: log::Batch) {
        if !self.history.generation.is_current(batch.generation) {
            return;
        }
        let h = &mut self.history;
        if h.replace_on_next {
            if let Some(mut held) = h.held.take() {
                held.commits.append(&mut batch.commits);
                held.rows.append(&mut batch.rows);
                held.done = batch.done;
                batch = held;
            }
            // A list that ends above the bottom of the pane would make it
            // scroll up, and it would stay there when the rest arrives.
            let mut bottom = (h.scroll + usize::from(self.areas.history.height))
                .div_ceil(usize::from(HISTORY_ROW_HEIGHT))
                .min(h.row_count());
            // A walk that failed partway probably fails at the same commit
            // again. Until it gets further than that, the list and the
            // error stay, so that they don't flicker with every refresh.
            if h.retrying {
                bottom = h.row_count() + 1;
            }
            if !batch.done && batch.commits.len() + 1 < bottom {
                h.held = Some(batch);
                return;
            }
            h.replace_on_next = false;
            h.error = None;
            h.commits.clear();
            h.rows.clear();
            h.index.clear();
        }
        let base = h.commits.len();
        for (i, c) in batch.commits.iter().enumerate() {
            h.index.insert(c.id, base + i);
        }
        h.commits.extend(batch.commits);
        h.rows.extend(batch.rows);
        h.descendant_memo.set(None);
        let mut unmarked = false;
        if batch.done {
            h.loading = false;
            // The anchor or a selected commit is gone, usually because a
            // rebase rewrote it. If it came back later, an old selection
            // would come back with it.
            if h.anchor.is_some_and(|a| !h.index.contains_key(&a)) {
                h.anchor = None;
                unmarked = true;
            }
            let (index, picked) = (&h.index, h.picked.len());
            h.picked.retain(|id| index.contains_key(id));
            unmarked |= h.picked.len() != picked;
        }
        if let Selected::Commit(id) = h.selected {
            if let Some(&i) = h.index.get(&id) {
                if h.last_row != i + 1 {
                    h.last_row = i + 1;
                    self.ensure_history_visible();
                }
            } else if batch.done {
                // The commit is gone, usually because a rebase rewrote it.
                // Staying on the same row keeps the user near where they were.
                let row = h.last_row;
                self.select_history(row);
            }
        }
        // The pane may have shown a commit that is no longer selected. And
        // the ends of a comparison may have swapped places.
        let compares = matches!(self.detail.source, doc::Source::Compare { .. });
        if unmarked || batch.done && compares {
            self.show_selected();
        }
    }

    fn on_workdir(&mut self, w: Workdir) {
        self.workdir = Some(w);
        self.read_repo_state();
        if self.workdir_load_ops == Some(self.ops_done) {
            self.drop_stale_folds();
        }
        if self.detail.source == doc::Source::Workdir {
            self.detail.reset_for_reload();
            self.rebuild_doc();
        }
    }

    // ----- Selection -----

    pub fn select_history(&mut self, row: usize) {
        let len = self.history.row_count();
        let row = row.min(len.saturating_sub(1));
        self.history.last_row = row;
        if row == 0 {
            self.history.selected = Selected::Workdir;
            self.show_selected();
        } else if let Some(c) = self.history.commits.get(row - 1) {
            self.history.selected = Selected::Commit(c.id);
            self.show_selected();
        }
        self.ensure_history_visible();
    }

    /// Select the working directory row, and end any selection of
    /// commits, which would show in the detail pane instead.
    pub fn select_workdir(&mut self) {
        self.history.anchor = None;
        self.history.picked.clear();
        self.select_history(0);
    }

    /// Show what the history selects in the detail pane. While several
    /// commits are selected, that's the changes from the oldest of them
    /// to the newest. While one is, it's that one, wherever the selected
    /// row is.
    pub fn show_selected(&mut self) {
        let h = &self.history;
        let one = match h.marked_ends() {
            Some((lo, hi)) if lo == hi => h.commits.get(lo - 1).map(|c| Selected::Commit(c.id)),
            _ => None,
        };
        let source = match (h.compared(), one.unwrap_or(h.selected)) {
            (Some((from, to)), _) => doc::Source::Compare { from, to },
            (None, Selected::Workdir) => doc::Source::Workdir,
            (None, Selected::Commit(id)) if self.refs.stash(id).is_some() => doc::Source::Stash(id),
            (None, Selected::Commit(id)) => doc::Source::Commit(id),
        };
        self.show_source(source);
    }

    /// Start a range of commits at the selected one, unless one has
    /// started already.
    pub fn start_marking(&mut self) {
        if let (None, Selected::Commit(id)) = (self.history.anchor, self.history.selected) {
            self.history.anchor = Some(id);
        }
    }

    /// End the selection of commits, if there is one.
    pub fn stop_marking(&mut self) {
        let had = self.history.marking();
        self.history.anchor = None;
        self.history.picked.clear();
        if had {
            self.show_selected();
        }
    }

    /// End the range, and leave its commits out of the selection, unless
    /// they were picked on their own.
    pub fn drop_range(&mut self) {
        if self.history.anchor.take().is_some() {
            self.show_selected();
        }
    }

    /// End the range, and keep its commits in the selection. Moving the
    /// selected row then leaves them as they are.
    pub fn keep_range(&mut self) {
        let h = &mut self.history;
        if let Some((lo, hi)) = h.range_rows() {
            let ids = h.commits.get(lo - 1..hi).unwrap_or_default();
            h.picked.extend(ids.iter().map(|c| c.id));
        }
        h.anchor = None;
    }

    /// Add a commit to the selection, or take it out. A range that is
    /// running ends first, and its commits stay selected.
    pub fn toggle_marked(&mut self, id: ObjectId) {
        self.keep_range();
        let h = &mut self.history;
        if !h.picked.remove(&id) {
            h.picked.insert(id);
        }
        self.show_selected();
    }

    /// How many history entries fit in the pane without being cut off.
    pub fn history_page(&self) -> usize {
        usize::from(self.areas.history.height / HISTORY_ROW_HEIGHT).max(1)
    }

    pub fn ensure_history_visible(&mut self) {
        let row_h = usize::from(HISTORY_ROW_HEIGHT);
        let height = usize::from(self.areas.history.height);
        let sel = self
            .history
            .current_row()
            .min(self.history.row_count().saturating_sub(1));
        let (top, bottom) = (sel * row_h, (sel + 1) * row_h);
        let scroll = &mut self.history.scroll;
        if bottom > *scroll + height {
            *scroll = bottom.saturating_sub(height);
        }
        // In a pane too short for a whole entry, its first row wins.
        if top < *scroll {
            *scroll = top;
        }
    }

    pub fn show_source(&mut self, source: doc::Source) {
        if self.detail.source == source {
            return;
        }
        // While a commit is being split, the pane stays on it, whatever
        // happens to the history's selection.
        if let Some(s) = &self.split
            && source != doc::Source::Split(s.commit)
        {
            return;
        }
        // The message editor belongs to the commit it was opened on. This
        // happens when that commit leaves the history, for example because
        // something outside tergi rewrote the branch.
        if self.edit.is_some() {
            self.cancel_edit();
            self.set_status(
                "The commit whose message you were editing is no longer selected",
                Level::Warn,
            );
        }
        self.detail.set_source(source);
        if source.is_commit() {
            self.request_commit();
        }
        self.rebuild_doc();
    }

    /// Load the commit, or the comparison, that the pane shows.
    fn request_commit(&mut self) {
        self.detail.loading = true;
        self.detail.request += 1;
        let terdiff = self.terdiff.as_ref();
        self.detail_tx.send_replace(Some(DetailRequest {
            request: self.detail.request,
            source: self.detail.source,
            context: self.cfg.context_lines,
            store: self.store.clone(),
            paths: terdiff.map(|t| t.paths.clone()),
            line_limit: if terdiff.is_some_and(|t| t.full) {
                usize::MAX
            } else {
                DEFAULT_LINE_LIMIT
            },
        }));
    }

    /// Select a commit in the history by id, if it's loaded.
    pub fn jump_to(&mut self, id: ObjectId) -> bool {
        if let Some(&i) = self.history.index.get(&id) {
            self.select_history(i + 1);
            true
        } else {
            self.show_source(doc::Source::Commit(id));
            false
        }
    }

    pub fn rebuild_doc(&mut self) {
        self.prune_shown_lines();
        let workdir = self.workdir.as_ref();
        self.detail.rebuild(
            workdir,
            &self.labels,
            &self.theme,
            self.split_diff,
            &self.cfg,
        );
    }

    /// Use a new config, and redo whatever depends on the settings that
    /// changed. This doesn't save it.
    pub fn apply_config(&mut self, cfg: Config) {
        let old = std::mem::replace(&mut self.cfg, cfg);
        if old.theme != self.cfg.theme {
            let id = self.cfg.theme.clone();
            self.set_theme(&id);
        }
        if old.context_lines != self.cfg.context_lines {
            self.refresh(REFRESH_WORKDIR);
            if self.detail.source.is_commit() {
                self.request_commit();
            }
        }
        if old.tab_width != self.cfg.tab_width {
            // The widths that limit sideways scrolling depend on it.
            self.rebuild_doc();
        }
        if old.text_width != self.cfg.text_width {
            let w = self.cfg.message_width();
            self.message.text_width = w;
            if let Some(e) = &mut self.edit {
                e.input.text.text_width = w;
            }
            for o in &mut self.overlays {
                if let cmd::Overlay::Input(b) = o
                    && b.text.multiline
                {
                    b.text.text_width = w;
                }
            }
        }
        // Drawing reads the other settings each frame.
    }

    /// Change the settings and save them to the config file.
    pub fn change_config(&mut self, change: impl FnOnce(&mut Config)) {
        let old = self.cfg.clone();
        let mut cfg = old.clone();
        change(&mut cfg);
        if cfg == old {
            return;
        }
        self.apply_config(cfg);
        let Some(path) = self.config_path.clone() else {
            return;
        };
        // Unlike waiting for git, writing one small file is quick enough to
        // do while handling an event. Doing it here also means the file
        // always matches `cfg` by the time the watcher reads it.
        match Config::save(&path, &old, &self.cfg) {
            Ok(()) => self.watch_config(),
            Err(e) => self.show_error("Couldn't save the settings", &e),
        }
    }

    /// Switch to the theme with this id, without saving it.
    pub fn set_theme(&mut self, id: &str) {
        if self.theme.id == id {
            return;
        }
        let Some(theme) = Theme::resolve(id, self.terminal_colors.as_ref()) else {
            return;
        };
        self.theme = theme;
        // The commit details have colors in them.
        self.rebuild_doc();
    }

    /// Use the colors the terminal reported, or none if it didn't. The
    /// terminal theme changes with them.
    pub fn set_terminal_colors(&mut self, colors: Option<TerminalColors>) {
        if self.terminal_colors == colors {
            return;
        }
        self.terminal_colors = colors;
        if self.theme.id == Theme::TERMINAL {
            self.theme = Theme::resolve(Theme::TERMINAL, colors.as_ref()).unwrap_or_default();
            self.rebuild_doc();
        }
    }

    /// Rebuild the sidebar's rows, with new refs if there are any. The
    /// selection stays on the same ref, wherever its row ends up. If the
    /// ref is gone, the same row stays selected instead.
    pub fn rebuild_sidebar(&mut self, refs: Option<Refs>) {
        let selected = self
            .sidebar
            .rows
            .get(self.sidebar.selected)
            .and_then(|r| r.key(&self.refs));
        if let Some(refs) = refs {
            self.refs = refs;
        }
        self.sidebar.rows = cmd::sidebar_rows(&self.refs, &self.sidebar.collapsed);
        let row = selected.and_then(|k| {
            self.sidebar
                .rows
                .iter()
                .position(|r| r.key(&self.refs).as_ref() == Some(&k))
        });
        self.sidebar.selected = row
            .unwrap_or(self.sidebar.selected)
            .min(self.sidebar.rows.len().saturating_sub(1));
        self.ensure_sidebar_visible();
    }

    pub fn section_files(&self, sec: doc::Section) -> &[Arc<FileDiff>] {
        doc::section_files(self.workdir.as_ref(), self.detail.commit.as_deref(), sec)
    }

    // ----- Operations -----

    /// Run an operation that changes the repository in the background.
    pub fn spawn_op<F>(
        &mut self,
        label: impl Into<String>,
        after: After,
        f: impl FnOnce(Arc<Repo>, Progress) -> F,
    ) where
        F: Future<Output = Result<String>> + Send + 'static,
    {
        let label = label.into();
        if let Some(progress) = self.start_op(&label) {
            let op = f(self.repo.clone(), progress);
            self.finish_op(label, after, Box::pin(op));
        }
    }

    /// Whether an operation can start, which it can't while another one
    /// runs. In that case, this asks the user to wait. Whatever closes a
    /// dialog or clears something because an operation starts has to check
    /// this first. `spawn_op` checks it too, but then it's too late to keep
    /// what the user wrote.
    pub(super) fn can_start_op(&mut self) -> bool {
        let Some(b) = &self.busy else { return true };
        self.set_status(
            format!("Please wait: {} is still running", b.label),
            Level::Warn,
        );
        false
    }

    /// Get ready to run an operation, unless one is running already.
    fn start_op(&mut self, label: &str) -> Option<Progress> {
        if !self.can_start_op() {
            return None;
        }
        self.busy = Some(Busy {
            label: label.to_string(),
            progress: String::new(),
            since: Instant::now(),
        });
        self.finished = None;
        self.update_animating();
        let tx = self.tx.clone();
        Some(Arc::new(move |s: String| {
            let _ = tx.send(AppEvent::Progress(s));
        }))
    }

    /// Run `op` in the background, and handle its result when it's done.
    fn finish_op(
        &mut self,
        label: String,
        after: After,
        op: Pin<Box<dyn Future<Output = Result<String>> + Send>>,
    ) {
        let tx = self.tx.clone();
        self.spawn(async move {
            let result = op.await;
            let _ = tx.send(AppEvent::OpDone(OpResult {
                label,
                result,
                after,
            }));
        });
    }

    /// Read something from the repository in the background, then pass the
    /// result to `then` on the event loop. By the time `then` runs, the user
    /// may have moved on, so it has to check that what it changes is still
    /// there.
    pub fn spawn_read<T, F>(
        &mut self,
        read: impl FnOnce(Arc<Repo>) -> F,
        then: impl FnOnce(&mut App, T) + Send + 'static,
    ) where
        F: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        let tx = self.tx.clone();
        let read = read(self.repo.clone());
        self.spawn(async move {
            let value = read.await;
            let _ = tx.send(AppEvent::ReadDone(Box::new(move |app: &mut App| {
                then(app, value);
            })));
        });
    }

    fn on_op_done(&mut self, r: OpResult) {
        let took = self.busy.take().map(|b| b.since.elapsed());
        self.ops_done += 1;
        self.finished = tab::Finished::after(&r.label, &r.result, took);
        let draft = self.draft.take();
        match r.result {
            Ok(msg) => {
                let msg = if msg.trim().is_empty() {
                    format!("{} finished", r.label)
                } else {
                    msg.trim().lines().last().unwrap_or("").to_string()
                };
                self.set_status(msg, Level::Ok);
                match r.after {
                    After::ClearMessage(committed) => {
                        if self.message.text() == committed {
                            self.message.clear();
                        }
                        self.amend = false;
                        self.message_before_amend = None;
                    }
                    After::OpenPlannerDone => self.planner = None,
                    After::EndSplit => self.end_split(),
                    After::MoveFolds { files, to } => {
                        let mut changes = Vec::new();
                        for (from, path) in files {
                            let folded = self.detail.collapsed.contains(&(from, path.clone()));
                            for &sec in &to {
                                changes.push((sec, path.clone(), folded));
                            }
                            changes.push((from, path, false));
                        }
                        self.set_folded(changes);
                    }
                    After::Nothing => {}
                }
            }
            Err(e) => match e.downcast::<Refused>() {
                Ok(refused) => self.offer_force(refused),
                Err(e) => {
                    self.set_status(format!("{} failed", r.label), Level::Error);
                    if let Some(draft) = draft {
                        self.reopen_draft(draft);
                    }
                    self.show_error(&format!("{} failed", r.label), &e);
                }
            },
        }
        self.refresh(REFRESH_ALL);
    }

    /// Whether the sidebar shows next to the other panes while none of them
    /// is zoomed. A very narrow window has no room for it, even if the user
    /// asked for it.
    pub fn sidebar_shown(&self) -> bool {
        let width = self.size.0;
        self.sidebar_visible.unwrap_or(width >= 100) && width >= 40 && self.terdiff.is_none()
    }

    /// Move the focus to the history if it's on a sidebar that isn't on the
    /// screen. Many things can leave it there, such as a narrower window,
    /// the end of a zoom, or the message editor when it gives the focus
    /// back. So `handle` does this after every event, and drawing does it
    /// too, because it can be the first to find out the window's size.
    pub fn leave_hidden_sidebar(&mut self) {
        if self.focus == Focus::Sidebar && !self.zoomed && !self.sidebar_shown() {
            self.focus = Focus::History;
        }
    }

    /// Whether `pane` is off the screen because another one is zoomed. The
    /// message box is part of the detail pane, and so is the editor for
    /// commit messages, which takes the keys wherever the focus is. The
    /// planner covers every pane.
    pub fn hidden_by_zoom(&self, pane: Focus) -> bool {
        let pane_of = |f| {
            if f == Focus::Message {
                Focus::Detail
            } else {
                f
            }
        };
        let zoomed = if self.planner.is_some() {
            None
        } else if self.edit.is_some() {
            Some(Focus::Detail)
        } else {
            Some(pane_of(self.focus))
        };
        self.zoomed && zoomed != Some(pane_of(pane))
    }

    /// Whether `pane` is off the screen because another one is zoomed, or
    /// because the window is too narrow for the history and the detail
    /// pane side by side. The one that takes the keys shows then, and the
    /// history while that's the sidebar.
    pub fn hidden(&self, pane: Focus) -> bool {
        if self.zoomed || !self.areas.narrow || pane == Focus::Sidebar {
            return self.hidden_by_zoom(pane);
        }
        let in_detail = |f| matches!(f, Focus::Detail | Focus::Message);
        let detail = in_detail(self.focus) || self.edit.is_some() || self.split.is_some();
        in_detail(pane) != detail
    }

    /// Read what's in progress in the repository. An edit that stopped a
    /// rebase is over once the rebase is, however it ended.
    fn read_repo_state(&mut self) {
        if self.terdiff.is_some() {
            return;
        }
        self.repo_state = rebase::state_in(&self.repo.git_dir, self.refs.picking);
        if self.editing.as_ref().is_some_and(|e| e.rebase)
            && !matches!(self.repo_state, RepoState::Rebase { .. })
        {
            self.editing = None;
        }
    }

    pub fn toggle_amend(&mut self) {
        self.amend = !self.amend;
        if self.amend {
            if self.message.is_empty() {
                self.spawn_read(
                    |r| async move { crate::git::ops::commit_message(&r.git, "HEAD").await },
                    |app, msg| {
                        // Leave the box alone if amend was turned off again,
                        // or the user started typing.
                        if let Ok(msg) = msg
                            && app.amend
                            && app.message.is_empty()
                        {
                            app.message_before_amend = Some(String::new());
                            app.message.set_text(&msg);
                        }
                    },
                );
            }
        } else if let Some(prev) = self.message_before_amend.take() {
            self.message.set_text(&prev);
        }
    }

    pub fn copy_to_clipboard(&mut self, text: &str) {
        self.clipboard = Some(text.to_string());
        self.set_status(format!("Copied {text}"), Level::Info);
    }

    /// Get the colors of a file that just came on screen. While `budget`,
    /// in bytes of text, lasts, this lexes the file right away, so that
    /// the frame being drawn already has its colors. Otherwise the worker
    /// lexes it, and its colors come a frame or more later.
    pub fn request_highlight(&mut self, sec: doc::Section, file: usize, budget: &mut usize) {
        let key = (sec as u8, file);
        if self.detail.highlights.contains_key(&key) || !self.detail.requested.insert(key) {
            return;
        }
        let files = self.section_files(sec);
        let Some(f) = files.get(file) else { return };
        if f.hunks.is_empty() {
            return;
        }
        let texts = doc::section_texts(self.workdir.as_ref(), self.detail.commit.as_deref(), sec)
            .and_then(|t| t.get(file))
            .cloned()
            .unwrap_or_default();
        // The lines that the texts gave go in one more hunk after git's,
        // which is where drawing looks for their colors.
        let mut hunks = f.hunks.clone();
        if let Some(v) = self.detail.views.get(&(sec, file))
            && !v.extra.is_empty()
        {
            hunks.push(crate::git::diff::Hunk {
                old_start: 0,
                old_len: 0,
                new_start: 0,
                new_len: 0,
                section: String::new(),
                lines: v.extra.clone(),
            });
        }
        let job = highlight::Job {
            key: highlight::Key {
                generation: self.detail.generation.current(),
                section: sec as u8,
                file,
            },
            path: f.path().to_str_lossy().into_owned(),
            hunks,
            old: texts.old,
            new: texts.new,
        };
        let size = job.size();
        if size > *budget {
            self.highlighter.request(job);
        } else if let Some(hl) = highlight::highlight(&job) {
            *budget -= size;
            self.detail.highlights.insert(key, Arc::new(hl));
        }
    }
}

/// Raise a background task's panic again in the caller.
fn check_task(done: Result<(), tokio::task::JoinError>) {
    if let Err(e) = done
        && e.is_panic()
    {
        std::panic::resume_unwind(e.into_panic());
    }
}

#[derive(Debug, Clone)]
struct DetailRequest {
    request: u64,
    source: doc::Source,
    context: u32,
    /// Where to read the commit's folds from.
    store: Option<Store>,
    /// What terdiff compares, for `Source::Paths`.
    paths: Option<Arc<terdiff::Paths>>,
    /// Diffs with more lines than this are too large to show.
    line_limit: usize,
}

/// Load commit details as they are requested. The watch channel only keeps
/// the newest request. When a new one comes in during a load, we drop that
/// load, which stops its git, and start on the new one.
async fn detail_worker(
    repo: Arc<Repo>,
    mut requests: tokio::sync::watch::Receiver<Option<DetailRequest>>,
    tx: UnboundedSender<AppEvent>,
) {
    while requests.changed().await.is_ok() {
        loop {
            let request = requests.borrow_and_update().clone();
            tokio::select! {
                loaded = load_detail(&repo, request) => {
                    if let Some(loaded) = loaded
                        && tx.send(AppEvent::Commit(Box::new(loaded))).is_err()
                    {
                        return;
                    }
                    break;
                }
                changed = requests.changed() => {
                    if changed.is_err() {
                        return;
                    }
                }
            }
        }
    }
}

/// Load what a detail request asks for, if it is a commit or a
/// comparison.
async fn load_detail(repo: &Repo, request: Option<DetailRequest>) -> Option<LoadedCommit> {
    let DetailRequest {
        request,
        source,
        context,
        store,
        paths,
        line_limit,
    } = request?;
    let (id, base, renames) = match source {
        doc::Source::Commit(id) | doc::Source::Stash(id) => (id, None, true),
        doc::Source::Compare { from, to } => (to, Some(from), true),
        doc::Source::Split(id) => (id, None, false),
        doc::Source::Paths => {
            let paths = paths?;
            let commit =
                crate::util::blocking(move || terdiff::load(&paths, context, line_limit)).await;
            return Some(LoadedCommit {
                request,
                source,
                commit,
                folded: Ok(None),
            });
        }
        doc::Source::None | doc::Source::Workdir => return None,
    };
    let commit =
        crate::git::commit::load_with(&repo.git, id, base, context, line_limit, renames).await;
    let folded = match (&commit, store, source.fold_key()) {
        (Ok(_), Some(store), Some(key)) => {
            crate::util::blocking(move || {
                store
                    .commit_folds(&key)
                    .map(|f| f.map(|paths| paths.into_iter().collect()))
                    .map_err(|e| format!("{e:#}"))
            })
            .await
        }
        _ => Ok(None),
    };
    Some(LoadedCommit {
        request,
        source,
        commit,
        folded,
    })
}

#[cfg(test)]
mod tests {
    use super::Reload;

    #[test]
    fn reload_runs_one_copy_and_one_more_after_it() {
        let mut r = Reload::default();
        assert!(r.request());
        // Requests while it runs don't start another copy, and however
        // many there are, they add up to one more load.
        assert!(!r.request());
        assert!(!r.request());
        assert!(r.finish());
        assert!(!r.request());
        assert!(r.finish());
        assert!(!r.finish());
        // Once idle, the next request starts right away.
        assert!(r.request());
        assert!(!r.finish());
    }
}
