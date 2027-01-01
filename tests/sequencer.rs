//! Cherry-picks and reverts of several commits that stop partway, which
//! git keeps in `.git/sequencer`.

use crossterm::event::{KeyCode, MouseButton};

use tergi::app::cmd::{Cmd, Overlay};
use tergi::app::input::Target;
use tergi::git::ObjectId;
use tergi::git::cli::Git;
use tergi::git::ops;
use tergi::git::rebase::{self, Aborted, Outcome, RepoState, Sequence};

use crate::common::ui::Ui;
use crate::common::{Scratch, block_on};

/// `main`, and a branch `side` with the commits `one`, `two` and `three`,
/// where `two` conflicts with `main`. Returns the three, oldest first.
fn picks() -> (Scratch, Vec<String>) {
    let s = Scratch::new();
    s.write("f.txt", "base\n");
    s.commit_all("base");
    s.sh(&["checkout", "-q", "-b", "side"]);
    let mut ids = Vec::new();
    for n in ["one", "two", "three"] {
        if n == "two" {
            s.write("f.txt", "side\n");
        }
        s.write(&format!("{n}.txt"), "x\n");
        ids.push(s.commit_all(n));
    }
    s.sh(&["checkout", "-q", "main"]);
    s.write("f.txt", "main\n");
    s.commit_all("main");
    (s, ids)
}

/// Like `picks`, but all on `main`, so that reverting `two` conflicts.
/// Returns the three in the order to revert them, newest first.
fn reverts() -> (Scratch, Vec<String>) {
    let (s, mut ids) = picks();
    s.sh(&["checkout", "-q", "-B", "main", "side"]);
    s.write("f.txt", "main\n");
    s.commit_all("main");
    ids.reverse();
    (s, ids)
}

fn resolve(s: &Scratch) {
    s.write("f.txt", "resolved\n");
    s.sh(&["add", "-A"]);
}

#[test]
fn committing_a_conflicted_pick_by_hand_leaves_the_rest_to_continue() {
    let (s, ids) = picks();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(5);
    // Newest first, as the history lists them.
    let marked = ids
        .iter()
        .rev()
        .map(|i| ObjectId::from_hex(i.as_bytes()).expect("id"))
        .collect();
    ui.run_cmd(Cmd::CherryPickCommits(marked));
    ui.settle();
    assert!(matches!(
        ui.app.overlays.last(),
        Some(Overlay::Message { .. })
    ));
    ui.key(KeyCode::Enter);
    resolve(&s);
    ui.run_cmd(Cmd::Refresh);
    ui.wait("the resolution", |u| {
        u.screen().contains("Staged changes (2)")
    });
    ui.run_cmd(Cmd::FocusMessage);
    ui.type_text("by hand");
    ui.run_cmd(Cmd::Commit);
    ui.settle();
    assert_eq!(s.log(), ["by hand", "one", "main", "base"]);

    let screen = ui.screen();
    assert!(
        screen.contains("Cherry-pick in progress, 1 commit left to pick"),
        "{screen}"
    );
    // Git has nothing to skip now.
    let button = |cmd: Cmd| move |t: &Target| matches!(t, Target::Button(c) if *c == cmd);
    assert!(
        !ui.app.hits.iter().any(|(_, t)| button(Cmd::SkipOp)(t)),
        "{screen}"
    );
    assert!(
        !ui.app.repo_actions().iter().any(|a| a.cmd == Cmd::SkipOp),
        "the menu offers to skip"
    );

    let cont = ui.find_hit(button(Cmd::ContinueOp));
    ui.click(MouseButton::Left, cont);
    ui.settle();
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    assert_eq!(s.log(), ["three", "by hand", "one", "main", "base"]);
    ui.wait("the end", |u| !u.screen().contains("in progress"));
}

