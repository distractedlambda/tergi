//! Reverting hunks and lines of a commit's diff in the working tree.

use crate::common;

use std::os::unix::fs::PermissionsExt as _;
use std::sync::Arc;

use common::Scratch;
use tergi::git::ObjectId;
use tergi::git::commit;
use tergi::git::diff::{FileDiff, LineKind};
use tergi::git::ops::{ApplyMode, apply_lines};

/// The diff of `path` in the commit `rev`, as the detail pane shows it.
async fn in_commit(s: &Scratch, rev: &str, path: &str) -> FileDiff {
    let id = ObjectId::from_hex(s.sh(&["rev-parse", rev]).trim().as_bytes()).expect("id");
    let detail = commit::load(&s.git, id, 3, usize::MAX).await.expect("load");
    let f = detail.files.into_iter().find(|f| f.path() == path);
    Arc::unwrap_or_clone(f.expect("file in commit"))
}

/// Select changed lines whose text is in `texts`.
fn select<'a>(f: &'a FileDiff, texts: &'a [&str]) -> impl Fn(usize, usize) -> bool + 'a {
    move |h, l| {
        let line = &f.hunks[h].lines[l];
        line.kind != LineKind::Context && texts.contains(&line.text.as_str())
    }
}

fn numbers(n: usize) -> String {
    (1..=n).map(|i| format!("{i}\n")).collect()
}

#[tokio::test]
async fn revert_a_hunk_under_later_changes() {
    let s = Scratch::new();
    let base = numbers(30);
    s.write("f.txt", &base);
    s.commit_all("init");
    let a = base
        .replace("\n2\n", "\ntwo\n")
        .replace("\n25\n", "\n25\nnew\n");
    s.write("f.txt", &a);
    s.commit_all("a");
    // A later commit adds lines above both hunks, so they have moved.
    let b = format!("0\n00\n{}", a.replace("\n15\n", "\nfifteen\n"));
    s.write("f.txt", &b);
    s.commit_all("b");
    // And there is an unstaged change too.
    let work = b.replace("\n28\n", "\n28\nmine\n");
    s.write("f.txt", &work);

    let f = in_commit(&s, "HEAD~1", "f.txt").await;
    assert_eq!(f.hunks.len(), 2);
    apply_lines(&s.git, &f, ApplyMode::Revert, &|h, _| h == 1)
        .await
        .expect("revert");
    assert_eq!(s.read("f.txt"), work.replace("\nnew\n", "\n"));
    // The index is left alone.
    assert_eq!(s.index("f.txt"), b);
}

#[tokio::test]
async fn revert_some_lines_of_a_replacement() {
    let s = Scratch::new();
    s.write("f.txt", "1\n2\n3\n4\n5\n");
    s.commit_all("init");
    s.write("f.txt", "1\nTWO\nTHREE\n4\n5\n");
    s.commit_all("change");
    s.write("f.txt", "1\nTWO\nTHREE\n4\n5\n6\n");
    s.commit_all("more");

    let f = in_commit(&s, "HEAD~1", "f.txt").await;
    apply_lines(&s.git, &f, ApplyMode::Revert, &select(&f, &["2", "TWO"]))
        .await
        .expect("revert");
    assert_eq!(s.read("f.txt"), "1\n2\nTHREE\n4\n5\n6\n");
}

#[tokio::test]
async fn revert_lines_of_a_renamed_file_where_it_is_now() {
    let s = Scratch::new();
    let base = numbers(20);
    s.write("old.txt", &base);
    s.commit_all("init");
    s.sh(&["mv", "old.txt", "new.txt"]);
    let changed = base.replace("\n10\n", "\nten\n");
    s.write("new.txt", &changed);
    s.commit_all("move");

    let f = in_commit(&s, "HEAD", "new.txt").await;
    assert_eq!(
        f.old_path.as_ref().map(|p| p.as_slice()),
        Some(&b"old.txt"[..])
    );
    // All its lines, so a patch that renamed it would rename it back.
    apply_lines(&s.git, &f, ApplyMode::Revert, &|_, _| true)
        .await
        .expect("revert");
    assert_eq!(s.read("new.txt"), base);
    assert!(!s.file("old.txt").exists());
}

