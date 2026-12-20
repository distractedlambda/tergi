//! Splitting a commit in two with `split::split`.

use crate::common;

use std::path::PathBuf;
use std::sync::Arc;

use common::Scratch;
use tergi::git::ObjectId;
use tergi::git::commit;
use tergi::git::diff::{DEFAULT_LINE_LIMIT, FileDiff, LineKind};
use tergi::git::rebase::{Outcome, RepoState, state};
use tergi::git::split::{self, Spec};

fn exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_terkit"))
}

fn id(s: &str) -> ObjectId {
    ObjectId::from_hex(s.trim().as_bytes()).expect("id")
}

/// Commit everything as Ann, at a fixed time.
fn commit_as_ann(s: &Scratch, msg: &str) -> String {
    s.sh(&["add", "-A"]);
    s.sh(&[
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        msg,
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

fn message(s: &Scratch, rev: &str) -> String {
    s.sh(&["log", "-1", "--format=%B", rev])
}

/// A file at a commit, or `None` if it isn't there.
fn file_at(s: &Scratch, rev: &str, path: &str) -> Option<String> {
    let spec = format!("{rev}:{path}");
    let out = std::process::Command::new("git")
        .current_dir(s.path())
        .args(["show", &spec])
        .output()
        .expect("run git");
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

async fn files(s: &Scratch, rev: &str) -> Vec<Arc<FileDiff>> {
    commit::load_plain(&s.git, id(rev), 3, DEFAULT_LINE_LIMIT)
        .await
        .expect("load")
        .files
}

fn find(files: &[Arc<FileDiff>], path: &str) -> Arc<FileDiff> {
    files
        .iter()
        .find(|f| f.path() == path.as_bytes())
        .cloned()
        .expect("file")
}

/// The changed lines of `f` whose text is one of `texts`.
fn lines(f: &FileDiff, texts: &[&str]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for (hi, h) in f.hunks.iter().enumerate() {
        for (li, l) in h.lines.iter().enumerate() {
            if l.kind != LineKind::Context && texts.contains(&l.text.as_str()) {
                out.push((hi, li));
            }
        }
    }
    out
}

fn spec(commit: &str, before: bool) -> Spec {
    Spec {
        commit: id(commit),
        message: "Split out\n".into(),
        before,
        files: Vec::new(),
        lines: Vec::new(),
    }
}

/// A history of "base", then "change", which edits `f.txt` in two places
/// and adds `new.txt`, then "later", which adds `later.txt`.
fn history(s: &Scratch) -> (String, String, String) {
    s.write("f.txt", "1\n2\n3\n4\n5\n6\n7\n8\n9\n");
    let base = s.commit_all("base");
    s.write("f.txt", "1\nTWO\n3\n4\n5\n6\n7\nEIGHT\n9\n");
    s.write("new.txt", "new\n");
    let change = commit_as_ann(s, "change\n\nBody.\n\nCo-authored-by: Bo <bo@example.com>");
    s.write("later.txt", "later\n");
    let later = s.commit_all("later");
    (base, change, later)
}

#[tokio::test]
async fn splits_out_lines_and_files_before_an_older_commit() {
    let s = Scratch::new();
    let (_, change, _) = history(&s);
    let tree = s.sh(&["rev-parse", &format!("{change}^{{tree}}")]);
    // Uncommitted changes stay where they are.
    s.write("later.txt", "dirty\n");
    s.write("untracked.txt", "u\n");
    let fs = files(&s, &change).await;
    let f = find(&fs, "f.txt");
    let mut sp = spec(&change, true);
    sp.lines = vec![(f.clone(), lines(&f, &["2", "TWO"]))];
    sp.files = vec![find(&fs, "new.txt")];
    let out = split::split(&s.git, &exe(), &sp).await.expect("split");
    assert_eq!(out, Outcome::Done);
    assert_eq!(s.log(), ["later", "change", "Split out", "base"]);
    assert_eq!(
        file_at(&s, "HEAD~2", "f.txt").as_deref(),
        Some("1\nTWO\n3\n4\n5\n6\n7\n8\n9\n")
    );
    assert_eq!(file_at(&s, "HEAD~2", "new.txt").as_deref(), Some("new\n"));
    // The commit with the rest has the tree the commit had.
    assert_eq!(s.sh(&["rev-parse", "HEAD~1^{tree}"]), tree);
    assert_eq!(
        message(&s, "HEAD~1"),
        "change\n\nBody.\n\nCo-authored-by: Bo <bo@example.com>\n\n"
    );
    for rev in ["HEAD~1", "HEAD~2"] {
        assert_eq!(author(&s, rev), "Ann <ann@example.com> 1000000000 +0200");
    }
    assert_eq!(s.read("later.txt"), "dirty\n");
    assert_eq!(s.read("untracked.txt"), "u\n");
    assert_eq!(state(&s.git).await, RepoState::Clean);
}

#[tokio::test]
async fn splits_out_lines_after_head() {
    let s = Scratch::new();
    let (_, change, _) = history(&s);
    s.sh(&["reset", "-q", "--hard", "HEAD~1"]);
    // Staged and unstaged changes stay as they are.
    s.write("f.txt", "staged\n");
    s.sh(&["add", "f.txt"]);
    s.write("f.txt", "unstaged\n");
    let fs = files(&s, &change).await;
    let f = find(&fs, "f.txt");
    let mut sp = spec(&change, false);
    sp.lines = vec![(f.clone(), lines(&f, &["8", "EIGHT"]))];
    sp.files = vec![find(&fs, "new.txt")];
    split::split(&s.git, &exe(), &sp).await.expect("split");
    assert_eq!(s.log(), ["Split out", "change", "base"]);
    assert_eq!(
        file_at(&s, "HEAD~1", "f.txt").as_deref(),
        Some("1\nTWO\n3\n4\n5\n6\n7\n8\n9\n")
    );
    assert_eq!(file_at(&s, "HEAD~1", "new.txt"), None);
    assert_eq!(
        s.sh(&["rev-parse", "HEAD^{tree}"]),
        s.sh(&["rev-parse", &format!("{change}^{{tree}}")])
    );
    assert_eq!(message(&s, "HEAD"), "Split out\n\n");
    assert_eq!(author(&s, "HEAD"), author(&s, &change));
    assert_eq!(s.index("f.txt"), "staged\n");
    assert_eq!(s.read("f.txt"), "unstaged\n");
    // The reflog says what happened.
    assert!(s.sh(&["reflog", "-1", "--format=%gs"]).contains("split"));
}

/// Picking some lines of an added or a deleted file leaves the file in
/// both commits, with the lines that each side has.
#[tokio::test]
async fn splits_added_and_deleted_files_by_lines() {
    for before in [true, false] {
        let s = Scratch::new();
        s.write("gone.txt", "a\nb\nc\n");
        s.commit_all("base");
        std::fs::remove_file(s.file("gone.txt")).expect("rm");
        s.write("added.txt", "x\ny\nz\n");
        let change = s.commit_all("change");
        let fs = files(&s, &change).await;
        let (gone, added) = (find(&fs, "gone.txt"), find(&fs, "added.txt"));
        let mut sp = spec(&change, before);
        sp.lines = vec![
            (gone.clone(), lines(&gone, &["a"])),
            (added.clone(), lines(&added, &["x"])),
        ];
        split::split(&s.git, &exe(), &sp).await.expect("split");
        let (gone, added) = if before {
            (Some("b\nc\n"), Some("x\n"))
        } else {
            (Some("a\n"), Some("y\nz\n"))
        };
        assert_eq!(
            file_at(&s, "HEAD~1", "gone.txt").as_deref(),
            gone,
            "{before}"
        );
        assert_eq!(
            file_at(&s, "HEAD~1", "added.txt").as_deref(),
            added,
            "{before}"
        );
        assert_eq!(file_at(&s, "HEAD", "gone.txt"), None);
        assert_eq!(
            file_at(&s, "HEAD", "added.txt").as_deref(),
            Some("x\ny\nz\n")
        );
    }
}

/// Whole files take their mode along, and so does a file whose lines are
/// all picked. A mode change without other changes can be split out too.
#[tokio::test]
async fn whole_files_keep_their_modes() {
    let s = Scratch::new();
    s.write("run.sh", "echo\n");
    s.write("mode.sh", "echo\n");
    s.write("bin", "a\0b");
    s.commit_all("base");
    s.write("run.sh", "echo hi\n");
    s.write("bin", "c\0d");
    s.write("other.txt", "o\n");
    s.sh(&["add", "-A"]);
    s.sh(&["update-index", "--chmod=+x", "run.sh", "mode.sh"]);
    s.sh(&["commit", "-q", "-m", "change"]);
    let change = s.sh(&["rev-parse", "HEAD"]);
    let fs = files(&s, &change).await;
    let run = find(&fs, "run.sh");
    assert!(split::whole_only(&find(&fs, "mode.sh")));
    assert!(split::whole_only(&find(&fs, "bin")));
    let mut sp = spec(&change, true);
    sp.lines = vec![(run.clone(), lines(&run, &["echo", "echo hi"]))];
    sp.files = vec![find(&fs, "mode.sh"), find(&fs, "bin")];
    split::split(&s.git, &exe(), &sp).await.expect("split");
    let ls = s.sh(&["ls-tree", "HEAD~1"]);
    assert!(
        ls.contains("100755 blob") && ls.contains("\trun.sh"),
        "{ls}"
    );
    let mode = ls
        .lines()
        .find(|l| l.ends_with("\tmode.sh"))
        .expect("mode.sh");
    assert!(mode.starts_with("100755"), "{ls}");
    assert_eq!(
        s.sh(&["rev-parse", "HEAD~1:bin"]),
        s.sh(&["rev-parse", "HEAD:bin"])
    );
    assert_eq!(file_at(&s, "HEAD~1", "other.txt"), None);
}

#[tokio::test]
async fn splits_the_root_commit() {
    for before in [true, false] {
        let s = Scratch::new();
        s.write("a.txt", "a\n");
        s.write("b.txt", "b\n");
        let root = commit_as_ann(&s, "root");
        s.write("c.txt", "c\n");
        s.commit_all("next");
        let fs = files(&s, &root).await;
        let mut sp = spec(&root, before);
        sp.files = vec![find(&fs, "a.txt")];
        split::split(&s.git, &exe(), &sp).await.expect("split");
        let ls = s.sh(&["ls-tree", "--name-only", "HEAD~2"]);
        assert_eq!(ls, if before { "a.txt\n" } else { "b.txt\n" });
        assert_eq!(s.sh(&["rev-list", "--count", "HEAD"]), "3\n");
        let root = s.sh(&["rev-list", "--max-parents=0", "HEAD"]);
        assert_eq!(
            author(&s, root.trim()),
            "Ann <ann@example.com> 1000000000 +0200"
        );
    }
}

#[tokio::test]
async fn refuses_to_split_out_nothing_or_everything() {
    let s = Scratch::new();
    let (_, change, _) = history(&s);
    let fs = files(&s, &change).await;
    for before in [true, false] {
        let e = split::split(&s.git, &exe(), &spec(&change, before))
            .await
            .expect_err("nothing picked");
        assert!(format!("{e:#}").contains("None of"), "{e:#}");
        let mut sp = spec(&change, before);
        sp.files = fs.clone();
        let e = split::split(&s.git, &exe(), &sp)
            .await
            .expect_err("everything picked");
        assert!(format!("{e:#}").contains("All of"), "{e:#}");
        let mut sp = spec(&change, before);
        sp.files = vec![find(&fs, "new.txt")];
        sp.message = " \n\n".into();
        let e = split::split(&s.git, &exe(), &sp)
            .await
            .expect_err("empty message");
        assert!(format!("{e:#}").contains("empty"), "{e:#}");
    }
    assert_eq!(s.log(), ["later", "change", "base"]);
}

#[tokio::test]
async fn refuses_merges_and_commits_off_the_branch() {
    let s = Scratch::new();
    let (base, change, _) = history(&s);
    s.sh(&["checkout", "-q", "-b", "side", &base]);
    s.write("side.txt", "side\n");
    let side = s.commit_all("side");
    assert!(split::check(&s.git, id(&change)).await.is_err());
    s.sh(&["merge", "-q", "--no-edit", "main"]);
    let merge = s.sh(&["rev-parse", "HEAD"]);
    assert!(split::check(&s.git, id(&merge)).await.is_err());
    // There is a merge between the commit and HEAD.
    assert!(split::check(&s.git, id(&side)).await.is_err());
    s.sh(&["checkout", "-q", "main"]);
    split::check(&s.git, id(&change)).await.expect("check");
}

#[tokio::test]
async fn keeps_lines_that_start_with_a_hash_and_the_encoding() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    s.commit_all("base");
    s.write("a.txt", "A\n");
    s.write("b.txt", "b\n");
    s.sh(&["add", "-A"]);
    s.sh(&[
        "-c",
        "i18n.commitEncoding=ISO-8859-1",
        "commit",
        "-q",
        "-m",
        "change",
    ]);
    let change = s.sh(&["rev-parse", "HEAD"]);
    let fs = files(&s, &change).await;
    let mut sp = spec(&change, false);
    sp.files = vec![find(&fs, "b.txt")];
    sp.message = "#1 Add b\n\n# not a comment  \n\n\n".into();
    split::split(&s.git, &exe(), &sp).await.expect("split");
    assert_eq!(message(&s, "HEAD"), "#1 Add b\n\n# not a comment\n\n");
    let raw = s.sh(&["cat-file", "commit", "HEAD~1"]);
    assert!(raw.contains("\nencoding ISO-8859-1\n"), "{raw}");
}

/// The lines of a file that isn't UTF-8 can be picked, and keep their
/// bytes. "caf\xe9" is "café" in Latin-1.
#[tokio::test]
async fn splits_lines_of_a_file_that_is_not_utf8() {
    let s = Scratch::new();
    std::fs::write(s.file("f.txt"), b"caf\xe9\n1\n2\n3\n4\n5\n6\n7\nb\xe9\n").expect("write");
    let base = s.commit_all("base");
    std::fs::write(s.file("f.txt"), b"caf\xe9\nONE\n2\n3\n4\n5\n6\n7\nb\xff\n").expect("write");
    let change = s.commit_all("change");
    let fs = files(&s, &change).await;
    let f = find(&fs, "f.txt");
    assert!(!split::whole_only(&f));
    let mut sp = spec(&change, true);
    sp.lines = vec![(f.clone(), lines(&f, &["1", "ONE"]))];
    split::split(&s.git, &exe(), &sp).await.expect("split");
    let blob = |rev: &str| s.sh_bytes(&[b"show", format!("{rev}:f.txt").as_bytes()]);
    assert_eq!(blob("HEAD~1"), b"caf\xe9\nONE\n2\n3\n4\n5\n6\n7\nb\xe9\n");
    assert_eq!(blob("HEAD"), b"caf\xe9\nONE\n2\n3\n4\n5\n6\n7\nb\xff\n");
    assert_eq!(s.sh(&["rev-parse", "HEAD~2"]), s.sh(&["rev-parse", &base]));
}
