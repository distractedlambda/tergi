//! Random sessions in the UI.
//!
//! Each case opens the app on a small repository with branches, a merge,
//! a tag, a stash, a remote and some changes. Then it takes random steps:
//! keys, clicks on whatever is on screen, right clicks, drags, scrolls,
//! pastes, resizes and commands from the palette. Between them it edits
//! files and runs git behind the app's back, and sometimes waits for the
//! work in the background to finish.
//!
//! There's no model of what should happen. After each step the test only
//! checks that nothing panicked, that the frame drew, and that the state
//! hangs together: selections and cursors point at rows that exist, and
//! only the top dialog can be clicked.
//!
//! The remote is a bare repository next to the working tree, so fetch,
//! pull and push stay on the local disk. Git never opens an editor here,
//! and the app leaves the clipboard and the editor to the main loop, so
//! every command can run.
//!
//! The sessions of `terdiff_sessions` take the same steps, but git's, in
//! terdiff, which compares two folders. Their files change on both
//! sides, and sometimes a side goes away or turns into a file.

use crate::common;

use std::time::{Duration, Instant};

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use proptest::prelude::*;
use proptest::sample::Index;
use proptest::test_runner::TestCaseError;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::{Margin, Rect};

use common::Scratch;
use common::settings::{Settings, settings};
use common::ui::Ui;
use tergi::app::cmd::{Cmd, Overlay};
use tergi::app::doc::Source;
use tergi::app::input::{Target, palette_filter};
use tergi::app::{AppEvent, Focus, REFRESH_ALL, Selected};
use tergi::terdiff;

/// Files that the steps write and delete. Some of them are in the
/// repository from the start.
const PATHS: &[&str] = &[
    "a.txt",
    "b.txt",
    "dir/c.txt",
    "dir/sub/d.txt",
    "new.txt",
    "bin.dat",
];

/// Git commands that the steps run behind the app's back. Many of them
/// fail in some states, which is fine.
const GIT: &[&[&str]] = &[
    &["add", "-A"],
    &["reset", "-q"],
    &["commit", "-qam", "Commit behind the app's back"],
    &[
        "commit",
        "-q",
        "--amend",
        "-m",
        "Amended behind the app's back",
    ],
    &["checkout", "-q", "main"],
    &["checkout", "-q", "-B", "side"],
    &["checkout", "-q", "--detach", "HEAD~1"],
    &["branch", "-f", "topic", "HEAD~1"],
    &["branch", "-D", "side"],
    &[
        "stash",
        "push",
        "-qu",
        "-m",
        "stashed behind the app's back",
    ],
    &["stash", "pop", "-q"],
    &["stash", "drop", "-q"],
    &["tag", "-f", "v2"],
    &["tag", "-d", "v2"],
    &["reset", "-q", "--hard", "HEAD~1"],
    // Many commands refuse to run over local changes, so sometimes there
    // are none.
    &["reset", "-q", "--hard"],
    &["clean", "-fdq"],
    &["merge", "-q", "--no-edit", "conflicting"],
    &["merge", "--abort"],
    &["rebase", "--abort"],
    &["push", "-q", "origin", "HEAD:main"],
    &["fetch", "-q", "origin"],
    &["pack-refs", "--all"],
];

/// Files and folders that the steps of a terdiff session write and
/// delete, on both sides. Some of them are there from the start. A side
/// that was deleted can come back as a file.
const SIDE_PATHS: &[&str] = &[
    "old/a.txt",
    "new/a.txt",
    "old/dir/c.txt",
    "new/dir/c.txt",
    "new/dir/sub/d.txt",
    "old/bin.dat",
    "new/new.txt",
    "old/gone.txt",
    "old",
    "new",
];

/// What the steps of a session change on disk.
struct Files {
    /// The files that `Step::Write` and `Step::Remove` change.
    paths: &'static [&'static str],
    /// The folder that `Step::RemoveDir` deletes.
    dir: &'static str,
}

const REPO: Files = Files {
    paths: PATHS,
    dir: "dir",
};

const SIDES: Files = Files {
    paths: SIDE_PATHS,
    dir: "new/dir",
};

