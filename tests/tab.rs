//! What tergi shows on the terminal's tab: its title, and its program
//! status (OSC 7501). The first tests check what the app wants to show.
//! The last ones run the real executable on a pseudo-terminal, because
//! the main loop sends the sequences and gives the title back.

use std::path::Path;
use std::process::Command;

use bstr::{BStr, ByteSlice as _};
use crossterm::event::{KeyCode, MouseEventKind};
use rustix::process::Signal;
use tergi::app::After;
use tergi::app::cmd::Cmd;
use tergi::app::tab::DONE_AFTER;
use tergi::program_status::{State, Status};

use crate::common::Scratch;
use crate::common::pty::{Terminal, signal};
use crate::common::ui::Ui;

/// A repository with one commit, in a folder called `project`.
fn project() -> Scratch {
    let s = Scratch::in_folder(b"project");
    s.write("f.txt", "a\n");
    s.commit_all("init");
    s
}

/// Run git where it is expected to fail, such as a merge that stops at
/// conflicts.
fn git_failing(s: &Scratch, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(s.path())
        .env("GIT_EDITOR", "true")
        .args(args)
        .output()
        .expect("run git");
    assert!(!out.status.success(), "git {args:?} succeeded");
}

/// `project`, with `f.txt` changed one way on `main` and another on
/// `other`.
fn diverged() -> Scratch {
    let s = project();
    s.sh(&["checkout", "-q", "-b", "other"]);
    s.write("f.txt", "theirs\n");
    s.commit_all("theirs");
    s.sh(&["checkout", "-q", "main"]);
    s.write("f.txt", "ours\n");
    s.commit_all("ours");
    s
}

fn title(ui: &Ui) -> String {
    ui.app.title().expect("a title")
}

#[test]
fn the_title_names_the_repository_and_its_branch() {
    let s = project();
    s.write("f.txt", "b\n");
    s.commit_all("second");
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    assert_eq!(title(&ui), "tergi: project (main)");
    assert_eq!(ui.app.program_status(), Status::default());

    s.sh(&["checkout", "-q", "--detach", "HEAD~"]);
    let short = s.sh(&["rev-parse", "HEAD"])[..7].to_owned();
    ui.run_cmd(Cmd::Refresh);
    ui.wait("the detached HEAD", |u| title(u).contains("detached"));
    assert_eq!(title(&ui), format!("tergi: project (detached at {short})"));
}

#[test]
fn the_title_names_an_unborn_branch() {
    let s = Scratch::in_folder(b"project");
    s.sh(&["checkout", "-q", "-b", "start"]);
    let mut ui = Ui::open(&s);
    ui.wait_loaded(0);
    assert_eq!(title(&ui), "tergi: project (start)");
}

#[test]
fn the_title_leaves_out_control_characters() {
    let s = Scratch::in_folder(b"a\x1b]0;b\x07c");
    s.write("f.txt", "a\n");
    s.commit_all("init");
    let mut ui = Ui::open(&s);
    ui.wait_loaded(1);
    assert_eq!(title(&ui), "tergi: a ]0;b c (main)");
}

#[test]
fn a_stopped_merge_waits_for_the_user() {
    let s = diverged();
    git_failing(&s, &["merge", "-q", "other"]);
    let mut ui = Ui::open(&s);
    ui.wait_loaded(3);
    assert_eq!(title(&ui), "tergi: project (main) · merging · 1 conflict");
    assert_eq!(
        ui.app.program_status(),
        Status::new(State::Blocked, "Merge in progress. 1 file with conflicts.")
    );

    // A failure comes first, until the user has seen it.
    async fn fail() -> anyhow::Result<String> {
        anyhow::bail!("the index is locked")
    }
    ui.app.spawn_op("Continue", After::Nothing, |_, _| fail());
    ui.wait("the operation", |u| u.app.busy.is_none());
    assert_eq!(
        ui.app.program_status(),
        Status::new(State::Error, "Continue failed: the index is locked")
    );
    ui.key(KeyCode::Enter);
    assert_eq!(ui.app.program_status().state, State::Blocked);

    s.sh(&["merge", "--abort"]);
    ui.run_cmd(Cmd::Refresh);
    ui.wait("the merge to end", |u| title(u) == "tergi: project (main)");
    assert_eq!(ui.app.program_status(), Status::default());
}

#[test]
fn a_stopped_rebase_names_its_branch_and_step() {
    let s = diverged();
    s.sh(&["checkout", "-q", "other"]);
    git_failing(&s, &["rebase", "main"]);
    let mut ui = Ui::open(&s);
    ui.wait("the rebase", |u| {
        u.app.workdir.is_some() && !u.app.history.loading && title(u).contains("conflict")
    });
    assert_eq!(
        title(&ui),
        "tergi: project (other) · rebasing 1/1 · 1 conflict"
    );
    let status = ui.app.program_status();
    assert_eq!(status.state, State::Blocked);
    assert!(
        status
            .msg
            .starts_with("Rebase in progress on other (step 1 of 1)"),
        "{status:?}"
    );
    assert!(
        status.msg.ends_with(". 1 file with conflicts."),
        "{status:?}"
    );
}

