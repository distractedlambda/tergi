use crate::common;

use std::path::PathBuf;

use common::Scratch;
use tergi::git::ObjectId;
use tergi::git::rebase::{self, Action, Outcome, Plan, RepoState};
use tergi::util::fs_path;

fn exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_terkit"))
}

fn id(s: &str) -> ObjectId {
    ObjectId::from_hex(s.as_bytes()).expect("id")
}

/// A repo with commits "one" to "four", each adding a file.
fn four() -> (Scratch, Vec<String>) {
    let s = Scratch::new();
    let mut ids = Vec::new();
    for name in ["one", "two", "three", "four"] {
        s.write(&format!("{name}.txt"), &format!("{name}\n"));
        ids.push(s.commit_all(name));
    }
    (s, ids)
}

#[tokio::test]
async fn reword_head_and_older() {
    let (s, ids) = four();
    rebase::reword(&s.git, &exe(), id(&ids[3]), "FOUR")
        .await
        .expect("reword head");
    assert_eq!(s.log(), ["FOUR", "three", "two", "one"]);
    rebase::reword(&s.git, &exe(), id(&ids[1]), "TWO\n\nbody")
        .await
        .expect("reword");
    assert_eq!(s.log(), ["FOUR", "three", "TWO", "one"]);
    assert_eq!(
        s.sh(&["log", "-1", "--format=%B", "HEAD~2"]).trim(),
        "TWO\n\nbody"
    );
}

#[tokio::test]
async fn reword_keeps_lines_starting_with_hash() {
    let (s, ids) = four();
    rebase::reword(&s.git, &exe(), id(&ids[3]), "#4 four\n\n# not a comment")
        .await
        .expect("reword head");
    rebase::reword(&s.git, &exe(), id(&ids[1]), "#2 two\n\n# not a comment")
        .await
        .expect("reword");
    assert_eq!(s.log(), ["#4 four", "three", "#2 two", "one"]);
    assert_eq!(
        s.sh(&["log", "-1", "--format=%B", "HEAD~2"]).trim(),
        "#2 two\n\n# not a comment"
    );
}

/// Git refuses an empty message, which would stop the rebase partway, and
/// it can't leave a branch with no commits.
#[tokio::test]
async fn refuses_plans_git_cannot_finish() {
    let (s, ids) = four();
    assert!(
        rebase::reword(&s.git, &exe(), id(&ids[1]), " \n\n")
            .await
            .is_err()
    );
    assert!(
        rebase::single(&s.git, &exe(), id(&ids[2]), Action::Squash("\n".into()))
            .await
            .is_err()
    );
    let mut plan = rebase::plan_from(&s.git, id(&ids[0])).await.expect("plan");
    for step in &mut plan.steps {
        step.action = Action::Drop;
    }
    assert!(rebase::run(&s.git, &plan, &exe()).await.is_err());
    assert_eq!(s.log(), ["four", "three", "two", "one"]);
    assert_eq!(rebase::state(&s.git).await, RepoState::Clean);
}

/// Git runs the message files and tergi itself by their paths, through
/// the shell. Here both paths hold bytes that aren't UTF-8: the repository
/// is in a folder named "café" in Latin-1, and tergi runs from another one.
#[tokio::test]
async fn reword_where_paths_are_not_utf8() {
    if !common::non_utf8_file_names() {
        eprintln!("skipped: this file system rejects names that aren't UTF-8");
        return;
    }
    let s = Scratch::in_folder(b"caf\xe9");
    let mut ids = Vec::new();
    for name in ["one", "two", "three"] {
        s.write(&format!("{name}.txt"), &format!("{name}\n"));
        ids.push(s.commit_all(name));
    }
    let bin = tempfile::tempdir().expect("tempdir");
    let folder = bin.path().join(fs_path(b"bin\xff"));
    std::fs::create_dir(&folder).expect("mkdir");
    let exe = folder.join("tergi");
    std::os::unix::fs::symlink(self::exe(), &exe).expect("symlink");

    rebase::reword(&s.git, &exe, id(&ids[0]), "ONE")
        .await
        .expect("reword");
    // The reword gave "three" a new id.
    let head = s.sh(&["rev-parse", "HEAD"]);
    rebase::single(
        &s.git,
        &exe,
        id(head.trim()),
        Action::Squash("two and three".into()),
    )
    .await
    .expect("squash");
    assert_eq!(s.log(), ["two and three", "ONE"]);
    assert_eq!(rebase::state(&s.git).await, RepoState::Clean);
    assert!(!s.file(".git/tergi").exists(), "message files are removed");
}

#[tokio::test]
async fn reword_root() {
    let (s, ids) = four();
    rebase::reword(&s.git, &exe(), id(&ids[0]), "ONE")
        .await
        .expect("reword root");
    assert_eq!(s.log(), ["four", "three", "two", "ONE"]);
}

#[tokio::test]
async fn drop_commit() {
    let (s, ids) = four();
    let r = rebase::single(&s.git, &exe(), id(&ids[1]), Action::Drop)
        .await
        .expect("drop");
    assert_eq!(r, Outcome::Done);
    assert_eq!(s.log(), ["four", "three", "one"]);
    assert!(!s.file("two.txt").exists());
}

#[tokio::test]
async fn fixup_and_squash_into_parent() {
    let (s, ids) = four();
    rebase::single(&s.git, &exe(), id(&ids[2]), Action::Fixup)
        .await
        .expect("fixup");
    assert_eq!(s.log(), ["four", "two", "one"]);
    let files = s.sh(&["show", "--name-only", "--format=", "HEAD~1"]);
    assert!(files.contains("three.txt") && files.contains("two.txt"));

    let head = s.sh(&["rev-parse", "HEAD"]);
    rebase::single(
        &s.git,
        &exe(),
        id(head.trim()),
        Action::Squash("two and four".into()),
    )
    .await
    .expect("squash");
    assert_eq!(s.log(), ["two and four", "one"]);
}

