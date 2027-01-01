//! Operations on scratch repositories that have gone wrong before.

use crate::common;

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::PermissionsExt as _;

use bstr::BString;
use common::Scratch;
use tergi::git::ObjectId;
use tergi::git::cli::RunOpts;
use tergi::git::commit;
use tergi::git::log;
use tergi::git::ops::{self, ApplyMode, apply_lines};
use tergi::git::rebase::{self, RepoState};
use tergi::git::refs::Refs;
use tergi::git::status::Status;
use tergi::git::workdir::Workdir;
use tergi::util::Generation;

#[tokio::test]
async fn message_lines_starting_with_hash() {
    let s = Scratch::new();
    s.write("f.txt", "a\n");
    s.sh(&["add", "-A"]);
    ops::commit(&s.git, "#42 fix it\n\n# Heading\ntext\n", false)
        .await
        .expect("commit");
    assert_eq!(
        s.sh(&["log", "-1", "--format=%B"]).trim(),
        "#42 fix it\n\n# Heading\ntext"
    );
}

/// tergi reads messages as UTF-8, so they have to come out that way
/// whatever the user set. Otherwise rewording would put replacement
/// characters into the message.
#[tokio::test]
async fn messages_with_another_log_encoding() {
    let s = Scratch::new();
    s.write("f.txt", "a\n");
    s.commit_all("café");
    s.sh(&["config", "i18n.logOutputEncoding", "ISO-8859-1"]);
    let msg = ops::commit_message(&s.git, "HEAD").await.expect("message");
    assert_eq!(msg, "café");
}

/// With `log.showSignature`, `git log` and `git stash list` print what gpg
/// says about a signature before the commit. None of that may end up in a
/// message, a name or a stash's id. A fake gpg stands in for the real one,
/// so that the test needs no key.
#[tokio::test]
async fn signature_checks_stay_out_of_what_tergi_reads() {
    let s = Scratch::new();
    let gpg = s.file(".git/fake-gpg");
    std::fs::write(
        &gpg,
        r#"#!/bin/sh
case "$*" in
*--verify*)
    echo "gpg: Good signature from Ann" >&2
    echo "[GNUPG:] GOODSIG 0123456789ABCDEF Ann"
    ;;
*)
    cat >/dev/null
    printf '\n[GNUPG:] SIG_CREATED ' >&2
    echo "-----BEGIN PGP SIGNATURE-----"
    echo "-----END PGP SIGNATURE-----"
    ;;
esac
"#,
    )
    .expect("write");
    std::fs::set_permissions(&gpg, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    s.sh(&["config", "gpg.program", gpg.to_str().expect("UTF-8")]);
    s.sh(&["config", "commit.gpgSign", "true"]);
    s.sh(&["config", "log.showSignature", "true"]);
    s.write("f.txt", "one\n");
    s.commit_all("one");
    s.write("f.txt", "two\n");
    let two = s.commit_all("two");
    assert!(
        s.sh(&["log", "-1", "--format=%s"])
            .contains("Good signature"),
        "git shows the signature"
    );

    let message = ops::commit_message(&s.git, "HEAD").await.expect("message");
    assert_eq!(message, "two");

    // Git doesn't sign the stashes it makes, but `git stash store` takes
    // any merge commit, signed or not.
    let tree = ["commit-tree", "-S", "-p", "HEAD", "-p", "HEAD~"];
    let stash = s.sh(&[&tree[..], &["-m", "wip", "HEAD^{tree}"]].concat());
    s.sh(&["stash", "store", "-m", "wip", stash.trim()]);
    let refs = Refs::load(&s.git).await.expect("refs");
    let stashes: Vec<String> = refs.stashes.iter().map(|x| x.id.to_string()).collect();
    assert_eq!(stashes, [stash.trim()]);
    ops::stash_drop(&s.git, refs.stashes[0].id)
        .await
        .expect("drop the stash");

    let two = ObjectId::from_hex(two.as_bytes()).expect("id");
    let exe = std::path::Path::new(env!("CARGO_BIN_EXE_terkit"));
    let (editing, message) = rebase::edit_contents(&s.git, exe, two)
        .await
        .expect("edit contents");
    assert_eq!(message, "two");
    rebase::commit_edited(&s.git, &message, &editing)
        .await
        .expect("commit");
    let all = ["log", "--no-show-signature", "--format=%an: %s"];
    assert_eq!(s.sh(&all), "Test User: two\nTest User: one\n");
}