#[test]
fn a_running_operation_shows_once_it_has_run_for_a_moment() {
    let s = project();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(1);
    let (go, wait) = tokio::sync::oneshot::channel::<()>();
    ui.app
        .spawn_op("Fetch", After::Nothing, |_, progress| async move {
            progress("Receiving objects:  45% (9/20), 1.20 MiB | 2.00 MiB/s".into());
            let _ = wait.await;
            Ok(String::new())
        });
    // Most operations end before they would show.
    assert_eq!(title(&ui), "tergi: project (main)");
    assert_eq!(ui.app.program_status(), Status::default());

    ui.wait("the operation to show", |u| {
        u.app.program_status().state == State::Working
    });
    assert_eq!(title(&ui), "tergi: project (main) · Fetch…");
    assert_eq!(
        ui.app.program_status(),
        Status {
            state: State::Working,
            progress: Some(45),
            msg: "Fetch: Receiving objects".into(),
        }
    );
    go.send(()).expect("the operation is waiting");
    ui.wait("the operation to end", |u| u.app.busy.is_none());
    assert_eq!(title(&ui), "tergi: project (main)");
}

#[test]
fn a_slow_operation_is_done_until_the_user_comes_back() {
    let s = project();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(1);
    ui.app.spawn_op("Push", After::Nothing, |_, _| async {
        tokio::time::sleep(DONE_AFTER).await;
        Ok("To origin\n   1234567..89abcde  main -> main\n".into())
    });
    ui.wait("the operation to end", |u| u.app.busy.is_none());
    let done = Status::new(State::Done, "Push: 1234567..89abcde  main -> main");
    assert_eq!(ui.app.program_status(), done);
    // The pointer passing over the terminal isn't the user coming back.
    ui.mouse(MouseEventKind::Moved, 10, 10);
    assert_eq!(ui.app.program_status(), done);
    ui.key(KeyCode::Down);
    assert_eq!(ui.app.program_status(), Status::default());

    // The end of a quick one isn't news.
    async fn quick() -> anyhow::Result<String> {
        Ok("done".into())
    }
    ui.app.spawn_op("Stage", After::Nothing, |_, _| quick());
    ui.wait("the operation to end", |u| u.app.busy.is_none());
    assert_eq!(ui.app.program_status(), Status::default());
}

#[test]
fn the_setting_turns_the_title_off() {
    let s = project();
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let mut ui = Ui::open_with_config(&s, Some(&path));
    ui.wait_loaded(1);
    assert!(ui.app.title().is_some());
    ui.palette("terminal's title");
    assert_eq!(ui.app.title(), None);
    assert_eq!(
        std::fs::read_to_string(&path).expect("read the config"),
        "terminal_title = false\n"
    );
}

/// What tergi did to the terminal's title.
#[derive(Debug, Clone, PartialEq, Eq)]
enum TitleEvent {
    /// `CSI 22;0 t`, which saves the title.
    Save,
    /// `CSI 23;0 t`, which brings the saved one back.
    Restore,
    /// OSC 0, which sets it.
    Set(String),
}

/// What `out` did to the title, in order.
fn title_events(out: &[u8]) -> Vec<TitleEvent> {
    let mut events = Vec::new();
    let mut i = 0;
    while i < out.len() {
        let rest = &out[i..];
        if rest.starts_with(b"\x1b[22;0t") {
            events.push(TitleEvent::Save);
            i += 7;
        } else if rest.starts_with(b"\x1b[23;0t") {
            events.push(TitleEvent::Restore);
            i += 7;
        } else if rest.starts_with(b"\x1b]0;") {
            let end = rest.find(b"\x1b\\").expect("a terminated title");
            let title = String::from_utf8(rest[4..end].to_vec()).expect("a UTF-8 title");
            events.push(TitleEvent::Set(title));
            i += end + 2;
        } else {
            i += 1;
        }
    }
    events
}