/// Cherry-pick or revert all of `ids` until it stops at `two`, resolve the
/// conflict, and commit without continuing.
async fn commit_by_hand(git: &Git, s: &Scratch, ids: &[String], revert: bool) {
    let r = if revert {
        ops::revert(git, ids).await
    } else {
        ops::cherry_pick(git, ids).await
    };
    r.expect_err("no conflict");
    let stopped = rebase::state(git).await;
    assert!(stopped.can_skip(), "{stopped:?}");
    assert_eq!(stopped, state_of(revert, Sequence::Stopped));
    resolve(s);
    ops::commit(git, "by hand", false).await.expect("commit");
}

fn state_of(revert: bool, sequence: Sequence) -> RepoState {
    if revert {
        RepoState::Revert(sequence)
    } else {
        RepoState::CherryPick(sequence)
    }
}

/// The repository for `commit_by_hand`, and the log once the conflict is
/// committed, without the commits that were there before.
fn conflicting(revert: bool) -> (Scratch, Vec<String>, [&'static str; 2]) {
    if revert {
        let (s, ids) = reverts();
        (s, ids, ["by hand", "Revert \"three\""])
    } else {
        let (s, ids) = picks();
        (s, ids, ["by hand", "one"])
    }
}

const BETWEEN: Sequence = Sequence::Between { left: 1 };

#[tokio::test]
async fn continuing_after_committing_by_hand() {
    for (revert, last) in [(false, "three"), (true, "Revert \"one\"")] {
        let (s, ids, done) = conflicting(revert);
        commit_by_hand(&s.git, &s, &ids, revert).await;
        let st = rebase::state(&s.git).await;
        assert_eq!(st, state_of(revert, BETWEEN));
        assert!(!st.can_skip());
        // Git refuses to skip here, which is why we don't offer it.
        rebase::skip_op(&s.git, &st).await.expect_err("skipped");
        let r = rebase::continue_op(&s.git, &st).await.expect("continue");
        assert_eq!(r, Outcome::Done);
        assert_eq!(s.log()[..3], [last, done[0], done[1]]);
        assert_eq!(rebase::state(&s.git).await, RepoState::Clean);
    }
}

#[tokio::test]
async fn aborting_after_committing_by_hand_keeps_the_commits() {
    for revert in [false, true] {
        let (s, ids, done) = conflicting(revert);
        commit_by_hand(&s.git, &s, &ids, revert).await;
        let st = rebase::state(&s.git).await;
        let r = rebase::abort_op(&s.git, &st).await.expect("abort");
        assert_eq!(r, Aborted::Kept);
        assert_eq!(s.log()[..2], done);
        assert_eq!(rebase::state(&s.git).await, RepoState::Clean);
    }
}

#[tokio::test]
async fn aborting_at_a_conflict_undoes_the_commits() {
    for revert in [false, true] {
        let (s, ids, _) = conflicting(revert);
        let before = s.log();
        // One commit alone has no `sequencer` folder.
        for ids in [&ids[..], &ids[1..2]] {
            let r = if revert {
                ops::revert(&s.git, ids).await
            } else {
                ops::cherry_pick(&s.git, ids).await
            };
            r.expect_err("no conflict");
            let st = rebase::state(&s.git).await;
            assert_eq!(st, state_of(revert, Sequence::Stopped));
            let r = rebase::abort_op(&s.git, &st).await.expect("abort");
            assert_eq!(r, Aborted::Undone);
            assert_eq!(s.log(), before);
        }
    }
}

/// `git reset` ends the pick that conflicted, but not the sequence, and
/// HEAD is still where git left it, so aborting undoes the picks before.
#[tokio::test]
async fn aborting_after_a_reset_undoes_the_commits() {
    let (s, ids, _) = conflicting(false);
    ops::cherry_pick(&s.git, &ids)
        .await
        .expect_err("no conflict");
    s.sh(&["reset", "-q", "--hard"]);
    let st = rebase::state(&s.git).await;
    assert_eq!(st, state_of(false, BETWEEN));
    let r = rebase::abort_op(&s.git, &st).await.expect("abort");
    assert_eq!(r, Aborted::Undone);
    assert_eq!(s.log(), ["main", "base"]);
}

/// Git deletes the sequence when the user commits its last commit.
#[tokio::test]
async fn committing_the_last_one_by_hand_ends_it() {
    for revert in [false, true] {
        let (s, ids, _) = conflicting(revert);
        commit_by_hand(&s.git, &s, &ids[..2], revert).await;
        assert_eq!(rebase::state(&s.git).await, RepoState::Clean);
        // A leftover folder with nothing to do in it means nothing.
        s.write(".git/sequencer/todo", "\n");
        assert_eq!(rebase::state(&s.git).await, RepoState::Clean);
    }
}

/// A linked worktree and a submodule have git directories of their own,
/// elsewhere.
#[tokio::test]
async fn a_sequence_in_a_linked_worktree_or_a_submodule() {
    let (s, ids, _) = conflicting(false);
    s.sh(&["worktree", "add", "-q", "--detach", "linked"]);
    let outer = Scratch::new();
    outer.sh(&[
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "--quiet",
        "add",
        s.path().to_str().expect("UTF-8"),
        "sub",
    ]);
    for (dir, main) in [
        (s.path().join("linked"), Some(&s)),
        (outer.path().join("sub"), None),
    ] {
        let git = Git::new(&dir);
        ops::cherry_pick(&git, &ids).await.expect_err("no conflict");
        std::fs::write(dir.join("f.txt"), "resolved\n").expect("write");
        git.run(&["add", "-A"]).await.expect("add");
        ops::commit(&git, "by hand", false).await.expect("commit");
        let st = rebase::state(&git).await;
        assert_eq!(st, state_of(false, BETWEEN), "{dir:?}");
        if let Some(s) = main {
            assert_eq!(rebase::state(&s.git).await, RepoState::Clean);
        }
        rebase::continue_op(&git, &st).await.expect("continue");
        let log = git.read_text(&["log", "--format=%s", "-3"]).await;
        assert_eq!(log.expect("log"), "three\nby hand\none\n");
        assert_eq!(rebase::state(&git).await, RepoState::Clean);
    }
}

/// The question that tergi is asking.
fn asked(ui: &Ui) -> String {
    match ui.app.overlays.last() {
        Some(Overlay::Confirm { body, .. }) => body.to_string(),
        _ => panic!("no question: {}", ui.screen()),
    }
}

#[test]
fn aborting_says_what_happens_to_the_commits() {
    let (s, ids) = picks();
    block_on(commit_by_hand(&s.git, &s, &ids, false));
    let mut ui = Ui::open(&s);
    ui.wait_loaded(7);
    ui.run_cmd(Cmd::AbortOp);
    let question = asked(&ui);
    assert!(
        question.contains("so the commits made so far stay"),
        "{question}"
    );
    ui.key(KeyCode::Enter);
    ui.settle();
    let screen = ui.screen();
    assert!(
        screen.contains("Aborted. The commits made so far stay."),
        "{screen}"
    );
    assert!(!screen.contains("in progress"), "{screen}");
    assert_eq!(s.log(), ["by hand", "one", "main", "base"]);

    // At a conflict, git takes the branch back.
    s.sh(&["reset", "-q", "--hard", "HEAD~2"]);
    block_on(ops::cherry_pick(&s.git, &ids)).expect_err("no conflict");
    ui.run_cmd(Cmd::Refresh);
    // The question depends on where HEAD is, which comes with the refs, and
    // those can load after the working directory.
    ui.wait("the conflict and the refs", |u| {
        u.app.idle() && u.screen().contains("Merge conflicts (1)")
    });
    ui.run_cmd(Cmd::AbortOp);
    let question = asked(&ui);
    assert!(question.contains("will be undone"), "{question}");
    ui.key(KeyCode::Enter);
    ui.settle();
    assert_eq!(s.log(), ["main", "base"]);
}

/// The subjects in the list needn't be UTF-8.
#[test]
fn a_sequence_with_a_subject_that_is_not_utf8() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join("sequencer")).expect("mkdir");
    std::fs::write(
        dir.path().join("sequencer/todo"),
        b"pick 1a2b3c4 caf\xe9\npick 2b3c4d5 two\n",
    )
    .expect("write");
    assert_eq!(
        rebase::state_in(dir.path(), None),
        RepoState::CherryPick(Sequence::Between { left: 1 })
    );
}