#[tokio::test]
async fn paths_that_look_like_patterns() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    s.write("[ab].txt", "x\n");
    s.commit_all("init");
    s.write("a.txt", "a2\n");
    s.write("[ab].txt", "x2\n");
    ops::stage_paths(&s.git, &["[ab].txt"])
        .await
        .expect("stage");
    assert_eq!(
        s.sh(&["diff", "--cached", "--name-only"]).trim(),
        "[ab].txt"
    );
    ops::unstage_paths(&s.git, &["[ab].txt"], true)
        .await
        .expect("unstage");
    assert_eq!(s.sh(&["diff", "--cached", "--name-only"]).trim(), "");
    ops::discard_paths(&s.git, &["[ab].txt"])
        .await
        .expect("discard");
    assert_eq!(s.read("a.txt"), "a2\n");
    assert_eq!(s.read("[ab].txt"), "x\n");

    s.write("b.txt", "new\n");
    s.write("[b].txt", "new\n");
    ops::delete_untracked(&s.git, &["[b].txt"])
        .await
        .expect("clean");
    assert!(s.file("b.txt").exists());
    assert!(!s.file("[b].txt").exists());

    s.write(":colon", "new\n");
    ops::stage_paths(&s.git, &[":colon"])
        .await
        .expect("stage colon");
    assert!(
        s.sh(&["diff", "--cached", "--name-only"])
            .contains(":colon")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn untracked_executable_and_symlink() {
    let s = Scratch::new();
    s.write("base", "x\n");
    s.commit_all("init");
    s.write("run.sh", "#!/bin/sh\necho hi\n");
    std::fs::set_permissions(s.file("run.sh"), std::fs::Permissions::from_mode(0o755))
        .expect("chmod");
    std::os::unix::fs::symlink("base", s.file("link")).expect("symlink");
    let wd = Workdir::load(&s.git, 3, 100_000).await.expect("load");
    for f in &wd.untracked {
        apply_lines(&s.git, f, ApplyMode::Stage, &|_, _| true)
            .await
            .expect("stage");
    }
    let ls = s.sh(&["ls-files", "-s"]);
    assert!(
        ls.lines()
            .any(|l| l.starts_with("100755") && l.ends_with("run.sh")),
        "{ls}"
    );
    assert!(
        ls.lines()
            .any(|l| l.starts_with("120000") && l.ends_with("link")),
        "{ls}"
    );
    assert_eq!(
        s.sh(&["status", "--porcelain"]).trim(),
        "A  link\nA  run.sh"
    );
}

#[tokio::test]
async fn take_side_when_one_side_deleted() {
    let s = Scratch::new();
    s.write("f.txt", "a\n");
    s.write("g.txt", "a\n");
    s.commit_all("init");
    s.sh(&["checkout", "-q", "-b", "other"]);
    s.sh(&["rm", "-q", "f.txt"]);
    s.write("g.txt", "theirs\n");
    s.commit_all("delete f");
    s.sh(&["checkout", "-q", "main"]);
    s.write("f.txt", "ours\n");
    s.sh(&["rm", "-q", "g.txt"]);
    s.commit_all("change f");
    assert!(s.git.run(&["merge", "other"]).await.is_err());
    // f.txt: we changed it, they deleted it. g.txt is the other way round.
    ops::take_side(&s.git, b"f.txt", false)
        .await
        .expect("theirs deletes f");
    assert!(!s.file("f.txt").exists());
    ops::take_side(&s.git, b"g.txt", false)
        .await
        .expect("theirs keeps g");
    assert_eq!(s.read("g.txt"), "theirs\n");
    assert_eq!(
        s.sh(&["status", "--porcelain"]).trim(),
        "D  f.txt\nA  g.txt"
    );
}

/// Stashing one file refuses what git couldn't stash, and leaves
/// everything as it was.
#[tokio::test]
async fn stash_file_refuses_conflicts_and_empty_repositories() {
    let s = Scratch::new();
    s.write("new.txt", "new\n");
    let err = ops::stash_file(&s.git, &["new.txt"], "").await;
    assert!(err.is_err(), "stashed before the first commit");
    assert!(s.file("new.txt").exists());

    s.write("f.txt", "a\n");
    s.commit_all("init");
    s.sh(&["checkout", "-q", "-b", "other"]);
    s.write("f.txt", "theirs\n");
    s.commit_all("theirs");
    s.sh(&["checkout", "-q", "main"]);
    s.write("f.txt", "ours\n");
    s.commit_all("ours");
    assert!(s.git.run(&["merge", "other"]).await.is_err());
    let err = ops::stash_file(&s.git, &["f.txt"], "").await;
    assert!(err.is_err(), "stashed a conflicted file");
    assert_eq!(s.sh(&["stash", "list"]), "");
    assert_eq!(s.sh(&["status", "--porcelain"]).trim(), "UU f.txt");
}

#[tokio::test]
async fn staged_files_before_the_first_commit() {
    let s = Scratch::new();
    s.write("a.txt", "one\ntwo\n");
    s.sh(&["add", "-A"]);
    let wd = Workdir::load(&s.git, 3, 100_000).await.expect("load");
    assert_eq!(wd.staged.len(), 1);
    assert_eq!(wd.staged[0].line_count(), 2);
    apply_lines(&s.git, &wd.staged[0], ApplyMode::Unstage, &|_, l| l == 1)
        .await
        .expect("unstage");
    assert_eq!(s.index("a.txt"), "one\n");
    ops::unstage_paths(&s.git, &["a.txt"], false)
        .await
        .expect("unstage");
    assert_eq!(s.sh(&["status", "--porcelain"]).trim(), "?? a.txt");
}

#[tokio::test]
async fn stash_actions_follow_the_stash_when_others_are_added() {
    let s = Scratch::new();
    s.write("f.txt", "a\n");
    s.commit_all("init");
    s.write("f.txt", "one\n");
    s.sh(&["stash", "push", "-m", "one"]);
    s.write("f.txt", "two\n");
    s.sh(&["stash", "push", "-m", "two"]);
    let one =
        ObjectId::from_hex(s.sh(&["rev-parse", "stash@{1}"]).trim().as_bytes()).expect("stash id");

    // Another stash pushes "one" down to stash@{2}.
    s.write("f.txt", "three\n");
    s.sh(&["stash", "push", "-m", "three"]);

    ops::stash_apply(&s.git, one, false).await.expect("apply");
    assert_eq!(s.read("f.txt"), "one\n");
    s.sh(&["checkout", "--", "f.txt"]);

    ops::stash_drop(&s.git, one).await.expect("drop");
    let left = s.sh(&["stash", "list", "--format=%gs"]);
    assert_eq!(
        left.lines().collect::<Vec<_>>(),
        ["On main: three", "On main: two"]
    );

    assert!(ops::stash_drop(&s.git, one).await.is_err());
}

/// The untracked files of a stash live in its third parent, not in the
/// diff against the first one.
#[test]
fn a_stash_shows_its_untracked_files() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    s.commit_all("init");
    s.write("a.txt", "changed\n");
    s.write("b.txt", "staged\n");
    s.sh(&["add", "b.txt"]);
    s.write("c.txt", "untracked\n");
    s.write("dir/d.txt", "deep\n");
    s.sh(&["stash", "push", "-q", "--include-untracked"]);
    let load = |rev: &str| {
        let id = ObjectId::from_hex(s.sh(&["rev-parse", rev]).trim().as_bytes()).expect("id");
        common::block_on(commit::load(&s.git, id, 3, usize::MAX)).expect("load")
    };
    let files = |c: &commit::CommitDetail| -> Vec<(char, String)> {
        c.files
            .iter()
            .map(|f| (f.status.letter(), f.path().to_string()))
            .collect()
    };

    let c = load("stash@{0}");
    assert_eq!(
        files(&c),
        [
            ('M', "a.txt".to_string()),
            ('A', "b.txt".to_string()),
            ('?', "c.txt".to_string()),
            ('?', "dir/d.txt".to_string()),
        ]
    );
    assert_eq!(c.texts[2].new.as_deref(), Some("untracked\n"));

    // A stash without untracked files has only two parents.
    s.sh(&["stash", "pop", "-q"]);
    s.sh(&["stash", "push", "-q"]);
    let c = load("stash@{0}");
    assert_eq!(
        files(&c),
        [('M', "a.txt".to_string()), ('A', "b.txt".to_string())]
    );
}

/// Git pairs up empty files as renames.
#[test]
fn an_empty_file_can_be_renamed() {
    let s = Scratch::new();
    s.write("a.txt", "");
    s.commit_all("init");
    s.sh(&["mv", "a.txt", "b.txt"]);
    let head = s.commit_all("move");
    let id = ObjectId::from_hex(head.as_bytes()).expect("id");
    let c = common::block_on(commit::load(&s.git, id, 3, usize::MAX)).expect("load");
    let files: Vec<_> = c
        .files
        .iter()
        .map(|f| (f.status.letter(), f.old_path.clone(), f.new_path.clone()))
        .collect();
    assert_eq!(files, [('R', Some("a.txt".into()), Some("b.txt".into()))]);

    // Turning renames off in the config still works, once the app has
    // refreshed.
    s.sh(&["config", "diff.renames", "false"]);
    s.git.stop_processes();
    let c = common::block_on(commit::load(&s.git, id, 3, usize::MAX)).expect("load");
    let letters: Vec<char> = c.files.iter().map(|f| f.status.letter()).collect();
    assert_eq!(letters, ['D', 'A']);
}