#[derive(Debug, Clone)]
enum Content {
    Fixed(&'static str),
    /// The first `n` lines of `a.txt` as committed, with one changed.
    Lines(usize, Index),
    /// Enough lines that the diff gets long.
    Long(usize),
}

#[derive(Debug, Clone)]
enum Step {
    Key(KeyCode, KeyModifiers),
    Type(&'static str),
    Paste(&'static str),
    /// Click somewhere inside one of the regions in `App::hits`.
    Click {
        hit: Index,
        at: Index,
        button: MouseButton,
        double: bool,
        /// None, Shift or Ctrl.
        mods: KeyModifiers,
    },
    /// Click anywhere on the screen, which may hit nothing.
    ClickAnywhere(Index, Index, MouseButton),
    /// Press on a region, drag through some points, and let go.
    Drag {
        hit: Index,
        to: Vec<(Index, Index)>,
    },
    Scroll {
        x: Index,
        y: Index,
        down: bool,
        shift: bool,
    },
    Resize(u16, u16),
    /// Open the palette and run one of its commands.
    Palette(Index),
    FocusGained,
    /// Start splitting the commit that the history selects, as `.S` does,
    /// and wait for it to load. Keys and clicks seldom get there on their
    /// own.
    Split,
    /// Write one of the session's `Files::paths`.
    Write(usize, Content),
    /// Delete one of the session's `Files::paths`, a file or a folder.
    Remove(usize),
    /// Delete the session's `Files::dir`.
    RemoveDir,
    Git(usize),
    /// Wait for the work in the background to finish.
    Wait,
}

fn key() -> impl Strategy<Value = (KeyCode, KeyModifiers)> {
    let none = KeyModifiers::NONE;
    let ctrl = KeyModifiers::CONTROL;
    let alt = KeyModifiers::ALT;
    let shift = KeyModifiers::SHIFT;
    // Every key with a binding somewhere, and a few without.
    let chars = "?pFPStw@123.,qjkgGhlrsfeidAbTcCVXy auvzZ[]{}oOMmnRDg/xKJ=";
    let plain: Vec<(KeyCode, KeyModifiers)> = chars
        .chars()
        .map(|c| (KeyCode::Char(c), none))
        .chain(
            [
                KeyCode::Enter,
                KeyCode::Esc,
                KeyCode::Tab,
                KeyCode::BackTab,
                KeyCode::Up,
                KeyCode::Down,
                KeyCode::Left,
                KeyCode::Right,
                KeyCode::PageUp,
                KeyCode::PageDown,
                KeyCode::Home,
                KeyCode::End,
                KeyCode::Backspace,
                KeyCode::Delete,
                KeyCode::Menu,
            ]
            .map(|k| (k, none)),
        )
        .collect();
    let special = vec![
        (KeyCode::Char('p'), ctrl),
        (KeyCode::Char('n'), ctrl),
        (KeyCode::Char('k'), ctrl),
        (KeyCode::Char('j'), ctrl),
        (KeyCode::Char('d'), ctrl),
        (KeyCode::Char('u'), ctrl),
        (KeyCode::Char('b'), ctrl),
        (KeyCode::Char('r'), ctrl),
        (KeyCode::Char('z'), ctrl),
        (KeyCode::Char('c'), ctrl),
        (KeyCode::Char('s'), ctrl),
        (KeyCode::Char('a'), ctrl),
        (KeyCode::Char('e'), ctrl),
        (KeyCode::Enter, ctrl),
        (KeyCode::Char('a'), alt),
        (KeyCode::Char('c'), alt),
        (KeyCode::Char('s'), alt),
        (KeyCode::Down, shift),
        (KeyCode::Up, shift),
        (KeyCode::Left, shift),
        (KeyCode::Right, shift),
        (KeyCode::Tab, shift),
        (KeyCode::F(10), shift),
    ];
    prop_oneof![
        4 => prop::sample::select(plain),
        1 => prop::sample::select(special),
    ]
}

fn text() -> impl Strategy<Value = &'static str> {
    prop::sample::select(vec![
        "fix",
        "new-branch",
        "v2",
        "a b",
        "origin/main",
        "日本語 ✓",
        "3",
        "0",
        "12",
        "..",
        "-x",
        "line one\nline two",
    ])
}

fn content() -> impl Strategy<Value = Content> {
    prop_oneof![
        prop::sample::select(vec![
            "",
            "one\n",
            "one\ntwo\nthree\n",
            "no newline at the end",
            "crlf\r\nline ends\r\n",
            "\ttabs\tand wide 日本語 ✓\n",
            "\0binary\0data\n",
        ])
        .prop_map(Content::Fixed),
        (1usize..40, any::<Index>()).prop_map(|(n, i)| Content::Lines(n, i)),
        (100usize..400).prop_map(Content::Long),
    ]
}

fn point() -> impl Strategy<Value = (Index, Index)> {
    (any::<Index>(), any::<Index>())
}

fn button() -> impl Strategy<Value = MouseButton> {
    prop_oneof![3 => Just(MouseButton::Left), 1 => Just(MouseButton::Right)]
}

fn size() -> impl Strategy<Value = (u16, u16)> {
    prop_oneof![
        1 => (1u16..=160, 1u16..=50),
        3 => (60u16..=200, 16u16..=60),
        1 => Just((140, 36)),
    ]
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        12 => key().prop_map(|(k, m)| Step::Key(k, m)),
        2 => text().prop_map(Step::Type),
        1 => text().prop_map(Step::Paste),
        12 => (any::<Index>(), any::<Index>(), button(), prop::bool::weighted(0.2), click_mods())
            .prop_map(|(hit, at, button, double, mods)| Step::Click { hit, at, button, double, mods }),
        1 => (any::<Index>(), any::<Index>(), button())
            .prop_map(|(x, y, b)| Step::ClickAnywhere(x, y, b)),
        2 => (any::<Index>(), prop::collection::vec(point(), 1..4))
            .prop_map(|(hit, to)| Step::Drag { hit, to }),
        2 => (any::<Index>(), any::<Index>(), any::<bool>(), prop::bool::weighted(0.2))
            .prop_map(|(x, y, down, shift)| Step::Scroll { x, y, down, shift }),
        1 => size().prop_map(|(w, h)| Step::Resize(w, h)),
        5 => any::<Index>().prop_map(Step::Palette),
        1 => Just(Step::FocusGained),
        2 => Just(Step::Split),
        // Space picks changes while splitting, and stages or folds them
        // otherwise.
        2 => Just(Step::Key(KeyCode::Char(' '), KeyModifiers::NONE)),
        3 => (0..PATHS.len(), content()).prop_map(|(p, c)| Step::Write(p, c)),
        1 => (0..PATHS.len()).prop_map(Step::Remove),
        1 => Just(Step::RemoveDir),
        3 => (0..GIT.len()).prop_map(Step::Git),
        3 => Just(Step::Wait),
    ]
}

/// A step in terdiff, which has no repository, and so no git or
/// splitting.
fn side_step() -> impl Strategy<Value = Step> {
    prop_oneof![
        12 => key().prop_map(|(k, m)| Step::Key(k, m)),
        2 => text().prop_map(Step::Type),
        1 => text().prop_map(Step::Paste),
        12 => (any::<Index>(), any::<Index>(), button(), prop::bool::weighted(0.2), click_mods())
            .prop_map(|(hit, at, button, double, mods)| Step::Click { hit, at, button, double, mods }),
        1 => (any::<Index>(), any::<Index>(), button())
            .prop_map(|(x, y, b)| Step::ClickAnywhere(x, y, b)),
        2 => (any::<Index>(), prop::collection::vec(point(), 1..4))
            .prop_map(|(hit, to)| Step::Drag { hit, to }),
        2 => (any::<Index>(), any::<Index>(), any::<bool>(), prop::bool::weighted(0.2))
            .prop_map(|(x, y, down, shift)| Step::Scroll { x, y, down, shift }),
        1 => size().prop_map(|(w, h)| Step::Resize(w, h)),
        5 => any::<Index>().prop_map(Step::Palette),
        1 => Just(Step::FocusGained),
        2 => Just(Step::Key(KeyCode::Char(' '), KeyModifiers::NONE)),
        6 => (0..SIDE_PATHS.len(), content()).prop_map(|(p, c)| Step::Write(p, c)),
        2 => (0..SIDE_PATHS.len()).prop_map(Step::Remove),
        1 => Just(Step::RemoveDir),
        3 => Just(Step::Wait),
    ]
}

#[derive(Debug, Clone)]
struct Case {
    size: (u16, u16),
    steps: Vec<Step>,
    settings: Settings,
}

fn case() -> impl Strategy<Value = Case> {
    (size(), prop::collection::vec(step(), 1..60), settings()).prop_map(
        |(size, steps, settings)| Case {
            size,
            steps,
            settings,
        },
    )
}

/// The lines of `a.txt` as first committed.
fn a_lines(n: usize) -> Vec<String> {
    (1..=n).map(|i| format!("line {i}")).collect()
}

/// A repository with a little of everything that the panes show.
fn build(settings: &Settings) -> Scratch {
    let s = Scratch::in_folder(b"repo");
    for (key, value) in &settings.0 {
        s.sh(&["config", key, value]);
    }
    let origin = s.dir.path().join("origin.git");
    let origin = origin.to_str().expect("UTF-8 temporary path");
    s.sh(&["init", "-q", "--bare", origin]);
    s.sh(&["remote", "add", "origin", origin]);

    s.write("a.txt", &(a_lines(30).join("\n") + "\n"));
    s.write("dir/c.txt", "c\n");
    std::fs::write(s.file("bin.dat"), b"\0\x01\x02binary").expect("write");
    s.commit_all("Add files");
    s.sh(&["tag", "-a", "v1", "-m", "Version one"]);
    s.write("a.txt", &(a_lines(32).join("\n") + "\n"));
    s.commit_all("Add two lines");
    s.sh(&["push", "-q", "-u", "origin", "main"]);

    // A merge commit, and a branch that conflicts with main.
    s.sh(&["checkout", "-q", "-b", "topic"]);
    s.write("dir/c.txt", "c changed on topic\n");
    s.commit_all("Change c on topic");
    s.sh(&["checkout", "-q", "main"]);
    s.write("b.txt", "b\n");
    s.commit_all("Add b");
    s.sh(&["merge", "-q", "--no-ff", "--no-edit", "topic"]);
    s.sh(&["checkout", "-q", "-b", "conflicting", "HEAD~1"]);
    s.write("a.txt", "a different start\n");
    s.commit_all("Rewrite a");
    s.sh(&["checkout", "-q", "main"]);

    s.write("a.txt", "stashed\n");
    s.sh(&["stash", "push", "-q", "-m", "saved work"]);

    // Changes of every kind.
    let mut lines = a_lines(32);
    lines[3] = "changed".into();
    lines.insert(20, "inserted".into());
    s.write("a.txt", &(lines.join("\n") + "\n"));
    s.write("dir/c.txt", "staged\n");
    s.sh(&["add", "dir/c.txt"]);
    s.write("new.txt", "untracked\n");
    s
}

/// Two folders for terdiff to compare, inside the repository's working
/// tree, which terdiff doesn't look at. They have files that were added,
/// deleted and changed, ones that are the same, binary files and a link.
fn build_sides() -> Scratch {
    let s = Scratch::new();
    let mut lines = a_lines(30);
    s.write("old/a.txt", &(lines.join("\n") + "\n"));
    lines[3] = "changed".into();
    lines.insert(20, "inserted".into());
    s.write("new/a.txt", &(lines.join("\n") + "\n"));
    s.write("old/dir/c.txt", "c\n");
    s.write("new/dir/c.txt", "c changed\n");
    s.write("old/same.txt", "same\n");
    s.write("new/same.txt", "same\n");
    s.write("old/gone.txt", "gone\n");
    s.write("new/new.txt", "new\n");
    std::fs::write(s.file("old/bin.dat"), b"\0\x01\x02binary").expect("write");
    std::fs::write(s.file("new/bin.dat"), b"\0\x01\x02changed").expect("write");
    std::os::unix::fs::symlink("a.txt", s.file("new/link")).expect("symlink");
    s
}

/// Run git and ignore whether it worked.
fn try_git(s: &Scratch, args: &[&str]) {
    let _ = std::process::Command::new("git")
        .current_dir(s.path())
        .env("GIT_EDITOR", "true")
        .args(args)
        .output();
}

fn write(s: &Scratch, path: &str, c: &Content) {
    let text = match c {
        Content::Fixed(t) => (*t).to_string(),
        Content::Lines(n, i) => {
            let mut lines = a_lines(*n);
            lines[i.index(*n)] = "changed".into();
            lines.join("\n") + "\n"
        }
        Content::Long(n) => (0..*n).map(|i| format!("long line {i}\n")).collect(),
    };
    let p = s.file(path);
    if let Some(parent) = p.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(p, text);
}

/// A point inside `r`.
fn inside(r: Rect, at: &Index) -> (u16, u16) {
    let n = usize::from(r.width.max(1)) * usize::from(r.height.max(1));
    let i = at.index(n);
    let w = usize::from(r.width.max(1));
    (r.x + (i % w) as u16, r.y + (i / w) as u16)
}

fn click_mods() -> impl Strategy<Value = KeyModifiers> {
    prop_oneof![
        6 => Just(KeyModifiers::NONE),
        2 => Just(KeyModifiers::SHIFT),
        2 => Just(KeyModifiers::CONTROL),
    ]
}

fn mouse(ui: &mut Ui, kind: MouseEventKind, (x, y): (u16, u16), modifiers: KeyModifiers) {
    let ev = MouseEvent {
        kind,
        column: x,
        row: y,
        modifiers,
    };
    ui.handle(AppEvent::Input(Event::Mouse(ev)));
}

/// Handle what has arrived from the background, as the main loop does
/// between frames. This doesn't wait for anything.
fn drain(ui: &mut Ui) {
    while let Some(ev) = ui.app.try_recv() {
        ui.handle(ev);
    }
}

/// Handle events until nothing runs in the background and no events are
/// waiting.
fn wait_quiet(ui: &mut Ui) -> Result<(), TestCaseError> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        drain(ui);
        ui.draw();
        if ui.app.idle() {
            return Ok(());
        }
        let a = &ui.app;
        prop_assert!(
            Instant::now() < deadline,
            "the app didn't settle: busy {}, history loading {}, commit loading {}\n{}",
            a.busy.is_some(),
            a.history.loading,
            a.detail.loading,
            ui.screen()
        );
        if let Some(ev) = ui.next_event(Duration::from_millis(10)) {
            ui.handle(ev);
        }
    }
}