/// Split the title events into the stretches between saving the title
/// and bringing it back, and give the titles that each one set. Each
/// stretch has to end with an empty title, which tells a terminal without
/// a title stack to go back to its default, if `empty` says so.
fn stretches(events: &[TitleEvent], empty: bool) -> Vec<Vec<String>> {
    let mut all = Vec::new();
    let mut rest = events;
    while let Some((first, after)) = rest.split_first() {
        assert_eq!(*first, TitleEvent::Save, "{events:?}");
        let end = after
            .iter()
            .position(|e| *e == TitleEvent::Restore)
            .unwrap_or_else(|| panic!("the title wasn't given back: {events:?}"));
        let mut titles = Vec::new();
        for e in &after[..end] {
            match e {
                TitleEvent::Set(t) => titles.push(t.clone()),
                _ => panic!("saved twice: {events:?}"),
            }
        }
        if empty {
            assert_eq!(titles.pop().as_deref(), Some(""), "{events:?}");
        }
        assert!(titles.iter().all(|t| !t.is_empty()), "{events:?}");
        all.push(titles);
        rest = &after[end + 1..];
    }
    all
}

#[test]
fn sets_the_title_and_gives_it_back() {
    let s = project();
    let mut t = Terminal::start(&s, None);
    let pid = t.pid();
    let full = TitleEvent::Set("tergi: project (main)".into());
    let count = |out: &[u8]| title_events(out).iter().filter(|e| **e == full).count();
    t.wait_for("the title", |out| count(out) >= 1, || {});

    // Ctrl+Z gives the title back, and coming back sets it again.
    t.type_bytes(b"\x1a");
    t.wait_for(
        "the title again",
        |out| count(out) >= 2,
        || signal(pid, Signal::CONT),
    );
    t.type_bytes(b"q");
    let (status, out) = t.finish();
    assert!(status.success(), "{status}");
    let stretches = stretches(&title_events(&out), true);
    assert_eq!(stretches.len(), 2, "{stretches:?}");
    for titles in &stretches {
        assert_eq!(
            titles.last().map(String::as_str),
            Some("tergi: project (main)")
        );
    }
}

/// WezTerm has no title stack, and shows an empty title as an empty tab,
/// so it keeps tergi's title until the shell sets one.
#[test]
fn wezterm_gets_no_empty_title() {
    let s = project();
    let mut t = Terminal::start_with(&s, None, |cmd, _| {
        cmd.env("TERM_PROGRAM", "WezTerm");
    });
    t.wait_for("the title", |out| !title_events(out).is_empty(), || {});
    t.type_bytes(b"q");
    let (status, out) = t.finish();
    assert!(status.success(), "{status}");
    let stretches = stretches(&title_events(&out), false);
    assert_eq!(stretches.len(), 1, "{stretches:?}");
}

#[test]
fn no_title_when_the_setting_is_off() {
    let s = project();
    let mut t = Terminal::start_with(&s, None, |_, config: &Path| {
        let dir = config.join("tergi");
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(dir.join("config.toml"), "terminal_title = false\n").expect("write");
    });
    // The top bar names the repository once tergi has drawn.
    t.wait_for("the top bar", |out| out.find(b"project").is_some(), || {});
    t.type_bytes(b"q");
    let (status, out) = t.finish();
    assert!(status.success(), "{status}");
    assert!(title_events(&out).is_empty(), "{:?}", BStr::new(&out));
}

/// The bodies of the program status reports in `out`, and where each one
/// starts.
fn statuses(out: &[u8]) -> Vec<(usize, String)> {
    out.find_iter(b"\x1b]7501;")
        .map(|i| {
            let rest = &out[i + 7..];
            let end = rest.find(b"\x1b\\").expect("a terminated report");
            let body = String::from_utf8(rest[..end].to_vec()).expect("a UTF-8 report");
            (i, body)
        })
        .collect()
}

/// A terminal drops a blocked status when another program takes the
/// foreground, so tergi reports it again when it comes back.
#[test]
fn reports_a_stopped_merge_again_after_ctrl_z() {
    let s = diverged();
    git_failing(&s, &["merge", "-q", "other"]);
    let mut t = Terminal::start(&s, None);
    let pid = t.pid();
    let blocked = "state=blocked:app=tergi:msg=";
    t.wait_for(
        "the blocked status",
        |out| statuses(out).iter().any(|(_, s)| s.starts_with(blocked)),
        || {},
    );
    t.type_bytes(b"\x1a");
    // Giving back the title is part of giving back the terminal.
    let restore = |out: &[u8]| out.find(b"\x1b[23;0t");
    t.wait_for(
        "the blocked status again",
        |out| {
            restore(out).is_some_and(|at| {
                statuses(out)
                    .iter()
                    .any(|(i, s)| *i > at && s.starts_with(blocked))
            })
        },
        || signal(pid, Signal::CONT),
    );
    t.type_bytes(b"q");
    let (status, out) = t.finish();
    assert!(status.success(), "{status}");
    // Nothing but blocked: quitting needs no report, because the
    // terminal drops a blocked status when its program exits.
    let all = statuses(&out);
    assert!(all.iter().all(|(_, s)| s.starts_with(blocked)), "{all:?}");
}