/// With `diff.renames = copies`, git looks for the source of a copy among
/// the old versions of the files that the commit changed. The changed
/// file shows up too.
#[test]
fn a_copy_of_a_changed_file() {
    let s = Scratch::new();
    let old = "one\ntwo\nthree\nfour\nfive\n";
    s.write("a.txt", old);
    s.commit_all("init");
    s.write("a.txt", "changed\n");
    s.write("b.txt", old);
    let head = s.commit_all("copy");
    s.sh(&["config", "diff.renames", "copies"]);
    let id = ObjectId::from_hex(head.as_bytes()).expect("id");
    let c = common::block_on(commit::load(&s.git, id, 3, usize::MAX)).expect("load");
    let files: Vec<_> = c
        .files
        .iter()
        .map(|f| (f.status.letter(), f.old_path.clone(), f.new_path.clone()))
        .collect();
    assert_eq!(
        files,
        [
            ('M', Some("a.txt".into()), Some("a.txt".into())),
            ('C', Some("a.txt".into()), Some("b.txt".into())),
        ]
    );
    // The copy is diffed against the old `a.txt`, which it equals.
    assert!(c.files[1].hunks.is_empty());
}

/// `commit::load` keeps git running between loads. It still sees
/// commits made after git started, and it sees a config change once
/// the processes are stopped, which the app does on every refresh.
#[tokio::test]
async fn commit_loads_keep_git_running() {
    let s = Scratch::new();
    s.write("a.txt", "one\ntwo\nthree\n");
    s.commit_all("init");
    s.sh(&["mv", "a.txt", "b.txt"]);
    let moved = ObjectId::from_hex(s.commit_all("move").as_bytes()).expect("id");
    let letters = |c: &commit::CommitDetail| -> Vec<char> {
        c.files.iter().map(|f| f.status.letter()).collect()
    };
    let c = commit::load(&s.git, moved, 3, usize::MAX)
        .await
        .expect("load");
    assert_eq!(letters(&c), ['R']);

    s.write("c.txt", "new\n");
    let later = ObjectId::from_hex(s.commit_all("later").as_bytes()).expect("id");
    let c = commit::load(&s.git, later, 3, usize::MAX)
        .await
        .expect("load");
    assert_eq!(letters(&c), ['A']);
    assert_eq!(c.parents, [moved]);

    // The running git read the config before this change.
    s.sh(&["config", "diff.renames", "false"]);
    let c = commit::load(&s.git, moved, 3, usize::MAX)
        .await
        .expect("load");
    assert_eq!(letters(&c), ['R']);
    s.git.stop_processes();
    let c = commit::load(&s.git, moved, 3, usize::MAX)
        .await
        .expect("load");
    assert_eq!(letters(&c), ['D', 'A']);
}

/// In a shallow clone, the oldest commit has parents in its object that
/// the clone doesn't have. Git treats it as a root commit, and so do we.
#[test]
fn a_shallow_commit_shows_as_a_root() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    s.commit_all("one");
    s.write("b.txt", "b\n");
    let head = s.commit_all("two");
    let clone = tempfile::tempdir().expect("tempdir");
    let url = format!("file://{}", s.path().display());
    let dest = clone.path().to_str().expect("utf-8");
    s.sh(&["clone", "-q", "--depth=1", &url, dest]);
    let git = tergi::git::cli::Git::new(clone.path());
    let id = ObjectId::from_hex(head.as_bytes()).expect("id");
    let c = common::block_on(commit::load(&git, id, 3, usize::MAX)).expect("load");
    assert!(c.parents.is_empty());
    let files: Vec<_> = c
        .files
        .iter()
        .map(|f| (f.status.letter(), f.path().to_string()))
        .collect();
    assert_eq!(
        files,
        [('A', "a.txt".to_string()), ('A', "b.txt".to_string())]
    );
}

/// A load that is dropped halfway leaves an answer from git unread. The
/// next load mustn't read it as its own.
#[tokio::test]
async fn a_dropped_commit_load_does_not_confuse_the_next() {
    let s = Scratch::new();
    s.write("small.txt", "a\n");
    let small = ObjectId::from_hex(s.commit_all("small").as_bytes()).expect("id");
    // Big enough that git takes a while to hand over the blobs.
    for i in 0..20 {
        s.write(
            &format!("big{i}.txt"),
            &format!("{i} line\n").repeat(20_000),
        );
    }
    let big = ObjectId::from_hex(s.commit_all("big").as_bytes()).expect("id");
    let summary = |c: &commit::CommitDetail| -> Vec<(String, Option<usize>)> {
        c.files
            .iter()
            .zip(&c.texts)
            .map(|(f, t)| (f.path().to_string(), t.new.as_ref().map(|t| t.len())))
            .collect()
    };
    let load = |id| commit::load(&s.git, id, 3, usize::MAX);
    let want_small = summary(&load(small).await.expect("load"));
    let want_big = summary(&load(big).await.expect("load"));
    for n in 0..40 {
        let wait = std::time::Duration::from_micros(n * 200);
        let _ = tokio::time::timeout(wait, load(big)).await;
        assert_eq!(summary(&load(small).await.expect("load")), want_small);
        let _ = tokio::time::timeout(wait, load(small)).await;
        assert_eq!(summary(&load(big).await.expect("load")), want_big);
    }
}