#[tokio::test]
async fn drop_several_commits() {
    let (s, ids) = four();
    let r = rebase::several(&s.git, &exe(), &[id(&ids[3]), id(&ids[1])], Action::Drop)
        .await
        .expect("drop");
    assert_eq!(r, Outcome::Done);
    assert_eq!(s.log(), ["three", "one"]);
    assert!(!s.file("two.txt").exists() && !s.file("four.txt").exists());
}

#[tokio::test]
async fn fixup_and_squash_several_commits() {
    let (s, ids) = four();
    let chosen = [id(&ids[3]), id(&ids[2]), id(&ids[1])];
    rebase::several(&s.git, &exe(), &chosen, Action::Fixup)
        .await
        .expect("fixup");
    assert_eq!(s.log(), ["two", "one"]);
    let files = s.sh(&["show", "--name-only", "--format=", "HEAD"]);
    assert_eq!(
        files.lines().collect::<Vec<_>>(),
        ["four.txt", "three.txt", "two.txt"]
    );

    // Down to the root, in either order.
    let (s, ids) = four();
    let chosen = [id(&ids[0]), id(&ids[1])];
    rebase::several(
        &s.git,
        &exe(),
        &chosen,
        Action::Squash("one and two".into()),
    )
    .await
    .expect("squash");
    assert_eq!(s.log(), ["four", "three", "one and two"]);
    assert_eq!(s.sh(&["rev-list", "--count", "HEAD"]).trim(), "3");
}

/// Melding commits that are apart moves the newer ones down to the
/// oldest. The commits between them keep their order.
#[tokio::test]
async fn melds_commits_that_are_apart() {
    let (s, ids) = four();
    let apart = [id(&ids[3]), id(&ids[1])];
    rebase::several(&s.git, &exe(), &apart, Action::Fixup)
        .await
        .expect("fixup");
    assert_eq!(s.log(), ["three", "two", "one"]);
    let files = s.sh(&["show", "--name-only", "--format=", "HEAD~1"]);
    assert_eq!(files.lines().collect::<Vec<_>>(), ["four.txt", "two.txt"]);

    let (s, ids) = four();
    let apart = [id(&ids[3]), id(&ids[2]), id(&ids[0])];
    rebase::several(&s.git, &exe(), &apart, Action::Squash("all but two".into()))
        .await
        .expect("squash");
    assert_eq!(s.log(), ["two", "all but two"]);
    let files = s.sh(&["show", "--name-only", "--format=", "HEAD~1"]);
    assert_eq!(
        files.lines().collect::<Vec<_>>(),
        ["four.txt", "one.txt", "three.txt"]
    );
    assert!(s.file("two.txt").exists());
}

#[tokio::test]
async fn refuses_to_meld_one_commit() {
    let (s, ids) = four();
    let e = rebase::several(&s.git, &exe(), &[id(&ids[2])], Action::Fixup).await;
    assert!(e.is_err(), "one commit has nothing to meld with");
    assert_eq!(s.log(), ["four", "three", "two", "one"]);
}

#[tokio::test]
async fn refuses_several_commits_off_the_branch() {
    let (s, ids) = four();
    s.sh(&["checkout", "-q", "-b", "side", &ids[1]]);
    s.write("side.txt", "side\n");
    let side = s.commit_all("side");
    s.sh(&["checkout", "-q", "-"]);
    for chosen in [vec![id(&side)], vec![id(&side), id(&ids[2])]] {
        let e = rebase::several(&s.git, &exe(), &chosen, Action::Drop).await;
        assert!(e.is_err(), "{chosen:?}");
    }
    assert_eq!(s.log(), ["four", "three", "two", "one"]);
}

#[tokio::test]
async fn move_commits() {
    let (s, ids) = four();
    rebase::move_commit(&s.git, &exe(), id(&ids[1]), true)
        .await
        .expect("move up");
    assert_eq!(s.log(), ["four", "two", "three", "one"]);
    let three = s.sh(&["rev-parse", "HEAD~2"]);
    rebase::move_commit(&s.git, &exe(), id(three.trim()), false)
        .await
        .expect("move down");
    assert_eq!(s.log(), ["four", "two", "one", "three"]);
}

#[tokio::test]
async fn edit_stops_and_continues() {
    let (s, ids) = four();
    let r = rebase::single(&s.git, &exe(), id(&ids[1]), Action::Edit)
        .await
        .expect("edit");
    assert_eq!(r, Outcome::Stopped);
    assert!(matches!(
        rebase::state(&s.git).await,
        RepoState::Rebase { .. }
    ));
    s.write("two.txt", "two changed\n");
    s.sh(&["commit", "-q", "-a", "--amend", "--no-edit"]);
    let r = rebase::continue_rebase(&s.git).await.expect("continue");
    assert_eq!(r, Outcome::Done);
    assert_eq!(rebase::state(&s.git).await, RepoState::Clean);
    assert_eq!(s.read("two.txt"), "two changed\n");
    assert_eq!(s.log(), ["four", "three", "two", "one"]);
}

/// Commit `name.txt` as Ann, at a fixed time, so that tests can check that
/// editing the commit keeps who wrote it.
fn commit_as_ann(s: &Scratch, name: &str) -> String {
    s.write(&format!("{name}.txt"), &format!("{name}\n"));
    s.sh(&["add", "-A"]);
    s.sh(&[
        "commit",
        "-q",
        "-m",
        name,
        "--author=Ann <ann@example.com>",
        "--date=@1000000000 +0200",
    ]);
    s.sh(&["rev-parse", "HEAD"]).trim().to_string()
}