/// With the reftable format, `CHERRY_PICK_HEAD` and `REVERT_HEAD` aren't
/// files.
#[tokio::test]
async fn stops_in_a_reftable_repository() {
    for revert in [false, true] {
        let (s, ids, _) = conflicting(revert);
        if !s.move_to_reftable() {
            return;
        }
        assert_eq!(rebase::state(&s.git).await, RepoState::Clean);
        // A single commit, which has no `sequencer` folder.
        let two = [ids[1].clone()];
        let before = s.log();
        for abort in [true, false] {
            let r = if revert {
                ops::revert(&s.git, &two).await
            } else {
                ops::cherry_pick(&s.git, &two).await
            };
            r.expect_err("no conflict");
            let st = rebase::state(&s.git).await;
            assert_eq!(st, state_of(revert, Sequence::Stopped));
            if abort {
                rebase::abort_op(&s.git, &st).await.expect("abort");
            } else {
                resolve(&s);
                rebase::continue_op(&s.git, &st).await.expect("continue");
            }
            assert_eq!(rebase::state(&s.git).await, RepoState::Clean);
            assert_eq!(s.log().len(), before.len() + usize::from(!abort));
        }
        s.sh(&["reset", "-q", "--hard", "HEAD~"]);
        // Several commits, which git can tell apart once the user has
        // committed the one it stopped at.
        commit_by_hand(&s.git, &s, &ids, revert).await;
        let st = rebase::state(&s.git).await;
        assert_eq!(st, state_of(revert, BETWEEN));
    }
}