/// Diffing a commit against another one, as comparisons and merges do,
/// makes a running `git diff-tree` take the other one as the commit's
/// only parent until it stops. Loading the same commits again with the
/// same `Git` still gives their own parents and changes.
#[tokio::test]
async fn diffing_against_another_commit_does_not_change_later_loads() {
    let s = Scratch::new();
    let id =
        |rev: &str| ObjectId::from_hex(s.sh(&["rev-parse", rev]).trim().as_bytes()).expect("id");
    let files = |c: &commit::CommitDetail| -> Vec<(char, String)> {
        c.files
            .iter()
            .map(|f| (f.status.letter(), f.path().to_string()))
            .collect()
    };
    s.write("a.txt", "a\n");
    s.commit_all("one");
    let branch = s.sh(&["branch", "--show-current"]);
    s.sh(&["switch", "-q", "-c", "side"]);
    s.write("side.txt", "side\n");
    s.commit_all("side");
    s.sh(&["switch", "-q", branch.trim()]);
    s.write("b.txt", "b\n");
    s.commit_all("two");
    s.write("c.txt", "c\n");
    s.commit_all("three");
    s.sh(&["merge", "-q", "--no-ff", "-m", "merge", "side"]);
    s.write("a.txt", "changed\n");
    s.write("u.txt", "untracked\n");
    s.sh(&["stash", "push", "-q", "--include-untracked"]);
    let (one, two, three, merge, stash) = (
        id("HEAD~3"),
        id("HEAD~2"),
        id("HEAD~1"),
        id("HEAD"),
        id("stash@{0}"),
    );

    let want = |c: &commit::CommitDetail| (c.parents.clone(), files(c));
    let load = |id| commit::load(&s.git, id, 3, usize::MAX);
    let mut first = Vec::new();
    for c in [one, two, three, merge, stash] {
        // Each check starts git afresh.
        s.git.stop_processes();
        first.push(want(&load(c).await.expect("load")));
    }
    s.git.stop_processes();
    let compared = commit::compare(&s.git, one, three, 3, usize::MAX)
        .await
        .expect("compare");
    assert_eq!(
        files(&compared),
        [('A', "b.txt".to_string()), ('A', "c.txt".to_string())]
    );
    assert_eq!(compared.parents, [two]);
    for _ in 0..2 {
        for (c, want_c) in [one, two, three, merge, stash].into_iter().zip(&first) {
            assert_eq!(&want(&load(c).await.expect("load")), want_c);
        }
    }
    // The stash has its untracked file, and the merge its two parents.
    assert!(first[4].1.contains(&('?', "u.txt".to_string())));
    assert_eq!(first[3].0.len(), 2);
}

/// The history and the commit details show names and emails as
/// `.mailmap` maps them, like `git log` does.
#[test]
fn names_go_through_the_mailmap() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    s.sh(&["add", "-A"]);
    s.sh(&[
        "-c",
        "user.name=Old Name",
        "-c",
        "user.email=old@example.com",
        "commit",
        "-q",
        "-m",
        "init",
    ]);
    s.write(".mailmap", "New Name <new@example.com> <old@example.com>\n");
    let head = s.sh(&["rev-parse", "HEAD"]);
    let id = ObjectId::from_hex(head.trim().as_bytes()).expect("id");

    let c = common::block_on(commit::load(&s.git, id, 3, usize::MAX)).expect("load");
    for p in [&c.author, &c.committer] {
        assert_eq!(
            (p.name.as_str(), p.email.as_str()),
            ("New Name", "new@example.com")
        );
    }

    let walks = Generation::default();
    let generation = walks.next();
    let mut commits = Vec::new();
    common::block_on(log::walk(
        &s.git,
        Some(id),
        &[id],
        &[],
        generation,
        &walks,
        |b| {
            commits.extend(b.commits);
        },
    ))
    .expect("walk");
    let names: Vec<_> = commits.iter().map(|c| (&*c.author, &*c.email)).collect();
    assert_eq!(names, [("New Name", "new@example.com")]);
}

/// A walk stops as soon as a newer one starts, even while git hasn't
/// printed anything yet. Here git gets stuck because the file that lists
/// other object folders is a pipe that nobody writes to.
#[tokio::test]
async fn a_replaced_walk_stops_while_git_is_silent() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    let head = s.commit_all("init");
    let id = ObjectId::from_hex(head.as_bytes()).expect("id");
    let alternates = s.path().join(".git/objects/info/alternates");
    let made = std::process::Command::new("mkfifo")
        .arg(&alternates)
        .status()
        .expect("mkfifo");
    assert!(made.success());

    let walks = Generation::default();
    let generation = walks.next();
    let mut batches = 0;
    let tips = [id];
    let walk = log::walk(&s.git, Some(id), &tips, &[], generation, &walks, |_| {
        batches += 1;
    });
    let replace = async {
        // If git didn't get stuck, the walk finishes in this time and
        // sends a batch.
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        walks.next();
    };
    let both = async { tokio::join!(walk, replace) };
    let (r, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), both)
        .await
        .expect("the walk didn't stop");
    r.expect("walk");
    assert_eq!(batches, 0);
}

#[tokio::test]
async fn ref_names_that_look_like_options() {
    let s = Scratch::new();
    s.write("base.txt", "a\n");
    let one = s.commit_all("one");
    s.write("other.txt", "b\n");
    s.commit_all("two");
    // A remote can hand us a tag like this. As an option, `-f` would make
    // checkout throw away local changes.
    s.sh(&["update-ref", "refs/tags/-f", &one]);
    s.write("base.txt", "dirty\n");
    ops::create_branch(&s.git, "b", "-f", true)
        .await
        .expect("branch from tag");
    assert_eq!(s.sh(&["rev-parse", "HEAD"]).trim(), one);
    assert_eq!(s.read("base.txt"), "dirty\n");
    ops::checkout(&s.git, "main").await.expect("checkout");
    ops::merge(&s.git, "-f").await.expect("merge tag");
    ops::delete_tag(&s.git, "-f").await.expect("delete tag");
    assert_eq!(s.sh(&["tag", "-l"]), "");
    assert_eq!(s.read("base.txt"), "dirty\n");
}

/// The upstream of each branch, as `for-each-ref` shows it.
fn upstream(s: &Scratch, branch: &str) -> String {
    s.sh(&[
        "for-each-ref",
        "--format=%(upstream:short)",
        &format!("refs/heads/{branch}"),
    ])
    .trim()
    .to_string()
}

/// A bare repository added to `s` as remote `name`, which gets `main`.
fn bare_remote(s: &Scratch, dir: &tempfile::TempDir, name: &str) -> String {
    let p = dir.path().join(name);
    let p = p.to_str().expect("UTF-8 temporary path").to_string();
    s.sh(&["init", "-q", "--bare", &p]);
    s.sh(&["remote", "add", name, &p]);
    s.sh(&["push", "-q", name, "main"]);
    s.sh(&["fetch", "-q", name]);
    p
}

#[tokio::test]
async fn new_branches_have_no_upstream() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    s.commit_all("Add a");
    let dir = tempfile::tempdir().expect("tempdir");
    bare_remote(&s, &dir, "origin");
    // From a remote branch, git would make it the upstream.
    ops::create_branch(&s.git, "a", "refs/remotes/origin/main", false)
        .await
        .expect("branch");
    ops::create_branch(&s.git, "b", "refs/remotes/origin/main", true)
        .await
        .expect("branch and check out");
    // With this, git would make a local branch the upstream too.
    s.sh(&["config", "branch.autoSetupMerge", "always"]);
    ops::create_branch(&s.git, "c", "main", false)
        .await
        .expect("branch");
    for b in ["a", "b", "c"] {
        assert_eq!(upstream(&s, b), "", "upstream of {b}");
    }
}