fn run_step(ui: &mut Ui, s: &Scratch, files: &Files, step: &Step) -> Result<(), TestCaseError> {
    let screen = |ui: &Ui| {
        let a = ui.term.backend().buffer().area;
        (a.width, a.height)
    };
    match step {
        Step::Key(code, mods) => {
            ui.handle(AppEvent::Input(Event::Key(KeyEvent::new(*code, *mods))));
        }
        Step::Type(t) => {
            for c in t.chars() {
                let k = if c == '\n' {
                    KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)
                } else {
                    KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
                };
                ui.handle(AppEvent::Input(Event::Key(k)));
            }
        }
        Step::Paste(t) => ui.handle(AppEvent::Input(Event::Paste((*t).to_string()))),
        Step::Click {
            hit,
            at,
            button,
            double,
            mods,
        } => {
            if ui.app.hits.is_empty() {
                return Ok(());
            }
            let r = ui.app.hits[hit.index(ui.app.hits.len())].0;
            let p = inside(r, at);
            let presses = if *double { 2 } else { 1 };
            for _ in 0..presses {
                mouse(ui, MouseEventKind::Down(*button), p, *mods);
                mouse(ui, MouseEventKind::Up(*button), p, *mods);
            }
        }
        Step::ClickAnywhere(x, y, button) => {
            let (w, h) = screen(ui);
            let p = (
                x.index(usize::from(w)) as u16,
                y.index(usize::from(h)) as u16,
            );
            mouse(ui, MouseEventKind::Down(*button), p, KeyModifiers::NONE);
            mouse(ui, MouseEventKind::Up(*button), p, KeyModifiers::NONE);
        }
        Step::Drag { hit, to } => {
            if ui.app.hits.is_empty() {
                return Ok(());
            }
            let r = ui.app.hits[hit.index(ui.app.hits.len())].0;
            let from = (r.x, r.y);
            mouse(
                ui,
                MouseEventKind::Down(MouseButton::Left),
                from,
                KeyModifiers::NONE,
            );
            ui.draw();
            let (w, h) = screen(ui);
            let mut last = from;
            for (x, y) in to {
                // Drags can go a little past the edges of the screen.
                last = (
                    x.index(usize::from(w) + 2) as u16,
                    y.index(usize::from(h) + 2) as u16,
                );
                mouse(
                    ui,
                    MouseEventKind::Drag(MouseButton::Left),
                    last,
                    KeyModifiers::NONE,
                );
                ui.draw();
                // Held past an edge, it scrolls again.
                if let Some(due) = ui.app.drag_due() {
                    ui.app.drag_on(due);
                    ui.draw();
                }
            }
            mouse(
                ui,
                MouseEventKind::Up(MouseButton::Left),
                last,
                KeyModifiers::NONE,
            );
        }
        Step::Scroll { x, y, down, shift } => {
            let (w, h) = screen(ui);
            let p = (
                x.index(usize::from(w)) as u16,
                y.index(usize::from(h)) as u16,
            );
            let kind = if *down {
                MouseEventKind::ScrollDown
            } else {
                MouseEventKind::ScrollUp
            };
            let mods = if *shift {
                KeyModifiers::SHIFT
            } else {
                KeyModifiers::NONE
            };
            mouse(ui, kind, p, mods);
        }
        Step::Resize(w, h) => {
            ui.term = Terminal::new(TestBackend::new(*w, *h)).expect("terminal");
            ui.handle(AppEvent::Input(Event::Resize(*w, *h)));
        }
        Step::Palette(i) => {
            // The palette opens from anywhere but a dialog or the message
            // editor, which takes every key.
            if !ui.app.overlays.is_empty() || ui.app.edit.is_some() {
                return Ok(());
            }
            ui.run_cmd(Cmd::Palette);
            ui.draw();
            let n = match ui.app.overlays.last() {
                Some(Overlay::Palette { items, .. }) => palette_filter(items, "").len(),
                _ => 0,
            };
            prop_assert!(n > 0, "the palette is empty\n{}", ui.screen());
            for _ in 0..i.index(n) {
                ui.handle(AppEvent::Input(Event::Key(KeyEvent::new(
                    KeyCode::Down,
                    KeyModifiers::NONE,
                ))));
            }
            ui.draw();
            ui.handle(AppEvent::Input(Event::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE,
            ))));
        }
        Step::FocusGained => ui.handle(AppEvent::Input(Event::FocusGained)),
        Step::Split => {
            if let Selected::Commit(id) = ui.app.history.selected {
                ui.run_cmd(Cmd::SplitCommit(id));
                wait_quiet(ui)?;
            }
        }
        Step::Write(p, c) => write(s, files.paths[*p], c),
        Step::Remove(p) => {
            let p = s.file(files.paths[*p]);
            let _ = std::fs::remove_file(&p).or_else(|_| std::fs::remove_dir_all(&p));
        }
        Step::RemoveDir => {
            let _ = std::fs::remove_dir_all(s.file(files.dir));
        }
        Step::Git(i) => try_git(s, GIT[*i]),
        Step::Wait => wait_quiet(ui)?,
    }
    // The main loop quits, suspends or opens the editor here. The test
    // carries on instead, and refreshes as the loop does after an editor.
    ui.app.quit = false;
    ui.app.clipboard = None;
    if ui.app.suspend.take().is_some() {
        ui.app.refresh(REFRESH_ALL);
    }
    drain(ui);
    ui.draw();
    Ok(())
}