fn author(s: &Scratch, rev: &str) -> String {
    s.sh(&["log", "-1", "--format=%an <%ae> %ad", "--date=raw", rev])
        .trim()
        .to_string()
}

fn staged(s: &Scratch) -> String {
    s.sh(&["diff", "--cached", "--name-only"])
}

#[tokio::test]
async fn edits_the_contents_of_head() {
    let (s, _) = four();
    let five = commit_as_ann(&s, "five");
    s.write("one.txt", "one changed\n");
    let (editing, message) = rebase::edit_contents(&s.git, &exe(), id(&five))
        .await
        .expect("edit contents");
    assert_eq!(message, "five");
    assert!(!editing.rebase);
    assert_eq!(rebase::state(&s.git).await, RepoState::Clean);
    assert_eq!(s.log(), ["four", "three", "two", "one"]);
    assert_eq!(staged(&s), "five.txt\n");
    // Changes that weren't in the commit stay where they were.
    assert_eq!(s.sh(&["diff", "--name-only"]), "one.txt\n");

    s.write("five.txt", "FIVE\n");
    s.sh(&["add", "five.txt"]);
    let c = rebase::commit_edited(&s.git, "FIVE", &editing)
        .await
        .expect("commit");
    assert!(c.editing.is_none() && c.outcome.is_none());
    assert_eq!(s.log(), ["FIVE", "four", "three", "two", "one"]);
    assert_eq!(s.sh(&["show", "HEAD:five.txt"]), "FIVE\n");
    assert_eq!(author(&s, "HEAD"), "Ann <ann@example.com> 1000000000 +0200");
    assert_eq!(s.read("one.txt"), "one changed\n");
}

#[tokio::test]
async fn edits_the_contents_of_an_older_commit() {
    let s = Scratch::new();
    s.write("one.txt", "one\n");
    s.commit_all("one");
    let two = commit_as_ann(&s, "two");
    s.write("three.txt", "three\n");
    s.commit_all("three");
    s.write("one.txt", "one changed\n");

    let (editing, message) = rebase::edit_contents(&s.git, &exe(), id(&two))
        .await
        .expect("edit contents");
    assert_eq!(message, "two");
    assert!(editing.rebase);
    assert!(matches!(
        rebase::state(&s.git).await,
        RepoState::Rebase { .. }
    ));
    assert_eq!(s.log(), ["one"]);
    assert_eq!(staged(&s), "two.txt\n");
    // The rebase stashed the change until it ends.
    assert_eq!(s.read("one.txt"), "one\n");

    s.write("two.txt", "TWO\n");
    s.sh(&["add", "two.txt"]);
    let c = rebase::commit_edited(&s.git, "TWO", &editing)
        .await
        .expect("commit");
    assert_eq!(c.outcome, Some(Outcome::Done));
    assert!(c.editing.is_none());
    assert_eq!(rebase::state(&s.git).await, RepoState::Clean);
    assert_eq!(s.log(), ["three", "TWO", "one"]);
    assert_eq!(s.sh(&["show", "HEAD~:two.txt"]), "TWO\n");
    assert_eq!(
        author(&s, "HEAD~"),
        "Ann <ann@example.com> 1000000000 +0200"
    );
    assert_eq!(s.read("one.txt"), "one changed\n");
}

/// Committing part of an edit leaves the rebase stopped, so that the rest
/// can go into commits of its own. That includes files the commit added,
/// which are untracked once unstaged. Untracked files from before don't
/// hold the rebase up.
#[tokio::test]
async fn splits_a_commit_by_editing_its_contents() {
    let s = Scratch::new();
    s.write("one.txt", "one\n");
    s.commit_all("one");
    s.write("a.txt", "a\n");
    s.write("b.txt", "b\n");
    let two = s.commit_all("two");
    s.write("three.txt", "three\n");
    s.commit_all("three");
    s.write("junk.txt", "junk\n");

    let (editing, _) = rebase::edit_contents(&s.git, &exe(), id(&two))
        .await
        .expect("edit contents");
    s.sh(&["reset", "-q", "--", "b.txt"]);
    let c = rebase::commit_edited(&s.git, "two a", &editing)
        .await
        .expect("commit a");
    assert_eq!(c.outcome, None);
    let editing = c.editing.expect("the edit goes on");
    assert!(matches!(
        rebase::state(&s.git).await,
        RepoState::Rebase { .. }
    ));

    s.sh(&["add", "b.txt"]);
    let c = rebase::commit_edited(&s.git, "two b", &editing)
        .await
        .expect("commit b");
    assert_eq!(c.outcome, Some(Outcome::Done));
    assert_eq!(s.log(), ["three", "two b", "two a", "one"]);
    assert_eq!(
        s.sh(&["show", "--format=", "--name-only", "HEAD~2"]),
        "a.txt\n"
    );
    assert_eq!(s.read("junk.txt"), "junk\n");
}

/// At an `edit` stop, editing HEAD's contents takes part in the rebase
/// that's already running, so committing continues it.
#[tokio::test]
async fn edits_the_contents_at_an_edit_stop() {
    let (s, ids) = four();
    let r = rebase::single(&s.git, &exe(), id(&ids[1]), Action::Edit)
        .await
        .expect("edit");
    assert_eq!(r, Outcome::Stopped);
    let (editing, message) = rebase::edit_contents(&s.git, &exe(), id(&ids[1]))
        .await
        .expect("edit contents");
    assert_eq!(message, "two");
    assert!(editing.rebase);
    let c = rebase::commit_edited(&s.git, "TWO", &editing)
        .await
        .expect("commit");
    assert_eq!(c.outcome, Some(Outcome::Done));
    assert_eq!(s.log(), ["four", "three", "TWO", "one"]);
}