#[tokio::test]
async fn push_branch_goes_to_the_upstream_on_its_remote() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    s.commit_all("Add a");
    let dir = tempfile::tempdir().expect("tempdir");
    let origin = bare_remote(&s, &dir, "origin");
    let other = bare_remote(&s, &dir, "other");
    let heads = |p: &str| s.sh(&["--git-dir", p, "branch", "--format=%(refname:short)"]);
    s.sh(&["branch", "feat"]);
    s.sh(&["push", "-q", "-u", "origin", "feat:feature"]);
    // A tag with the branch's name mustn't get pushed instead.
    s.sh(&["tag", "feat"]);
    s.write("b.txt", "b\n");
    s.sh(&["add", "-A"]);
    s.sh(&["commit", "-q", "-m", "Add b"]);
    s.sh(&["branch", "-f", "feat", "main"]);
    let tip = s.sh(&["rev-parse", "refs/heads/feat"]);
    let push = async |remote: &str, opts: ops::PushOpts| {
        ops::push_branch(&s.git, "feat", remote, &opts, |_| {})
            .await
            .expect("push");
    };

    // On the upstream's remote, it updates the upstream.
    push("origin", ops::PushOpts::default()).await;
    assert_eq!(heads(&origin), "feature\nmain\n");
    assert_eq!(s.sh(&["--git-dir", &origin, "rev-parse", "feature"]), tip);
    // Elsewhere, a branch with its own name. The upstream stays.
    push("other", ops::PushOpts::default()).await;
    assert_eq!(heads(&other), "feat\nmain\n");
    assert_eq!(s.sh(&["--git-dir", &other, "rev-parse", "feat"]), tip);
    assert_eq!(upstream(&s, "feat"), "origin/feature");
    // Or the one it names, which it can make the upstream.
    let opts = ops::PushOpts {
        dest: Some("named".into()),
        set_upstream: true,
        force: false,
    };
    push("other", opts).await;
    assert_eq!(heads(&other), "feat\nmain\nnamed\n");
    assert_eq!(upstream(&s, "feat"), "other/named");
}

/// The editor setting is a shell command, and it can name a program by a
/// path that isn't UTF-8.
#[tokio::test]
async fn editor_setting_keeps_its_bytes() {
    let s = Scratch::new();
    let editor = OsStr::from_bytes(b"/opt/caf\xe9/edit --wait");
    let status = std::process::Command::new("git")
        .current_dir(s.path())
        .args(["config", "core.editor"])
        .arg(editor)
        .status()
        .expect("run git");
    assert!(status.success());
    assert_eq!(s.git.editor().await.expect("editor"), editor);
}

/// Git allows ref names that aren't UTF-8. Here "caf\xe9" and "caf\xff"
/// look the same once they are text, so mixing them up would act on the
/// wrong branch.
#[tokio::test]
async fn ref_names_that_are_not_utf8() {
    let s = Scratch::new();
    if !s.allow_non_utf8_refs() {
        return;
    }
    s.write("f.txt", "a\n");
    s.commit_all("one");
    s.sh_bytes(&[b"branch", b"caf\xe9"]);
    s.sh_bytes(&[b"branch", b"caf\xff"]);
    s.sh_bytes(&[b"tag", b"t\xe9"]);
    s.sh_bytes(&[b"remote", b"add", b"r\xe9", b"/nowhere"]);
    s.sh_bytes(&[b"update-ref", b"refs/remotes/r\xe9/caf\xe9", b"HEAD"]);

    let refs = Refs::load(&s.git).await.expect("refs");
    let names = |v: Vec<&BString>| v.into_iter().cloned().collect::<Vec<_>>();
    assert_eq!(
        names(refs.branches.iter().map(|b| &b.name).collect()),
        [&b"caf\xe9"[..], b"caf\xff", b"main"]
    );
    assert_eq!(
        names(refs.tags.iter().map(|t| &t.name).collect()),
        [b"t\xe9"]
    );
    assert_eq!(refs.remotes, [b"r\xe9"]);
    assert_eq!(refs.remote_branches[0].full_name(), b"r\xe9/caf\xe9");
    assert_eq!(
        refs.labels(&Default::default()).values().flatten().count(),
        5
    );

    let head_ref = || s.sh_bytes(&[b"symbolic-ref", b"HEAD"]);
    ops::checkout(&s.git, &refs.branches[1].name)
        .await
        .expect("checkout");
    assert_eq!(head_ref(), b"refs/heads/caf\xff\n");
    assert_eq!(
        ops::head_branch(&s.git).await,
        Some(BString::from(&b"caf\xff"[..]))
    );
    let status = Status::load(&s.git).await.expect("status");
    assert_eq!(status.branch, Some(BString::from(&b"caf\xff"[..])));

    ops::delete_branch(&s.git, &refs.branches[0].name, false)
        .await
        .expect("delete");
    ops::rename_branch(&s.git, &refs.branches[1].name, "renamed")
        .await
        .expect("rename");
    ops::delete_tag(&s.git, &refs.tags[0].name)
        .await
        .expect("delete tag");
    assert_eq!(
        s.sh(&[
            "for-each-ref",
            "--format=%(refname)",
            "refs/heads",
            "refs/tags"
        ]),
        "refs/heads/main\nrefs/heads/renamed\n"
    );
    let rb = &refs.remote_branches[0];
    ops::checkout_remote(&s.git, &rb.remote, &rb.name, false)
        .await
        .expect("checkout remote");
    assert_eq!(head_ref(), b"refs/heads/caf\xe9\n");
}

/// Remote `a/b` keeps its branches under `refs/remotes/a/b/`. A local
/// branch `a/b/main` has the same short name as its branch `main`. The
/// ref `refs/remotes/a/c/main` belongs to no remote, so it goes under `a`.
#[tokio::test]
async fn remote_names_with_a_slash() {
    let s = Scratch::new();
    s.write("f.txt", "a\n");
    s.commit_all("one");
    s.sh(&["branch", "a/b/main"]);
    s.write("f.txt", "b\n");
    let two = s.commit_all("two");
    s.sh(&["remote", "add", "a/b", "/nowhere"]);
    s.sh(&["update-ref", "refs/remotes/a/b/main", "HEAD"]);
    s.sh(&["update-ref", "refs/remotes/a/c/main", "HEAD~"]);

    let refs = Refs::load(&s.git).await.expect("refs");
    let names: Vec<(BString, BString)> = refs
        .remote_branches
        .iter()
        .map(|rb| (rb.remote.clone(), rb.name.clone()))
        .collect();
    assert_eq!(
        names,
        [("a/b".into(), "main".into()), ("a".into(), "c/main".into())]
    );

    s.sh(&["checkout", "-q", "--detach"]);
    s.sh(&["branch", "-D", "main"]);
    ops::checkout_remote(&s.git, "a/b", "main", false)
        .await
        .expect("checkout remote");
    assert_eq!(s.sh(&["symbolic-ref", "HEAD"]), "refs/heads/main\n");
    assert_eq!(
        s.sh(&["rev-parse", "--symbolic-full-name", "main@{upstream}"]),
        "refs/remotes/a/b/main\n"
    );
    assert_eq!(s.sh(&["rev-parse", "main"]).trim(), two);
}