/// Check that the state hangs together after a step.
fn check_state(ui: &Ui) -> Result<(), TestCaseError> {
    let a = &ui.app;
    let screen = || ui.screen();

    if a.terdiff.is_some() {
        check_terdiff(ui)?;
    } else {
        check_panes(ui)?;
    }

    let d = &a.detail;
    let last = d.rows.len().saturating_sub(1);
    prop_assert!(
        d.cursor <= last,
        "the cursor is on row {} of {}\n{}",
        d.cursor,
        d.rows.len(),
        screen()
    );
    if let Some(anchor) = d.anchor {
        prop_assert!(
            anchor <= last,
            "the selection starts on row {anchor} of {}\n{}",
            d.rows.len(),
            screen()
        );
    }

    if let Some(p) = &a.planner {
        prop_assert!(
            p.selected < p.rows.len(),
            "planner row {} of {} is selected\n{}",
            p.selected,
            p.rows.len(),
            screen()
        );
    }

    // A split keeps the detail pane on its commit, and the other panes
    // out of reach, until it ends.
    if let Some(sp) = &a.split {
        prop_assert_eq!(a.detail.source, Source::Split(sp.commit), "{}", screen());
        prop_assert!(a.planner.is_none(), "{}", screen());
        prop_assert!(
            a.focus == Focus::Detail,
            "{:?} has focus while splitting\n{}",
            a.focus,
            screen()
        );
    }

    for (i, o) in a.overlays.iter().enumerate() {
        match o {
            Overlay::Menu(m) => {
                prop_assert!(
                    m.selected < m.items.len(),
                    "menu item {} of {} is selected\n{}",
                    m.selected,
                    m.items.len(),
                    screen()
                );
                prop_assert!(
                    !m.submenu
                        || matches!(
                            i.checked_sub(1).map(|j| &a.overlays[j]),
                            Some(Overlay::Menu(_))
                        ),
                    "a submenu isn't on top of a menu\n{}",
                    screen()
                );
            }
            Overlay::Fetch(d) => prop_assert!(
                d.selected < d.rows(),
                "fetch dialog row {} of {} is selected\n{}",
                d.selected,
                d.rows(),
                screen()
            ),
            Overlay::Push(d) => prop_assert!(
                d.selected < d.rows() && d.target < d.list_len(),
                "push dialog row {} of {} is selected, and {} of {} is chosen\n{}",
                d.selected,
                d.rows(),
                d.target,
                d.list_len(),
                screen()
            ),
            Overlay::Palette {
                input,
                items,
                selected,
                ..
            } => {
                let n = palette_filter(items, &input.text()).len();
                prop_assert!(
                    *selected < n.max(1),
                    "palette item {selected} of {n} is selected\n{}",
                    screen()
                );
            }
            _ => {}
        }
    }

    // Only the top dialog can be clicked. Drawing a dialog clears the
    // hits recorded before it, so nothing behind it should be left.
    if !a.overlays.is_empty() {
        for (_, t) in &a.hits {
            prop_assert!(
                matches!(
                    t,
                    Target::Button(_)
                        | Target::MenuItem(_)
                        | Target::Checkbox(_)
                        | Target::PaletteItem(_)
                        | Target::InputText
                        | Target::Overlay
                ),
                "{t:?} can be clicked behind a dialog\n{}",
                screen()
            );
        }
    }
    // The rows and buttons of a menu or a dialog with a list stay inside
    // its frame, which is recorded first.
    if let Some(Overlay::Menu(_) | Overlay::Fetch(_) | Overlay::Push(_) | Overlay::Palette { .. }) =
        a.overlays.last()
        && let Some((frame, _)) = a.hits.first()
    {
        let inside = frame.inner(Margin::new(1, 1));
        for (r, t) in &a.hits[1..] {
            prop_assert!(
                r.is_empty() || inside.intersection(*r) == *r,
                "{t:?} can be clicked outside the frame of its dialog\n{}",
                screen()
            );
        }
    }
    if let Some(e) = &a.edit {
        prop_assert!(
            a.detail.source == e.shown && a.detail.hide_message,
            "the message editor is open on something the detail pane doesn't show\n{}",
            screen()
        );
        prop_assert!(
            a.planner.is_none(),
            "the message editor is open in the planner"
        );
    } else {
        prop_assert!(
            !a.detail.hide_message,
            "the commit message is hidden without the editor\n{}",
            screen()
        );
    }
    if a.focus == Focus::Message {
        prop_assert!(
            a.detail.source == Source::Workdir,
            "the message box has focus but isn't shown\n{}",
            screen()
        );
        prop_assert!(
            a.areas.message.height > 0 || a.areas.detail.height == 0 || a.planner.is_some(),
            "the message box has focus but no room\n{}",
            screen()
        );
    }
    Ok(())
}