/// The root commit has no parent to go back to. When it's the only
/// commit, the branch is left with none.
#[tokio::test]
async fn edits_the_contents_of_the_root_commit() {
    let s = Scratch::new();
    let root = commit_as_ann(&s, "one");
    let (editing, _) = rebase::edit_contents(&s.git, &exe(), id(&root))
        .await
        .expect("edit contents");
    assert_eq!(staged(&s), "one.txt\n");
    let c = rebase::commit_edited(&s.git, "ONE", &editing)
        .await
        .expect("commit");
    assert!(c.editing.is_none());
    assert_eq!(s.log(), ["ONE"]);
    assert_eq!(author(&s, "HEAD"), "Ann <ann@example.com> 1000000000 +0200");

    s.write("two.txt", "two\n");
    s.commit_all("two");
    let root = s.sh(&["rev-parse", "HEAD~"]);
    assert!(
        rebase::edit_contents(&s.git, &exe(), id(root.trim()))
            .await
            .is_err()
    );
    assert_eq!(rebase::state(&s.git).await, RepoState::Clean);
}

/// If HEAD moved since the edit started, a commit isn't part of it any
/// more, so it gets the user as its author.
#[tokio::test]
async fn an_edit_ends_when_head_moves() {
    let (s, _) = four();
    let five = commit_as_ann(&s, "five");
    let (editing, _) = rebase::edit_contents(&s.git, &exe(), id(&five))
        .await
        .expect("edit contents");
    s.sh(&["commit", "-q", "-m", "elsewhere"]);
    s.write("six.txt", "six\n");
    s.sh(&["add", "six.txt"]);
    let c = rebase::commit_edited(&s.git, "six", &editing)
        .await
        .expect("commit");
    assert!(c.editing.is_none());
    assert_ne!(author(&s, "HEAD"), "Ann <ann@example.com> 1000000000 +0200");
}

/// The message files are only needed while the rebase runs.
#[tokio::test]
async fn message_files_are_removed_when_the_rebase_ends() {
    let (s, ids) = four();
    let scratch = s.file(".git/tergi");
    let mut plan = rebase::plan_from(&s.git, id(&ids[1])).await.expect("plan");
    plan.steps[0].action = Action::Reword("TWO".into());
    plan.steps[1].action = Action::Edit;
    plan.steps[2].action = Action::Squash("three and four".into());
    let r = rebase::run(&s.git, &plan, &exe()).await.expect("run");
    assert_eq!(r, Outcome::Stopped);
    assert!(scratch.join("msg-2").exists(), "the squash still needs it");
    let r = rebase::continue_rebase(&s.git).await.expect("continue");
    assert_eq!(r, Outcome::Done);
    assert_eq!(s.log(), ["three and four", "TWO", "one"]);
    assert!(!scratch.exists());

    let (s, ids) = four();
    let scratch = s.file(".git/tergi");
    let mut plan = rebase::plan_from(&s.git, id(&ids[1])).await.expect("plan");
    plan.steps[0].action = Action::Edit;
    plan.steps[1].action = Action::Reword("THREE".into());
    rebase::run(&s.git, &plan, &exe()).await.expect("run");
    assert!(scratch.exists());
    rebase::abort_rebase(&s.git).await.expect("abort");
    assert!(!scratch.exists());
}

#[tokio::test]
async fn planner_style_plan() {
    let (s, ids) = four();
    let mut plan = rebase::plan_from(&s.git, id(&ids[1])).await.expect("plan");
    assert_eq!(plan.steps.len(), 3);
    // Reorder to two, four, three; squash four into two.
    plan.steps.swap(1, 2);
    plan.steps[1].action = Action::Squash("two+four".into());
    plan.steps[2].action = Action::Reword("THREE".into());
    let r = rebase::run(&s.git, &plan, &exe()).await.expect("run");
    assert_eq!(r, Outcome::Done);
    assert_eq!(s.log(), ["THREE", "two+four", "one"]);
}

#[tokio::test]
async fn autostash_keeps_local_changes() {
    let (s, ids) = four();
    s.write("one.txt", "dirty\n");
    rebase::single(&s.git, &exe(), id(&ids[2]), Action::Drop)
        .await
        .expect("drop");
    assert_eq!(s.log(), ["four", "two", "one"]);
    assert_eq!(s.read("one.txt"), "dirty\n");
}

#[tokio::test]
async fn conflict_stops_and_aborts() {
    let s = Scratch::new();
    s.write("f.txt", "a\n");
    let a = s.commit_all("a");
    s.write("f.txt", "b\n");
    s.commit_all("b");
    s.write("f.txt", "c\n");
    s.commit_all("c");
    // Dropping "b" makes "c" conflict.
    let _ = a;
    let b = s.sh(&["rev-parse", "HEAD~1"]);
    let r = rebase::single(&s.git, &exe(), id(b.trim()), Action::Drop)
        .await
        .expect("drop");
    assert_eq!(r, Outcome::Stopped);
    let st = rebase::state(&s.git).await;
    assert!(matches!(st, RepoState::Rebase { .. }));
    rebase::abort_op(&s.git, &st).await.expect("abort");
    assert_eq!(s.log(), ["c", "b", "a"]);
}

