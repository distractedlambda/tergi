//! A `git am` that stopped at a patch that doesn't apply.

use crossterm::event::{KeyCode, MouseButton};

use tergi::app::cmd::{Cmd, Overlay};
use tergi::app::input::Target;
use tergi::git::cli::Git;
use tergi::git::ops;
use tergi::git::rebase::{self, Aborted, Outcome, RepoState};
use tergi::program_status::State;

use crate::common::ui::Ui;
use crate::common::{Scratch, block_on};

/// `main`, and patches for the commits `one`, `two` and `three`, where
/// `two` doesn't apply. `git am` has stopped there, in `git`'s folder.
fn stopped(s: &Scratch, git: &[&str], am: &[&str]) {
    s.write("f.txt", "base\n");
    s.commit_all("base");
    s.sh(&["checkout", "-q", "-b", "side"]);
    for n in ["one", "two", "three"] {
        if n == "two" {
            s.write("f.txt", "side\n");
        }
        s.write(&format!("{n}.txt"), "x\n");
        s.commit_all(n);
    }
    let patches = s.file(".git/patches");
    let patches = patches.to_str().expect("UTF-8");
    s.sh(&["format-patch", "-q", "-o", patches, "main..side"]);
    s.sh(&["checkout", "-q", "main"]);
    s.write("f.txt", "main\n");
    s.commit_all("main");
    let mut paths: Vec<_> = std::fs::read_dir(patches)
        .expect("patches")
        .map(|e| e.expect("patch").path())
        .collect();
    paths.sort();
    let out = std::process::Command::new("git")
        .current_dir(s.path())
        .args(git)
        .arg("am")
        .args(am)
        .args(paths)
        .output()
        .expect("git am");
    assert!(!out.status.success(), "every patch applied");
}

#[test]
fn shows_what_it_is_and_skips_a_patch() {
    let s = Scratch::in_folder(b"project");
    stopped(&s, &[], &["-3"]);
    let mut ui = Ui::open(&s);
    ui.wait("the conflict", |u| {
        u.screen().contains("Merge conflicts (1)")
    });
    assert_eq!(
        ui.app.title().as_deref(),
        Some("tergi: project (main) · applying patches 2/3 · 1 conflict")
    );
    let status = ui.app.program_status();
    assert_eq!(status.state, State::Blocked);
    assert_eq!(
        status.msg,
        "git am in progress (patch 2 of 3). 1 file with conflicts."
    );
    let screen = ui.screen();
    assert!(
        screen.contains("git am in progress (patch 2 of 3)"),
        "{screen}"
    );
    let skip = ui.find_hit(|t| matches!(t, Target::Button(Cmd::SkipOp)));
    ui.click(MouseButton::Left, skip);
    ui.settle();
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    assert_eq!(s.log(), ["three", "one", "main", "base"]);
    ui.wait("the end", |u| !u.screen().contains("in progress"));
}

/// Without `-3`, a patch that doesn't apply leaves nothing in the index
/// or in the files, so there's nothing to continue with.
#[test]
fn continuing_with_nothing_staged_shows_what_git_says() {
    let s = Scratch::new();
    stopped(&s, &[], &[]);
    let mut ui = Ui::open(&s);
    ui.wait_loaded(6);
    let screen = ui.screen();
    assert!(
        screen.contains("git am in progress (patch 2 of 3)"),
        "{screen}"
    );
    ui.run_cmd(Cmd::ContinueOp);
    ui.settle();
    match ui.app.overlays.last() {
        Some(Overlay::Message { body, .. }) => {
            assert!(
                body.as_str().contains("No changes - did you forget"),
                "{body}"
            );
        }
        _ => panic!("no message: {}", ui.screen()),
    }
    ui.key(KeyCode::Enter);
    assert!(
        ui.screen().contains("git am in progress (patch 2 of 3)"),
        "{}",
        ui.screen()
    );

    s.write("f.txt", "resolved\n");
    s.sh(&["add", "f.txt"]);
    ui.run_cmd(Cmd::ContinueOp);
    ui.settle();
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    assert_eq!(s.log(), ["three", "two", "one", "main", "base"]);
    assert_eq!(block_on(rebase::state(&s.git)), RepoState::Clean);
}