/// Check the history and the sidebar, which terdiff doesn't have.
fn check_panes(ui: &Ui) -> Result<(), TestCaseError> {
    let a = &ui.app;
    let screen = || ui.screen();

    // A zoomed pane fills the window. It's the one that takes the keys.
    if a.zoomed {
        let shown = if a.planner.is_some() {
            a.areas.planner_frame
        } else if a.edit.is_some() {
            a.areas.detail_frame
        } else {
            match a.focus {
                Focus::Sidebar => a.areas.sidebar_frame,
                Focus::History => a.areas.history_frame,
                Focus::Detail | Focus::Message => a.areas.detail_frame,
            }
        };
        prop_assert_eq!(shown, a.areas.body, "{:?}\n{}", a.focus, screen());
        prop_assert!(
            !a.hits.iter().any(|(_, t)| matches!(t, Target::Splitter(_))),
            "the zoomed pane can be resized\n{}",
            screen()
        );
    }

    prop_assert!(
        a.focus != Focus::Sidebar || a.hidden_by_zoom(a.focus) || a.areas.sidebar_frame.width > 0,
        "the sidebar has focus but isn't shown\n{}",
        screen()
    );

    let h = &a.history;
    prop_assert_eq!(h.index.len(), h.commits.len());
    prop_assert_eq!(h.rows.len(), h.commits.len());
    for (i, c) in h.commits.iter().enumerate() {
        prop_assert_eq!(h.index.get(&c.id), Some(&i));
    }
    // While a walk runs, the selected commit may not be in the list yet.
    if !h.loading && h.error.is_none() {
        prop_assert!(
            h.selected_row().is_some(),
            "the selected commit {:?} isn't in the history\n{}",
            h.selected,
            screen()
        );
    }

    // An anchor or a selected commit that a rewrite took away goes once
    // the walk is done.
    if !h.loading
        && h.error.is_none()
        && let Some(anchor) = h.anchor
    {
        prop_assert!(
            h.index.contains_key(&anchor),
            "the commit selection starts at {anchor}, which isn't in the history\n{}",
            screen()
        );
    }
    // A comparison in the detail pane is between the ends of the selection.
    if !h.loading
        && h.error.is_none()
        && let Source::Compare { from, to } = a.detail.source
    {
        prop_assert!(
            h.compared() == Some((from, to)),
            "the detail pane compares {from} with {to}, but the history selects {:?}\n{}",
            h.compared(),
            screen()
        );
    }
    if !h.loading
        && h.error.is_none()
        && let Some(id) = h.picked.iter().find(|id| !h.index.contains_key(id))
    {
        prop_assert!(
            false,
            "commit {id} is selected, but it isn't in the history\n{}",
            screen()
        );
    }
    let rows = h.marked_rows();
    if let (Some(&lo), Some(&hi)) = (rows.first(), rows.last()) {
        prop_assert!(
            1 <= lo && hi < h.row_count(),
            "commit rows {lo} to {hi} of {} are selected\n{}",
            h.row_count(),
            screen()
        );
        prop_assert_eq!(h.marked_ends(), Some((lo, hi)));
    }

    prop_assert!(
        a.sidebar.selected < a.sidebar.rows.len(),
        "sidebar row {} of {} is selected\n{}",
        a.sidebar.selected,
        a.sidebar.rows.len(),
        screen()
    );
    Ok(())
}