/// A reword is a pick and then an `exec` line that amends the message.
/// Skipping the pick must skip the new message too, or it would go to the
/// commit before.
#[tokio::test]
async fn skipping_a_conflicted_reword_skips_its_message() {
    let s = Scratch::new();
    s.write("f.txt", "a\n");
    let a = s.commit_all("a");
    s.write("f.txt", "b\n");
    let b = s.commit_all("b");
    s.write("f.txt", "c\n");
    s.commit_all("c");
    let mut plan = rebase::plan_from(&s.git, id(&b)).await.expect("plan");
    plan.steps[0].action = Action::Drop;
    plan.steps[1].action = Action::Reword("C".into());
    let r = rebase::run(&s.git, &plan, &exe()).await.expect("run");
    assert_eq!(r, Outcome::Stopped);
    let st = rebase::state(&s.git).await;
    let r = rebase::skip_op(&s.git, &st).await.expect("skip");
    assert_eq!(r, Outcome::Done);
    assert_eq!(s.log(), ["a"]);
    assert_eq!(s.sh(&["rev-parse", "HEAD"]).trim(), a);
}

/// A message with lines that git would take for comments.
const HASH_MESSAGE: &str = "#42 Change f\n\n# Heading\ntext";

fn commit_as_is(s: &Scratch, message: &str) -> String {
    s.sh(&["add", "-A"]);
    s.sh(&["commit", "-q", "--cleanup=verbatim", "-m", message]);
    s.sh(&["rev-parse", "HEAD"]).trim().to_string()
}

/// Run `git rebase` as from a terminal, without tergi's settings, and
/// check that it stops.
fn rebase_in_terminal(s: &Scratch, args: &[&str]) {
    let out = std::process::Command::new("git")
        .current_dir(s.path())
        .env("GIT_EDITOR", "true")
        .arg("rebase")
        .args(args)
        .output()
        .expect("run git");
    assert!(!out.status.success(), "the rebase stops");
}

fn message(s: &Scratch, rev: &str) -> String {
    s.sh(&["log", "-1", "--format=%B", rev]).trim_end().into()
}

/// When a pick conflicts, git lists the files in comments below the
/// message. They must go when the rebase continues, whatever the comments
/// start with, but lines of the message that look like comments must stay.
#[tokio::test]
async fn continuing_a_rebase_from_a_terminal_strips_only_gits_comments() {
    for (backend, settings) in [
        ("--merge", &[][..]),
        ("--merge", &[("core.commentChar", ";")]),
        ("--merge", &[("core.commentChar", "auto")]),
        // Git before 2.45 ignores this one and uses `#`.
        ("--merge", &[("core.commentString", "//")]),
        ("--merge", &[("commit.cleanup", "verbatim")]),
        ("--merge", &[("commit.cleanup", "strip")]),
        ("--merge", &[("commit.cleanup", "scissors")]),
        (
            "--merge",
            &[("commit.cleanup", "scissors"), ("core.commentChar", "%")],
        ),
        ("--apply", &[]),
        ("--apply", &[("commit.cleanup", "strip")]),
    ] {
        // The second message ends with the comments of an earlier conflict,
        // which are part of it.
        let kept = "Change f\n\n# Conflicts:\n#\tf.txt";
        for text in [HASH_MESSAGE, kept] {
            let s = Scratch::new();
            s.write("f.txt", "a\n");
            s.commit_all("a");
            s.sh(&["checkout", "-q", "-b", "side"]);
            s.write("f.txt", "side\n");
            commit_as_is(&s, text);
            s.sh(&["checkout", "-q", "main"]);
            s.write("f.txt", "main\n");
            s.commit_all("b");
            s.sh(&["checkout", "-q", "side"]);
            for (key, value) in settings {
                s.sh(&["config", key, value]);
            }
            rebase_in_terminal(&s, &[backend, "main"]);
            s.write("f.txt", "both\n");
            s.sh(&["add", "f.txt"]);
            let st = rebase::state(&s.git).await;
            let r = rebase::continue_op(&s.git, &st).await.expect("continue");
            assert_eq!(r, Outcome::Done);
            assert_eq!(message(&s, "HEAD"), text, "{backend} {settings:?}");
        }
    }
}

/// At an `edit` step git adds no comments to the message, so comments at
/// its end are the commit's own.
#[tokio::test]
async fn continuing_an_edit_step_keeps_the_message() {
    let text = "two\n\n# Conflicts:\n#\ttwo.txt";
    let (s, ids) = four();
    s.sh(&["reset", "-q", "--hard", &ids[0]]);
    s.write("two.txt", "two\n");
    commit_as_is(&s, text);
    s.write("three.txt", "three\n");
    s.commit_all("three");
    s.sh(&[
        "-c",
        "sequence.editor=sed -i.bak -e 1s/^pick/edit/",
        "rebase",
        "-q",
        "-i",
        "HEAD~2",
    ]);
    s.write("two.txt", "TWO\n");
    s.sh(&["add", "two.txt"]);
    let r = rebase::continue_rebase(&s.git).await.expect("continue");
    assert_eq!(r, Outcome::Done);
    assert_eq!(message(&s, "HEAD~"), text);
    assert_eq!(s.sh(&["show", "HEAD~:two.txt"]), "TWO\n");
}

/// A commit and three commits that `--autosquash` melds into it, where
/// `conflict` says which of the three conflicts. Each has a line that looks
/// like a comment.
fn chain(verbs: [&str; 3], conflict: usize) -> Scratch {
    let s = Scratch::new();
    s.write("f.txt", "a\n");
    s.commit_all("a");
    s.write("t.txt", "t\n");
    commit_as_is(&s, "#1 target\n\n#body");
    s.write("f.txt", "b\n");
    s.commit_all("other");
    for (i, verb) in verbs.iter().enumerate() {
        if i == conflict {
            s.write("f.txt", "c\n");
        } else {
            s.write(&format!("{i}.txt"), "x\n");
        }
        commit_as_is(&s, &format!("{verb}! #1 target\n\n#part {i}"));
    }
    s
}