#[tokio::test]
async fn revert_a_deleted_file() {
    let s = Scratch::new();
    s.write("keep.txt", "keep\n");
    s.write("run.sh", "echo hi\necho there\n");
    std::fs::set_permissions(s.file("run.sh"), std::fs::Permissions::from_mode(0o755))
        .expect("chmod");
    s.commit_all("init");
    s.sh(&["rm", "-q", "run.sh"]);
    s.commit_all("delete");

    let f = in_commit(&s, "HEAD", "run.sh").await;
    // Only one of its lines. The file comes back with that line.
    apply_lines(&s.git, &f, ApplyMode::Revert, &select(&f, &["echo hi"]))
        .await
        .expect("revert");
    assert_eq!(s.read("run.sh"), "echo hi\n");
    let mode = std::fs::metadata(s.file("run.sh"))
        .expect("stat")
        .permissions()
        .mode();
    assert_eq!(mode & 0o111, 0o111, "the file is executable again");
}

#[tokio::test]
async fn revert_an_added_file() {
    let s = Scratch::new();
    s.write("keep.txt", "keep\n");
    s.commit_all("init");
    s.write("f.txt", "a\nb\n");
    s.commit_all("add");

    // Some of its lines leave the file.
    let f = in_commit(&s, "HEAD", "f.txt").await;
    apply_lines(&s.git, &f, ApplyMode::Revert, &select(&f, &["a"]))
        .await
        .expect("revert");
    assert_eq!(s.read("f.txt"), "b\n");

    // All of them delete it.
    s.write("f.txt", "a\nb\n");
    apply_lines(&s.git, &f, ApplyMode::Revert, &|_, _| true)
        .await
        .expect("revert");
    assert!(!s.file("f.txt").exists());
}

#[tokio::test]
async fn revert_refuses_lines_that_changed_since() {
    let s = Scratch::new();
    s.write("f.txt", "1\n2\n3\n4\n5\n");
    s.commit_all("init");
    s.write("f.txt", "1\n2\nthree\n4\n5\n");
    s.commit_all("change");
    s.write("f.txt", "1\n2\nTHREE\n4\n5\n");

    let f = in_commit(&s, "HEAD", "f.txt").await;
    let result = apply_lines(&s.git, &f, ApplyMode::Revert, &|_, _| true).await;
    assert!(result.is_err(), "{result:?}");
    assert_eq!(s.read("f.txt"), "1\n2\nTHREE\n4\n5\n");
}

/// Lines of a file that isn't UTF-8 keep their bytes in the commit's
/// diff, so a patch of them matches the file. "caf\xe9" is "café" in
/// Latin-1.
#[tokio::test]
async fn revert_lines_of_a_file_that_is_not_utf8() {
    let s = Scratch::new();
    std::fs::write(s.file("f.txt"), b"caf\xe9\nx\na\xe9\nend\n").expect("write");
    s.commit_all("init");
    std::fs::write(s.file("f.txt"), b"caf\xe9\ny\na\xff\nend\n").expect("write");
    s.commit_all("change");

    // Swapping one bad byte for another is a change too, though both
    // lines show the same.
    let f = in_commit(&s, "HEAD", "f.txt").await;
    let changed: Vec<&[u8]> = f.hunks[0]
        .lines
        .iter()
        .filter(|l| l.kind != LineKind::Context)
        .map(|l| l.bytes())
        .collect();
    assert_eq!(changed, [&b"x"[..], b"a\xe9", b"y", b"a\xff"]);

    apply_lines(&s.git, &f, ApplyMode::Revert, &select(&f, &["x", "y"]))
        .await
        .expect("revert");
    assert_eq!(
        std::fs::read(s.file("f.txt")).expect("read"),
        b"caf\xe9\nx\na\xff\nend\n"
    );
    // The other pair has `y` around it, so it needs the file as it was.
    s.sh(&["checkout", "--", "f.txt"]);
    apply_lines(&s.git, &f, ApplyMode::Revert, &select(&f, &["a\u{fffd}"]))
        .await
        .expect("revert");
    assert_eq!(
        std::fs::read(s.file("f.txt")).expect("read"),
        b"caf\xe9\ny\na\xe9\nend\n"
    );
}