const STOPPED: RepoState = RepoState::Am {
    step: Some(2),
    total: Some(3),
};

#[tokio::test]
async fn aborting_undoes_the_patches() {
    for am in [&[][..], &["-3"]] {
        let s = Scratch::new();
        stopped(&s, &[], am);
        let st = rebase::state(&s.git).await;
        assert_eq!(st, STOPPED);
        let r = rebase::abort_op(&s.git, &st).await.expect("abort");
        assert_eq!(r, Aborted::Undone);
        assert_eq!(s.log(), ["main", "base"]);
        assert_eq!(rebase::state(&s.git).await, RepoState::Clean);
    }
}

/// Git doesn't notice that the user has committed a patch, so the user
/// has to skip it, or abort, which leaves the branch alone then.
#[tokio::test]
async fn after_committing_a_patch_by_hand() {
    for skip in [true, false] {
        let s = Scratch::new();
        stopped(&s, &[], &["-3"]);
        s.write("f.txt", "resolved\n");
        s.sh(&["add", "-A"]);
        ops::commit(&s.git, "by hand", false).await.expect("commit");
        let st = rebase::state(&s.git).await;
        assert_eq!(st, STOPPED);
        let e = rebase::continue_op(&s.git, &st)
            .await
            .expect_err("continued");
        assert!(e.to_string().contains("want to skip this patch"), "{e}");
        if skip {
            let r = rebase::skip_op(&s.git, &st).await.expect("skip");
            assert_eq!(r, Outcome::Done);
            assert_eq!(s.log(), ["three", "by hand", "one", "main", "base"]);
        } else {
            let r = rebase::abort_op(&s.git, &st).await.expect("abort");
            assert_eq!(r, Aborted::Kept);
            assert_eq!(s.log(), ["by hand", "one", "main", "base"]);
        }
        assert_eq!(rebase::state(&s.git).await, RepoState::Clean);
    }
}

#[tokio::test]
async fn other_rewrites_wait_for_it() {
    let s = Scratch::new();
    stopped(&s, &[], &[]);
    let e = rebase::rebase_onto(&s.git, "side")
        .await
        .expect_err("rebased");
    assert_eq!(
        e.to_string(),
        "A git am is in progress. Continue or abort it first."
    );
}

/// A linked worktree has a git directory of its own.
#[tokio::test]
async fn in_a_linked_worktree() {
    let s = Scratch::new();
    s.write("x.txt", "x\n");
    s.commit_all("init");
    s.sh(&["worktree", "add", "-q", "--detach", "linked"]);
    s.write(".git/info/exclude", "linked\n");
    stopped(&s, &["-C", "linked"], &[]);
    let git = Git::new(s.path().join("linked"));
    let st = rebase::state(&git).await;
    assert!(matches!(st, RepoState::Am { .. }), "{st:?}");
    assert_eq!(rebase::state(&s.git).await, RepoState::Clean);
    rebase::abort_op(&git, &st).await.expect("abort");
    assert_eq!(rebase::state(&git).await, RepoState::Clean);
}

/// `git rebase --apply` keeps its state in the same folder.
#[tokio::test]
async fn an_apply_rebase_is_still_a_rebase() {
    let s = Scratch::new();
    stopped(&s, &[], &[]);
    s.sh(&["am", "--abort"]);
    s.sh(&["checkout", "-q", "side"]);
    let r = s.git.run(&["rebase", "--apply", "main"]).await;
    r.map(|_| ()).expect_err("no conflict");
    assert!(s.file(".git/rebase-apply").is_dir());
    let st = rebase::state(&s.git).await;
    assert!(
        matches!(&st, RepoState::Rebase { head_name: Some(h), .. } if h == "side"),
        "{st:?}"
    );
    rebase::skip_op(&s.git, &st).await.expect("skip");
    assert_eq!(s.log(), ["three", "one", "main", "base"]);
}