/// The message of a fixup or squash that conflicts is made of all the
/// messages in its chain, between comments that start with the comment
/// character that the rebase began with. Until the chain ends, HEAD's
/// message has them too, and skipping goes on from that one.
#[tokio::test]
async fn goes_on_with_a_chain_of_fixups_from_a_terminal() {
    for verbs in [["fixup"; 3], ["squash"; 3], ["squash", "fixup", "fixup"]] {
        for conflict in 0..3 {
            for skip in [false, true] {
                let s = chain(verbs, conflict);
                s.sh(&["config", "sequence.editor", "true"]);
                rebase_in_terminal(&s, &["-i", "--autosquash", "HEAD~5"]);
                let st = rebase::state(&s.git).await;
                let r = if skip {
                    rebase::skip_op(&s.git, &st).await.expect("skip")
                } else {
                    s.write("f.txt", "a\n");
                    s.write("t.txt", "resolved\n");
                    s.sh(&["add", "-A"]);
                    rebase::continue_op(&s.git, &st).await.expect("continue")
                };
                let case = format!("{verbs:?}, conflict {conflict}, skip {skip}");
                assert_eq!(r, Outcome::Done, "{case}");
                let mut expected = "#1 target\n\n#body".to_string();
                for (i, verb) in verbs.iter().enumerate() {
                    if *verb == "squash" && !(skip && i == conflict) {
                        expected.push_str(&format!("\n\n#part {i}"));
                    }
                }
                assert_eq!(message(&s, "HEAD~"), expected, "{case}");
                assert_eq!(message(&s, "HEAD"), "other", "{case}");
                let files = s.sh(&["ls-tree", "--name-only", "HEAD~"]);
                let parts = (0..3).filter(|i| files.contains(&format!("{i}.txt")));
                assert_eq!(parts.count(), 2, "{case}");
            }
        }
    }
}

/// Go on with a stopped rebase as from a terminal, without tergi's
/// settings, and check that it finishes.
fn finish_in_terminal(s: &Scratch, how: &[&str]) {
    for args in how.split(|a| *a == "&&") {
        let out = std::process::Command::new("git")
            .current_dir(s.path())
            .env("GIT_EDITOR", "true")
            .args(args)
            .output()
            .expect("run git");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "git {args:?}: {err}");
    }
    assert!(!s.file(".git/rebase-merge").exists(), "{how:?}");
}

/// tergi's rebases have a comment character of their own. When one stops,
/// the user may go on in a terminal, where git knows nothing of it.
#[tokio::test]
async fn a_terminal_can_continue_a_rebase_that_tergi_started() {
    for settings in [
        &[][..],
        &[("core.commentChar", ";")],
        &[("core.commentChar", "auto")],
    ] {
        for how in [
            &["rebase", "--continue"][..],
            &["commit", "-q", "&&", "rebase", "--continue"],
        ] {
            let s = Scratch::new();
            s.write("f.txt", "a\n");
            s.commit_all("a");
            s.sh(&["checkout", "-q", "-b", "side"]);
            s.write("f.txt", "side\n");
            s.commit_all("Change f\n\n#42 is fixed");
            s.sh(&["checkout", "-q", "main"]);
            s.write("f.txt", "main\n");
            s.commit_all("b");
            s.sh(&["checkout", "-q", "side"]);
            for (key, value) in settings {
                s.sh(&["config", key, value]);
            }
            let r = rebase::rebase_onto(&s.git, "refs/heads/main").await;
            assert_eq!(r.expect("rebase"), Outcome::Stopped);
            s.write("f.txt", "both\n");
            s.sh(&["add", "f.txt"]);
            finish_in_terminal(&s, how);
            let text = message(&s, "HEAD");
            // Git itself may strip the second line, which looks like a
            // comment.
            assert!(
                ["Change f", "Change f\n\n#42 is fixed"].contains(&text.as_str()),
                "{settings:?} {how:?}: {text:?}"
            );
        }
    }
}

/// The plan that melds all but the last commit of `chain` into its target.
async fn fixup_chain(s: &Scratch) -> Plan {
    let target = s.sh(&["rev-parse", "HEAD~4"]);
    let mut plan = rebase::plan_from(&s.git, id(target.trim()))
        .await
        .expect("plan");
    let other = plan.steps.remove(1);
    plan.steps.push(other);
    for step in &mut plan.steps[1..4] {
        step.action = Action::Fixup;
    }
    plan
}

/// Like `chain`, for `fixup_chain`, but with the given messages for the
/// target and for each fixup.
fn chain_of(target: &str, fixup: &str, conflict: usize) -> Scratch {
    let s = Scratch::new();
    s.write("f.txt", "a\n");
    s.commit_all("a");
    s.write("t.txt", "t\n");
    commit_as_is(&s, target);
    s.write("f.txt", "b\n");
    s.commit_all("other");
    for i in 0..3 {
        if i == conflict {
            s.write("f.txt", "c\n");
        } else {
            s.write(&format!("{i}.txt"), "x\n");
        }
        commit_as_is(&s, fixup);
    }
    s
}

fn resolve_chain(s: &Scratch) {
    s.write("f.txt", "a\n");
    s.write("t.txt", "resolved\n");
    s.sh(&["add", "-A"]);
}