#[test]
fn rebase_of_a_branch_whose_name_is_not_utf8() {
    let dir = tempfile::tempdir().expect("tempdir");
    let d = dir.path().join("rebase-merge");
    std::fs::create_dir(&d).expect("mkdir");
    std::fs::write(d.join("head-name"), b"refs/heads/caf\xe9\n").expect("write");
    match rebase::state_in(dir.path(), None) {
        RepoState::Rebase { head_name, .. } => {
            assert_eq!(head_name, Some(BString::from(&b"caf\xe9"[..])));
        }
        other => panic!("not a rebase: {other:?}"),
    }
}

/// ssh would ask on the terminal, which tergi owns. It has to run the
/// askpass program instead, and that has to fail so ssh gives up. The
/// fake ssh here does what ssh does with `SSH_ASKPASS_REQUIRE=force`.
#[tokio::test]
async fn ssh_never_asks_on_the_terminal() {
    if std::env::var_os("SSH_ASKPASS").is_some() {
        // tergi keeps the user's own askpass program.
        return;
    }
    let s = Scratch::new();
    s.sh(&["remote", "add", "origin", "ssh://example.invalid/repo"]);
    s.sh(&[
        "config",
        "core.sshCommand",
        "fake() { \
           if [ \"$SSH_ASKPASS_REQUIRE\" != force ]; then echo 'would use the terminal' >&2; \
           elif \"$SSH_ASKPASS\" 'Passphrase:' </dev/null; then echo 'askpass answered' >&2; \
           else echo 'askpass refused' >&2; \
           fi; \
           exit 255; \
         }; fake",
    ]);
    let Err(err) = s.git.run(&["fetch", "origin"]).await else {
        panic!("the fetch should fail");
    };
    assert!(format!("{err:#}").contains("askpass refused"), "{err:#}");
}

/// A fast-forward keeps uncommitted changes like a checkout does, and
/// fails without changing anything when it would have to overwrite them.
#[tokio::test]
async fn fast_forward_keeps_uncommitted_changes() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    s.write("b.txt", "b\n");
    s.commit_all("init");
    s.sh(&["checkout", "-q", "-b", "ahead"]);
    s.write("a.txt", "a2\n");
    s.write("new.txt", "new\n");
    s.commit_all("change a, add new");
    s.sh(&["checkout", "-q", "main"]);
    let main_before = s.sh(&["rev-parse", "main"]);
    let ahead = s.sh(&["rev-parse", "ahead"]);
    let ahead = ahead.trim();

    let refused = async |what: &str| {
        ops::fast_forward(&s.git, ahead).await.expect_err(what);
        assert_eq!(s.sh(&["rev-parse", "main"]), main_before, "{what}");
    };

    // Unstaged, staged and untracked changes in the way.
    s.write("a.txt", "mine\n");
    refused("unstaged").await;
    assert_eq!(s.read("a.txt"), "mine\n");
    s.sh(&["add", "a.txt"]);
    refused("staged").await;
    assert_eq!(s.index("a.txt"), "mine\n");
    s.sh(&["reset", "-q", "--hard"]);
    s.write("new.txt", "mine\n");
    refused("untracked").await;
    assert_eq!(s.read("new.txt"), "mine\n");
    std::fs::remove_file(s.file("new.txt")).expect("remove");

    // With merge.autoStash, git would stash the change, fast-forward, and
    // then leave the change half applied and in the stash.
    s.sh(&["config", "merge.autoStash", "true"]);
    s.write("a.txt", "mine\n");
    refused("autostash").await;
    assert_eq!(s.read("a.txt"), "mine\n");
    assert_eq!(s.sh(&["stash", "list"]), "");

    // A change to a file the fast-forward doesn't touch stays.
    s.sh(&["reset", "-q", "--hard"]);
    s.write("b.txt", "mine\n");
    ops::fast_forward(&s.git, ahead)
        .await
        .expect("fast-forward");
    assert_eq!(s.sh(&["rev-parse", "main"]).trim(), ahead);
    assert_eq!(s.read("a.txt"), "a2\n");
    assert_eq!(s.read("b.txt"), "mine\n");

    // A commit that isn't ahead can't be fast-forwarded to.
    s.sh(&["checkout", "-q", "-b", "other", "main~1"]);
    s.write("c.txt", "c\n");
    let other = s.commit_all("other");
    s.sh(&["checkout", "-q", "main"]);
    ops::fast_forward(&s.git, &other)
        .await
        .expect_err("not ahead");
    assert_eq!(s.sh(&["rev-parse", "main"]).trim(), ahead);
}

/// A commit on a new branch `name`, made from the commit `at`. Only the
/// branch points at it, and `main` stays checked out.
fn branch_with_commit(s: &Scratch, name: &str, at: &str) -> String {
    s.sh(&["checkout", "-q", "--detach", at]);
    s.write(&format!("{}.txt", name.replace('/', "-")), "x\n");
    let id = s.commit_all(&format!("On {name}"));
    s.sh(&["update-ref", &format!("refs/heads/{name}"), &id]);
    s.sh(&["checkout", "-q", "main"]);
    id
}

/// Refs that share their short names. Branch `v1` has a commit that tag
/// `v1` doesn't, and the same goes for remote branch `origin/topic` and
/// the local branch and the tag with that name. Branch `plain` and remote
/// branch `origin/plain` share theirs with nothing. Each kind of ref has
/// its own commit, and `main` has one that none of them have. Returns the
/// commits of `v1`, `origin/topic` and `plain`.
fn refs_with_the_same_names(s: &Scratch) -> (String, String, String) {
    s.write("a.txt", "a\n");
    let base = s.commit_all("base");
    let v1 = branch_with_commit(s, "v1", &base);
    let topic = branch_with_commit(s, "topic", &base);
    let plain = branch_with_commit(s, "plain", &base);
    s.sh(&["remote", "add", "origin", "/nowhere"]);
    s.sh(&["update-ref", "refs/remotes/origin/topic", &topic]);
    s.sh(&["update-ref", "refs/remotes/origin/plain", &plain]);
    s.sh(&["update-ref", "refs/tags/v1", &base]);
    s.sh(&["update-ref", "refs/tags/origin/topic", &base]);
    s.sh(&["update-ref", "refs/heads/origin/topic", &base]);
    s.write("b.txt", "b\n");
    s.commit_all("On main");
    (v1, topic, plain)
}