/// Check that terdiff keeps to its one pane and its commands.
fn check_terdiff(ui: &Ui) -> Result<(), TestCaseError> {
    let a = &ui.app;
    let screen = || ui.screen();
    prop_assert!(
        a.focus == Focus::Detail,
        "{:?} has focus in terdiff\n{}",
        a.focus,
        screen()
    );
    prop_assert!(
        a.detail.source == Source::Paths,
        "the detail pane doesn't show the comparison\n{}",
        screen()
    );
    prop_assert!(
        a.busy.is_none() && a.planner.is_none() && a.split.is_none() && a.edit.is_none(),
        "terdiff is doing something that needs a repository\n{}",
        screen()
    );
    for (_, t) in &a.hits {
        let allowed = match t {
            Target::Button(cmd) => terdiff::allows(cmd),
            Target::DocRow(_)
            | Target::MenuItem(_)
            | Target::Checkbox(_)
            | Target::PaletteItem(_)
            | Target::InputText
            | Target::Overlay => true,
            _ => false,
        };
        prop_assert!(allowed, "{t:?} can be clicked in terdiff\n{}", screen());
    }
    Ok(())
}

/// The selected row of the list that takes the keys, if that's a menu, a
/// dialog or the planner.
fn selected_row(ui: &Ui) -> Option<Target> {
    match ui.app.overlays.last() {
        Some(Overlay::Menu(m)) => Some(Target::MenuItem(m.selected)),
        Some(Overlay::Fetch(d)) => Some(Target::Checkbox(d.selected)),
        Some(Overlay::Push(d)) => Some(Target::Checkbox(d.selected)),
        Some(Overlay::Palette {
            input,
            items,
            selected,
            ..
        }) => palette_filter(items, &input.text())
            .get(*selected)
            .map(|&i| Target::PaletteItem(i)),
        Some(_) => None,
        None => {
            let p = ui.app.planner.as_ref()?;
            Some(Target::PlannerRow(p.selected))
        }
    }
}