#[test]
fn the_banner_shows_a_pick_in_a_reftable_repository() {
    let (s, ids) = picks();
    if !s.move_to_reftable() {
        return;
    }
    let mut ui = Ui::open(&s);
    ui.wait_loaded(5);
    let two = ObjectId::from_hex(ids[1].as_bytes()).expect("id");
    ui.run_cmd(Cmd::CherryPick(two));
    ui.settle();
    ui.key(KeyCode::Enter);
    // Only git can tell that the pick stopped, so the banner comes and
    // goes when the refs have loaded, a little after the operation.
    ui.wait("the banner", |u| {
        u.screen().contains("Cherry-pick in progress")
    });
    ui.run_cmd(Cmd::AbortOp);
    ui.key(KeyCode::Enter);
    ui.settle();
    ui.wait("the banner to go", |u| !u.screen().contains("in progress"));
    assert_eq!(s.log(), ["main", "base"]);
}

/// Once the user has continued, git treats the commit made by hand as one
/// of its own.
#[tokio::test]
async fn aborting_at_a_later_conflict_undoes_a_commit_made_by_hand() {
    let (s, mut ids, _) = conflicting(false);
    s.sh(&["checkout", "-q", "side"]);
    s.write("f.txt", "side again\n");
    ids.push(s.commit_all("four"));
    s.sh(&["checkout", "-q", "main"]);
    commit_by_hand(&s.git, &s, &ids, false).await;
    let st = rebase::state(&s.git).await;
    assert_eq!(st, state_of(false, Sequence::Between { left: 2 }));
    rebase::continue_op(&s.git, &st)
        .await
        .expect_err("no conflict");
    assert_eq!(s.log(), ["three", "by hand", "one", "main", "base"]);
    let st = rebase::state(&s.git).await;
    assert_eq!(st, state_of(false, Sequence::Stopped));
    let r = rebase::abort_op(&s.git, &st).await.expect("abort");
    assert_eq!(r, Aborted::Undone);
    assert_eq!(s.log(), ["main", "base"]);
}