/// The last command that changed something, as the command log shows it.
fn last_command(s: &Scratch) -> String {
    let log = s.git.log_entries();
    log.last().expect("a command").command.clone()
}

#[tokio::test]
async fn merging_a_branch_with_the_name_of_another_ref() {
    let s = Scratch::new();
    let (v1, topic, plain) = refs_with_the_same_names(&s);
    s.sh(&["checkout", "-q", "-b", "side"]);
    let side = s.sh(&["rev-parse", "HEAD"]);
    for log in [false, true] {
        s.sh(&["config", "merge.log", &log.to_string()]);
        for (name, id, title, ambiguous) in [
            ("refs/heads/v1", &v1, "branch 'v1'", true),
            (
                "refs/remotes/origin/topic",
                &topic,
                "remote-tracking branch 'origin/topic'",
                true,
            ),
            ("refs/heads/plain", &plain, "branch 'plain'", false),
            (
                "refs/remotes/origin/plain",
                &plain,
                "remote-tracking branch 'origin/plain'",
                false,
            ),
        ] {
            ops::merge(&s.git, name).await.expect("merge");
            assert_eq!(s.sh(&["rev-parse", "HEAD^2"]).trim(), id, "{name}");
            let short = name.splitn(3, '/').nth(2).expect("a short name");
            let subject = s.sh(&["log", "-1", "--format=%s", id]);
            let mut want = format!("Merge {title} into side\n");
            if log {
                want += &format!("\n* {short}:\n  {subject}");
            }
            assert_eq!(s.sh(&["log", "-1", "--format=%B"]).trim(), want.trim());
            // Git gets the short name when that is enough.
            let last = last_command(&s);
            if ambiguous {
                assert!(last.ends_with(&format!(" {name}")), "{last}");
            } else {
                let plain = format!("git merge --no-edit --end-of-options {short}");
                assert_eq!(last, plain);
            }
            s.sh(&["reset", "-q", "--hard", side.trim()]);
        }
    }

    // A fast-forward, and a merge with nothing to do.
    s.sh(&["reset", "-q", "--hard", &format!("{v1}~")]);
    for _ in 0..2 {
        ops::merge(&s.git, "refs/heads/v1").await.expect("merge");
        assert_eq!(s.sh(&["rev-parse", "HEAD"]).trim(), v1);
    }
}

#[tokio::test]
async fn rebasing_onto_a_branch_with_the_name_of_another_ref() {
    let s = Scratch::new();
    let (v1, topic, plain) = refs_with_the_same_names(&s);
    let main = s.sh(&["rev-parse", "HEAD"]).trim().to_string();
    for (name, id) in [
        ("refs/heads/v1", &v1),
        ("refs/remotes/origin/topic", &topic),
        ("refs/heads/plain", &plain),
    ] {
        s.sh(&["reset", "-q", "--hard", &main]);
        rebase::rebase_onto(&s.git, name).await.expect("rebase");
        assert_eq!(s.sh(&["rev-parse", "HEAD~"]).trim(), id, "{name}");
    }
    let last = last_command(&s);
    assert!(last.ends_with(" --end-of-options plain"), "{last}");
}

#[tokio::test]
async fn new_branches_from_refs_with_the_same_name() {
    let s = Scratch::new();
    let (v1, topic, _) = refs_with_the_same_names(&s);
    let base = s.sh(&["rev-parse", "refs/tags/v1"]).trim().to_string();
    for (i, (at, id)) in [
        ("refs/heads/v1", &v1),
        ("refs/tags/v1", &base),
        ("refs/remotes/origin/topic", &topic),
        ("refs/heads/origin/topic", &base),
        ("refs/tags/origin/topic", &base),
    ]
    .into_iter()
    .enumerate()
    {
        for checkout in [false, true] {
            let name = format!("new-{i}-{checkout}");
            ops::create_branch(&s.git, &name, at, checkout)
                .await
                .expect("branch");
            assert_eq!(s.sh(&["rev-parse", &name]).trim(), id, "{at}");
            assert_eq!(upstream(&s, &name), "");
        }
    }
    ops::create_branch(&s.git, "last", "refs/remotes/origin/plain", true)
        .await
        .expect("branch");
    let last = last_command(&s);
    assert!(last.ends_with(" --end-of-options origin/plain"), "{last}");
}

/// Git reads these names as something else even when no other ref has them.
#[tokio::test]
async fn names_that_git_reads_as_something_else() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    let one = s.commit_all("one");
    s.write("a.txt", "b\n");
    let two = s.commit_all("two");
    for name in ["-", "@", "HEAD", "stash", one.as_str()] {
        s.sh(&["update-ref", &format!("refs/heads/{name}"), &one]);
    }
    s.sh(&["update-ref", "refs/heads/plain", &one]);
    s.write("a.txt", "c\n");
    s.sh(&["stash", "-q"]);
    for name in ["-", "@", "HEAD", "stash", one.as_str()] {
        let full = format!("refs/heads/{name}");
        assert_eq!(ops::exact_name(&s.git, full.as_bytes()).await, full);
    }
    for (rev, want) in [("refs/heads/plain", "plain"), (&two, &two), ("-f", "-f")] {
        assert_eq!(ops::exact_name(&s.git, rev.as_bytes()).await, want);
    }
    // With this, git takes the first ref that matches, and says nothing.
    s.sh(&["config", "core.warnAmbiguousRefs", "false"]);
    s.sh(&["tag", "plain"]);
    for (rev, want) in [
        ("refs/heads/plain", "refs/heads/plain"),
        ("refs/tags/plain", "plain"),
    ] {
        assert_eq!(ops::exact_name(&s.git, rev.as_bytes()).await, want);
    }
}

#[tokio::test]
async fn deleting_a_remote_branch_leaves_the_tag_with_its_name() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    s.commit_all("Add a");
    let dir = tempfile::tempdir().expect("tempdir");
    let origin = bare_remote(&s, &dir, "origin");
    s.sh(&["push", "-q", "origin", "main:refs/heads/v1"]);
    s.sh(&["push", "-q", "origin", "main:refs/tags/v1"]);
    let refs = || s.sh(&["--git-dir", &origin, "for-each-ref", "--format=%(refname)"]);
    ops::delete_remote_branch(&s.git, "origin", "v1")
        .await
        .expect("delete");
    assert_eq!(refs(), "refs/heads/main\nrefs/tags/v1\n");
    // The branch is gone already. Whether that is an error is git's to say,
    // but the tag has to stay.
    let _ = ops::delete_remote_branch(&s.git, "origin", "v1").await;
    assert_eq!(refs(), "refs/heads/main\nrefs/tags/v1\n");
}