#[tokio::test]
async fn a_terminal_can_continue_a_chain_of_fixups_that_tergi_started() {
    for comment in ["#", ";"] {
        for conflict in 0..3 {
            let s = chain_of("Target\n\nbody", "More\n\nof it", conflict);
            s.sh(&["config", "core.commentChar", comment]);
            let plan = fixup_chain(&s).await;
            let r = rebase::run(&s.git, &plan, &exe()).await.expect("run");
            assert_eq!(r, Outcome::Stopped);
            resolve_chain(&s);
            finish_in_terminal(&s, &["rebase", "--continue"]);
            let case = format!("{comment}, conflict {conflict}");
            assert_eq!(message(&s, "HEAD~"), "Target\n\nbody", "{case}");
            assert_eq!(message(&s, "HEAD"), "other", "{case}");
        }
    }
}

/// When tergi itself goes on, the messages are as they were, so that the
/// user's own lines can be told from git's comments.
#[tokio::test]
async fn continuing_a_chain_of_fixups_keeps_lines_that_look_like_comments() {
    for conflict in 0..3 {
        let s = chain_of(HASH_MESSAGE, "# More\n\n# of it", conflict);
        let plan = fixup_chain(&s).await;
        let r = rebase::run(&s.git, &plan, &exe()).await.expect("run");
        assert_eq!(r, Outcome::Stopped);
        resolve_chain(&s);
        let st = rebase::state(&s.git).await;
        let r = rebase::continue_op(&s.git, &st).await.expect("continue");
        assert_eq!(r, Outcome::Done);
        assert_eq!(message(&s, "HEAD~"), HASH_MESSAGE, "conflict {conflict}");
    }
}

/// `fixup_staged_into` commits the staged changes before it rebases.
/// Aborting must stage them again rather than leave that commit.
#[tokio::test]
async fn aborting_a_staged_fixup_stages_the_changes_again() {
    let s = Scratch::new();
    s.write("f.txt", "a\n");
    let a = s.commit_all("a");
    s.write("f.txt", "b\n");
    let b = s.commit_all("b");
    s.write("f.txt", "x\n");
    s.sh(&["add", "f.txt"]);
    let r = rebase::fixup_staged_into(&s.git, &exe(), id(&a))
        .await
        .expect("fixup");
    assert_eq!(r, Outcome::Stopped);
    let st = rebase::state(&s.git).await;
    rebase::abort_op(&s.git, &st).await.expect("abort");
    assert_eq!(rebase::state(&s.git).await, RepoState::Clean);
    assert_eq!(s.sh(&["rev-parse", "HEAD"]).trim(), b);
    assert_eq!(s.index("f.txt"), "x\n");
    assert_eq!(s.read("f.txt"), "x\n");
}

#[tokio::test]
async fn fixup_staged_changes() {
    let (s, ids) = four();
    s.write("two.txt", "two fixed\n");
    s.sh(&["add", "two.txt"]);
    rebase::fixup_staged_into(&s.git, &exe(), id(&ids[1]))
        .await
        .expect("fixup staged");
    assert_eq!(s.log(), ["four", "three", "two", "one"]);
    assert_eq!(s.sh(&["show", "HEAD~2:two.txt"]), "two fixed\n");
}

/// Make a commit that adds `name`.txt and has `message`.
fn add(s: &Scratch, name: &str, message: &str) -> String {
    s.write(&format!("{name}.txt"), &format!("{name}\n"));
    s.commit_all(message)
}

/// The target's subject may itself start with `fixup! `, and nobody asked
/// to meld the other commits that do.
#[tokio::test]
async fn a_staged_fixup_leaves_other_fixup_commits_alone() {
    for target in ["two", "fixup! two", "fixup! three"] {
        let s = Scratch::new();
        add(&s, "one", "one");
        add(&s, "two", "two");
        add(&s, "three", "three");
        add(&s, "fix-two", "fixup! two");
        add(&s, "fix-three", "fixup! three");
        add(&s, "squash", "squash! two");
        add(&s, "four", "four");
        let before = s.log();
        let row = before.iter().position(|l| l == target).expect("target");
        let rev = s.sh(&["rev-parse", &format!("HEAD~{row}")]);
        s.write("staged.txt", "staged\n");
        s.sh(&["add", "staged.txt"]);
        let r = rebase::fixup_staged_into(&s.git, &exe(), id(rev.trim()))
            .await
            .expect("fixup staged");
        assert_eq!(r, Outcome::Done);
        assert_eq!(s.log(), before, "{target}");
        let changed = |row: usize| {
            s.sh(&["show", "--format=", "--name-only", &format!("HEAD~{row}")])
                .contains("staged.txt")
        };
        assert!(changed(row), "{target}");
        assert!(!changed(row + 1), "{target}");
        assert_eq!(staged(&s), "");
    }
}

/// When git can't start the rebase, here because it can't run tergi to
/// edit the todo list, the changes stay staged.
#[tokio::test]
async fn a_staged_fixup_that_cannot_start_is_undone() {
    let (s, ids) = four();
    s.write("two.txt", "two fixed\n");
    s.sh(&["add", "two.txt"]);
    let missing = s.file("no-such-tergi");
    assert!(
        rebase::fixup_staged_into(&s.git, &missing, id(&ids[1]))
            .await
            .is_err()
    );
    assert_eq!(rebase::state(&s.git).await, RepoState::Clean);
    assert_eq!(s.sh(&["rev-parse", "HEAD"]).trim(), ids[3]);
    assert_eq!(staged(&s), "two.txt\n");
}