/// Check that the selected row is on the screen after a key moved the
/// selection from `before`. A window can be too short for any row.
fn check_moved(ui: &Ui, before: Option<&Target>) -> Result<(), TestCaseError> {
    let (Some(before), Some(after)) = (before, selected_row(ui)) else {
        return Ok(());
    };
    let same_list = |t: &Target| std::mem::discriminant(t) == std::mem::discriminant(&after);
    if *before != after && same_list(before) && ui.app.hits.iter().any(|(_, t)| same_list(t)) {
        prop_assert!(
            ui.app.hits.iter().any(|(_, t)| *t == after),
            "the selection moved to {after:?}, which isn't on the screen\n{}",
            ui.screen()
        );
    }
    Ok(())
}

/// Take the steps of a session in `ui`, and check the state after each.
fn session(
    mut ui: Ui,
    s: &Scratch,
    files: &Files,
    size: (u16, u16),
    steps: &[Step],
) -> Result<(), TestCaseError> {
    ui.term = Terminal::new(TestBackend::new(size.0, size.1)).expect("terminal");
    wait_quiet(&mut ui)?;
    check_state(&ui)?;
    for (i, step) in steps.iter().enumerate() {
        let row = selected_row(&ui);
        run_step(&mut ui, s, files, step)
            .map_err(|e| TestCaseError::fail(format!("step {i} ({step:?}): {e}")))?;
        check_state(&ui)
            .and_then(|()| match step {
                Step::Key(..) => check_moved(&ui, row.as_ref()),
                _ => Ok(()),
            })
            .map_err(|e| TestCaseError::fail(format!("after step {i} ({step:?}): {e}")))?;
    }
    // Whatever is still running has to finish cleanly too.
    wait_quiet(&mut ui)?;
    check_state(&ui)
}