#[tokio::test]
async fn tracking_a_remote_branch_with_the_name_of_another_ref() {
    let s = Scratch::new();
    refs_with_the_same_names(&s);
    let full = |branch: &str| {
        let branch = format!("refs/heads/{branch}");
        s.sh(&["for-each-ref", "--format=%(upstream)", &branch])
    };
    for (branch, typed, want) in [
        ("v1", "origin/topic", "refs/remotes/origin/topic\n"),
        ("v1", "origin/plain", "refs/remotes/origin/plain\n"),
        ("plain", "v1", "refs/heads/v1\n"),
        ("plain", "heads/origin/topic", "refs/heads/origin/topic\n"),
    ] {
        ops::set_upstream(&s.git, branch, typed)
            .await
            .expect("set upstream");
        assert_eq!(full(branch), want, "{branch} to {typed}");
    }
    assert!(
        ops::set_upstream(&s.git, "v1", "origin/none")
            .await
            .is_err()
    );
}

/// The checked out branch shares its name with a tag. Its settings still
/// count, and a stash names it as git would.
#[tokio::test]
async fn checked_out_branch_with_the_name_of_a_tag() {
    let s = Scratch::new();
    refs_with_the_same_names(&s);
    ops::checkout(&s.git, "v1").await.expect("checkout");
    assert_eq!(s.sh(&["symbolic-ref", "HEAD"]), "refs/heads/v1\n");
    assert_eq!(ops::head_branch(&s.git).await, Some("v1".into()));
    s.sh(&["config", "branch.v1.pushRemote", "fork"]);
    let remotes = ["origin".into(), "fork".into()];
    assert_eq!(
        ops::push_remote(&s.git, &remotes).await,
        Some("fork".into())
    );
    s.write("a.txt", "changed\n");
    ops::stash_file(&s.git, &["a.txt"], "")
        .await
        .expect("stash");
    assert_eq!(s.sh(&["stash", "list", "--format=%gs"]), "On v1: a.txt\n");

    // Renaming and deleting only ever touch the branch.
    ops::rename_branch(&s.git, "v1", "v2")
        .await
        .expect("rename");
    s.sh(&["tag", "v2"]);
    ops::checkout(&s.git, "main").await.expect("checkout");
    ops::delete_branch(&s.git, "v2", true)
        .await
        .expect("delete");
    assert_eq!(s.sh(&["tag", "-l", "v*"]), "v1\nv2\n");
    assert_eq!(s.sh(&["branch", "--list", "v*"]), "");

    ops::checkout(&s.git, "main").await.expect("checkout");
    assert_eq!(ops::head_branch(&s.git).await, Some("main".into()));
    s.sh(&["checkout", "-q", "--detach"]);
    assert_eq!(ops::head_branch(&s.git).await, None);
}

#[tokio::test]
async fn stashes_next_to_a_branch_called_stash() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    s.commit_all("Add a");
    s.sh(&["update-ref", "refs/heads/stash", "HEAD"]);
    let stash = |text: &str| {
        s.write("a.txt", text);
        s.sh(&["stash", "push", "-q"]);
        let id = s.sh(&["rev-parse", "refs/stash"]);
        ObjectId::from_hex(id.trim().as_bytes()).expect("stash id")
    };
    let (one, two, three) = (stash("one\n"), stash("two\n"), stash("three\n"));
    ops::stash_apply(&s.git, one, true).await.expect("pop");
    assert_eq!(s.read("a.txt"), "one\n");
    s.sh(&["checkout", "--", "a.txt"]);
    ops::stash_drop(&s.git, three).await.expect("drop");
    assert_eq!(
        s.sh(&["stash", "list", "--format=%H"]).trim(),
        two.to_string()
    );
    ops::stash_apply(&s.git, two, false).await.expect("apply");
    assert_eq!(s.read("a.txt"), "two\n");
}

/// Only a tag with a message can be signed. One without is made anyway.
#[tokio::test]
async fn tags_with_tag_gpg_sign() {
    let s = Scratch::new();
    s.sh(&["config", "tag.gpgSign", "true"]);
    s.commit_all("one");
    ops::create_tag(&s.git, "v1", "HEAD", None)
        .await
        .expect("tag");
    assert_eq!(s.sh(&["cat-file", "-t", "v1"]).trim(), "commit");
}

/// With nothing staged, unstaging everything does nothing, with and
/// without a commit.
#[tokio::test]
async fn unstage_all_with_nothing_staged() {
    let s = Scratch::new();
    ops::unstage_all(&s.git, false).await.expect("no commit");
    s.write("a.txt", "a\n");
    s.sh(&["add", "-A"]);
    ops::unstage_all(&s.git, false).await.expect("one file");
    assert_eq!(s.sh(&["status", "--porcelain"]), "?? a.txt\n");
    s.commit_all("one");
    ops::unstage_all(&s.git, true).await.expect("a commit");
}

/// A process that a hook leaves in the background holds git's output
/// open. The command is done when git is, with all of git's own output,
/// and the process can go on writing.
#[tokio::test]
async fn hooks_can_leave_a_process_running() {
    let s = Scratch::new();
    s.commit_all("one");
    let hook = s.file(".git/hooks/post-commit");
    std::fs::create_dir_all(s.file(".git/hooks")).expect("mkdir");
    std::fs::write(
        &hook,
        "#!/bin/sh\n\
         echo from the hook\n\
         (\n\
         i=0\n\
         while [ ! -e .git/go ] && [ $i -lt 300 ]; do sleep 0.1; i=$((i + 1)); done\n\
         echo late; echo late >&2; echo > .git/done\n\
         ) &\n",
    )
    .expect("write");
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let args = ["commit", "-q", "--allow-empty", "-m", "two"];
    let out = s.git.run(&args).await.expect("commit");
    assert_eq!(out.stderr, "from the hook\n");
    let mut lines = Vec::new();
    let progress = |line: &str| lines.push(line.to_owned());
    let out = s
        .git
        .run_streaming(&args, &RunOpts::default(), progress)
        .await
        .expect("commit");
    assert_eq!(out.stderr, "from the hook\n");
    assert_eq!(lines, ["from the hook"]);
    assert!(!s.file(".git/done").exists());

    s.write(".git/go", "");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while !s.file(".git/done").exists() {
        assert!(std::time::Instant::now() < deadline, "it was killed");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}