/// With `rebase.updateRefs`, git moves the other branches in the range to
/// the new commits. Each has to stay at the commit it was at, together with
/// what is melded into that.
#[tokio::test]
async fn rewriting_moves_the_branches_in_the_range() {
    for abbreviate in ["false", "true"] {
        let (s, ids) = four();
        s.sh(&["config", "rebase.updateRefs", "true"]);
        s.sh(&["config", "rebase.abbreviateCommands", abbreviate]);
        s.sh(&["branch", "at-two", &ids[1]]);
        s.sh(&["branch", "at-three", &ids[2]]);
        s.sh(&["branch", "at-four", &ids[3]]);
        s.write("two.txt", "two fixed\n");
        s.sh(&["add", "two.txt"]);
        rebase::fixup_staged_into(&s.git, &exe(), id(&ids[1]))
            .await
            .expect("fixup staged");
        let all = |revs: [&str; 3]| s.sh(&[&["rev-parse"], &revs[..]].concat());
        assert_eq!(
            all(["at-two", "at-three", "at-four"]),
            all(["HEAD~2", "HEAD~", "HEAD"])
        );
        assert_eq!(s.sh(&["show", "at-two:two.txt"]), "two fixed\n");

        let two = s.sh(&["rev-parse", "HEAD~2"]);
        rebase::reword(&s.git, &exe(), id(two.trim()), "TWO")
            .await
            .expect("reword");
        assert_eq!(s.log(), ["four", "three", "TWO", "one"]);
        assert_eq!(
            all(["at-two", "at-three", "at-four"]),
            all(["HEAD~2", "HEAD~", "HEAD"])
        );

        // "two" and "four" become one commit, and "three" comes after it.
        let (two, four) = (s.sh(&["rev-parse", "HEAD~2"]), s.sh(&["rev-parse", "HEAD"]));
        rebase::several(
            &s.git,
            &exe(),
            &[id(four.trim()), id(two.trim())],
            Action::Fixup,
        )
        .await
        .expect("meld");
        assert_eq!(s.log(), ["three", "TWO", "one"]);
        assert_eq!(
            all(["at-two", "at-three", "at-four"]),
            all(["HEAD~", "HEAD", "HEAD~"])
        );

        // Branches at a commit that is dropped go to the one before it.
        let two = s.sh(&["rev-parse", "HEAD~"]);
        rebase::single(&s.git, &exe(), id(two.trim()), Action::Drop)
            .await
            .expect("drop");
        assert_eq!(s.log(), ["three", "one"]);
        assert_eq!(
            all(["at-two", "at-three", "at-four"]),
            all(["HEAD~", "HEAD", "HEAD~"])
        );
    }
}

#[tokio::test]
async fn refuses_merges_in_range() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    let base = s.commit_all("base");
    s.sh(&["checkout", "-q", "-b", "side"]);
    s.write("b.txt", "b\n");
    s.commit_all("side");
    s.sh(&["checkout", "-q", "main"]);
    s.write("c.txt", "c\n");
    s.commit_all("main");
    s.sh(&["merge", "-q", "--no-edit", "side"]);
    let main_commit = s.sh(&["rev-parse", "HEAD^1"]);
    let _ = base;
    assert!(
        rebase::plan_from(&s.git, id(main_commit.trim()))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn refuses_to_start_during_another_rebase() {
    let (s, ids) = four();
    let r = rebase::single(&s.git, &exe(), id(&ids[1]), Action::Edit)
        .await
        .expect("edit");
    assert_eq!(r, Outcome::Stopped);
    let head = s.sh(&["rev-parse", "HEAD"]);

    // A second rebase can't start, and saying it "stopped" would be wrong.
    assert!(
        rebase::single(&s.git, &exe(), id(&ids[0]), Action::Edit)
            .await
            .is_err()
    );
    assert!(rebase::rebase_onto(&s.git, "main").await.is_err());
    // This one would otherwise leave a fixup commit behind.
    s.write("one.txt", "one more\n");
    s.sh(&["add", "-A"]);
    assert!(
        rebase::fixup_staged_into(&s.git, &exe(), id(&ids[0]))
            .await
            .is_err()
    );
    assert_eq!(s.sh(&["rev-parse", "HEAD"]), head);
    assert_eq!(s.sh(&["diff", "--cached", "--name-only"]).trim(), "one.txt");
}

#[tokio::test]
async fn rebase_onto_a_branch_that_looks_like_an_option() {
    let (s, ids) = four();
    s.sh(&["checkout", "-q", "-b", "side", &ids[2]]);
    s.write("side.txt", "side\n");
    let side = s.commit_all("side");
    s.sh(&["checkout", "-q", "main"]);
    // As an option, this would add an exec line after each commit.
    let name = "--exec=touch${IFS}marker";
    s.sh(&["update-ref", &format!("refs/heads/{name}"), &side]);
    let outcome = rebase::rebase_onto(&s.git, name).await.expect("rebase");
    assert_eq!(outcome, Outcome::Done);
    assert_eq!(s.log(), ["four", "side", "three", "two", "one"]);
    assert!(!s.file("marker").exists());
}

/// With `rebase.autoSquash`, git's own todo list has `fixup -C <id>` for an
/// `amend!` commit. The plan keeps the commit as it is.
#[tokio::test]
async fn amend_commits_with_autosquash() {
    let (s, ids) = four();
    s.sh(&["config", "rebase.autoSquash", "true"]);
    let amend = format!("--fixup=amend:{}", ids[2]);
    s.sh(&["commit", "-q", "--allow-empty", &amend]);
    s.sh(&["commit", "-q", "--allow-empty", "--fixup", &ids[3]]);
    rebase::reword(&s.git, &exe(), id(&ids[1]), "TWO")
        .await
        .expect("reword");
    assert_eq!(
        s.log(),
        ["fixup! four", "amend! three", "four", "three", "TWO", "one"]
    );
}