fn check(case: &Case) -> Result<(), TestCaseError> {
    let s = build(&case.settings);
    session(Ui::open(&s), &s, &REPO, case.size, &case.steps)
}

fn check_sides(size: (u16, u16), steps: &[Step]) -> Result<(), TestCaseError> {
    let s = build_sides();
    let ui = Ui::terdiff(&s.file("old"), &s.file("new"));
    session(ui, &s, &SIDES, size, steps)
}

/// Run `cases` cases, unless `PROPTEST_CASES` asks for some other number.
/// `ProptestConfig::with_cases` would ignore the variable.
fn config(cases: u32) -> ProptestConfig {
    let mut config = ProptestConfig::default();
    if std::env::var_os("PROPTEST_CASES").is_none() {
        config.cases = cases;
    }
    config
}

// A session spends most of its time waiting for git, so the parts barely
// compete for the processor.
common::split_proptest! {
    config = config(64);
    parts = [part_1 part_2 part_3 part_4 part_5 part_6 part_7 part_8];

    fn random_sessions(case in case()) {
        check(&case)?;
    }
}

// terdiff runs no git, so its sessions are quicker.
common::split_proptest! {
    config = config(64);
    parts = [part_1 part_2 part_3 part_4];

    fn terdiff_sessions(case in (size(), prop::collection::vec(side_step(), 1..60))) {
        check_sides(case.0, &case.1)?;
    }
}
