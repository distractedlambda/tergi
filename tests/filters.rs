//! The working directory as git sees it. Git diffs the working tree after
//! its clean filters and conversions, such as `core.autocrlf`, the `eol`,
//! `ident` and `working-tree-encoding` attributes and filter drivers, and
//! it decides what's binary by the `diff` attribute. tergi gets its diffs
//! and texts from git, so these tests set up each one and check that the
//! detail pane and staging agree with git.

use crate::common;

use std::sync::Arc;

use common::Scratch;
use tergi::git::context::{self, Choices, Side};
use tergi::git::diff::{FileDiff, FileStatus, LineKind};
use tergi::git::ops::{ApplyMode, apply_lines};
use tergi::git::workdir::{Workdir, load_full_untracked};
use tergi::highlight;

async fn load(s: &Scratch) -> Workdir {
    Workdir::load(&s.git, 3, 100_000).await.expect("load")
}

fn find(files: &[Arc<FileDiff>], path: &str) -> usize {
    files
        .iter()
        .position(|f| f.path() == path)
        .expect("file in diff")
}

/// The changed lines of `f`, with `+` or `-` in front.
fn changes(f: &FileDiff) -> Vec<String> {
    f.hunks
        .iter()
        .flat_map(|h| &h.lines)
        .filter_map(|l| match l.kind {
            LineKind::Add => Some(format!("+{}", l.text)),
            LineKind::Del => Some(format!("-{}", l.text)),
            LineKind::Context => None,
        })
        .collect()
}

/// Select the changed lines whose text is in `texts`.
fn select<'a>(f: &'a FileDiff, texts: &'a [&str]) -> impl Fn(usize, usize) -> bool + 'a {
    move |h, l| {
        let line = &f.hunks[h].lines[l];
        line.kind != LineKind::Context && texts.contains(&line.text.as_str())
    }
}

/// A textconv driver changes what `git diff` prints. The staged and
/// unstaged diffs show the file's own lines anyway, which a patch has to
/// be made of.
#[tokio::test]
async fn diffs_skip_textconv() {
    let s = Scratch::new();
    s.sh(&["config", "diff.num.textconv", "cat -n"]);
    s.write(".gitattributes", "*.txt diff=num\n");
    s.write("f.txt", "a\nb\nc\n");
    s.commit_all("init");
    s.write("f.txt", "a\nB\nc\nd\n");

    let wd = load(&s).await;
    let f = Arc::unwrap_or_clone(wd.unstaged[find(&wd.unstaged, "f.txt")].clone());
    assert_eq!(changes(&f), ["-b", "+B", "+d"]);
    apply_lines(&s.git, &f, ApplyMode::Stage, &select(&f, &["d"]))
        .await
        .expect("stage");
    assert_eq!(s.index("f.txt"), "a\nb\nc\nd\n");

    let wd = load(&s).await;
    assert_eq!(changes(&wd.staged[find(&wd.staged, "f.txt")]), ["+d"]);
}

/// Stage the lines of `f` that `texts` names, or every line if it's empty.
async fn stage(s: &Scratch, f: &FileDiff, texts: &[&str]) {
    let all = |_: usize, _: usize| true;
    let some = select(f, texts);
    let selected: &(dyn Fn(usize, usize) -> bool + Sync) =
        if texts.is_empty() { &all } else { &some };
    apply_lines(&s.git, f, ApplyMode::Stage, selected)
        .await
        .expect("stage");
}

/// A clean filter that takes a secret out of `*.env` files.
fn scrub(s: &Scratch) {
    s.sh(&["config", "filter.scrub.clean", "sed s/hunter2/REDACTED/"]);
    s.write(".gitattributes", "*.env filter=scrub\n");
}

/// The lines of an untracked file have been through git's clean filter,
/// so staging some of them stores what `git add` would.
#[tokio::test]
async fn untracked_files_go_through_clean_filters() {
    let s = Scratch::new();
    scrub(&s);
    s.commit_all("attrs");
    s.write("a.env", "user=alice\npassword=hunter2\n");
    s.write("b.env", "user=alice\npassword=hunter2\n");

    let wd = load(&s).await;
    let i = find(&wd.untracked, "a.env");
    let a = Arc::unwrap_or_clone(wd.untracked[i].clone());
    assert_eq!(changes(&a), ["+user=alice", "+password=REDACTED"]);
    assert_eq!(
        wd.untracked_texts[i].new.as_deref(),
        Some("user=alice\npassword=REDACTED\n")
    );
    stage(&s, &a, &[]).await;
    let b = Arc::unwrap_or_clone(wd.untracked[find(&wd.untracked, "b.env")].clone());
    stage(&s, &b, &["password=REDACTED"]).await;

    assert_eq!(s.index("a.env"), "user=alice\npassword=REDACTED\n");
    assert_eq!(s.index("b.env"), "password=REDACTED\n");
    // The file on disk still has the secret, which the filter takes out
    // again, so the rest of b.env is all that's left to stage.
    assert_eq!(s.read("a.env"), "user=alice\npassword=hunter2\n");
    assert_eq!(s.sh(&["status", "--porcelain"]), "A  a.env\nAM b.env\n");
    assert_eq!(s.sh(&["diff", "--numstat"]), "1\t0\tb.env\n");
}

/// `core.autocrlf` and the `eol` attribute take carriage returns out of
/// a file's lines as git adds it.
#[tokio::test]
async fn untracked_crlf_files() {
    for (key, value) in [("core.autocrlf", "input"), ("core.autocrlf", "true")] {
        let s = Scratch::new();
        s.sh(&["config", key, value]);
        s.write("a.txt", "one\r\ntwo\r\n");
        let wd = load(&s).await;
        assert_eq!(changes(&wd.untracked[0]), ["+one", "+two"], "{key}={value}");
        stage(&s, &wd.untracked[0], &[]).await;
        assert_eq!(s.index("a.txt"), "one\ntwo\n", "{key}={value}");
        assert_eq!(s.sh(&["status", "--porcelain"]), "A  a.txt\n");
    }

    // With the attribute, git converts the file whatever is in the index,
    // so lines with carriage returns would show up again as unstaged.
    let s = Scratch::new();
    s.write(".gitattributes", "*.txt text eol=lf\n");
    s.commit_all("attrs");
    s.write("a.txt", "one\r\ntwo\r\n");
    let wd = load(&s).await;
    stage(&s, &wd.untracked[find(&wd.untracked, "a.txt")], &["two"]).await;
    assert_eq!(s.index("a.txt"), "two\n");
    let wd = load(&s).await;
    assert_eq!(changes(&wd.unstaged[find(&wd.unstaged, "a.txt")]), ["+one"]);
}

/// Git decides which untracked files are binary, by the `diff`
/// attribute and otherwise by a NUL byte.
#[tokio::test]
async fn untracked_files_that_the_diff_attribute_marks() {
    let s = Scratch::new();
    s.write(".gitattributes", "*.lock -diff\n*.nul diff\n");
    s.commit_all("attrs");
    s.write("a.lock", "text\n");
    s.write("b.nul", "a\0b\n");
    s.write("c.bin", "a\0b\n");
    let wd = load(&s).await;
    let binary = |path| wd.untracked[find(&wd.untracked, path)].binary;
    assert!(binary("a.lock"));
    assert!(!binary("b.nul"));
    assert!(binary("c.bin"));
    assert_eq!(wd.untracked_texts[find(&wd.untracked, "a.lock")].new, None);
    assert_eq!(
        wd.untracked_texts[find(&wd.untracked, "b.nul")]
            .new
            .as_deref(),
        Some("a\0b\n")
    );
}

fn utf16(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// A file in another encoding has NUL bytes on disk, but git turns it
/// into UTF-8 text as it adds it.
#[tokio::test]
async fn untracked_file_in_another_encoding() {
    let s = Scratch::new();
    s.write(
        ".gitattributes",
        "*.txt text working-tree-encoding=UTF-16LE\n",
    );
    s.commit_all("attrs");
    std::fs::write(s.file("a.txt"), utf16("one\ntwo\n")).expect("write");
    let wd = load(&s).await;
    let i = find(&wd.untracked, "a.txt");
    assert!(!wd.untracked[i].binary);
    assert_eq!(wd.untracked_texts[i].new.as_deref(), Some("one\ntwo\n"));
    stage(&s, &wd.untracked[i], &["two"]).await;
    assert_eq!(s.index("a.txt"), "two\n");
}

/// "Show anyway" diffs the file through git too.
#[tokio::test]
async fn a_large_untracked_file_in_full() {
    let s = Scratch::new();
    s.sh(&["config", "core.autocrlf", "input"]);
    s.write("a.txt", "1\r\n2\r\n3\r\n");
    let wd = Workdir::load(&s.git, 3, 2).await.expect("load");
    assert!(wd.untracked[0].too_large);
    assert!(wd.untracked[0].hunks.is_empty());
    let (f, texts) = load_full_untracked(&s.git, "a.txt".into(), 3).await;
    assert!(!f.too_large);
    assert_eq!(f.status, FileStatus::Untracked);
    assert_eq!(changes(&f), ["+1", "+2", "+3"]);
    assert_eq!(texts.new.as_deref(), Some("1\n2\n3\n"));
}

/// A repository inside the working tree shows up as an untracked folder,
/// which has no contents. The files around it still do.
#[tokio::test]
async fn untracked_files_next_to_a_repository() {
    let s = Scratch::new();
    s.write("inner/x", "x\n");
    s.write("z.txt", "z\n");
    let inner = Scratch::new();
    std::fs::rename(inner.dir.path().join(".git"), s.file("inner/.git")).expect("move");
    let wd = load(&s).await;
    let paths: Vec<String> = wd.untracked.iter().map(|f| f.path().to_string()).collect();
    assert_eq!(paths, ["inner/", "z.txt"]);
    assert!(wd.untracked[0].hunks.is_empty());
    assert_eq!(changes(&wd.untracked[1]), ["+z"]);
}

/// Conflicted files show their text as git would add it. A file that
/// both sides of a merge renamed is deleted in the working tree, and it
/// shows no contents.
#[tokio::test]
async fn conflicted_files_go_through_clean_filters() {
    let s = Scratch::new();
    scrub(&s);
    s.write("f.env", "a\n");
    s.write("g.txt", "g\n");
    s.commit_all("init");
    s.sh(&["checkout", "-q", "-b", "other"]);
    s.write("f.env", "theirs\n");
    s.sh(&["mv", "g.txt", "theirs.txt"]);
    s.commit_all("theirs");
    s.sh(&["checkout", "-q", "-"]);
    s.write("f.env", "ours\n");
    s.sh(&["mv", "g.txt", "ours.txt"]);
    s.commit_all("ours");
    let _ = s.git.run(&["merge", "-q", "--no-edit", "other"]).await;
    // While resolving the conflict, the user types in the secret.
    s.write("f.env", &(s.read("f.env") + "password=hunter2\n"));

    let wd = load(&s).await;
    let paths: Vec<String> = wd.conflicted.iter().map(|f| f.path().to_string()).collect();
    assert_eq!(paths, ["f.env", "g.txt", "ours.txt", "theirs.txt"]);
    let f = &wd.conflicted[0];
    assert_eq!(f.status, FileStatus::Conflicted);
    assert!(changes(f).contains(&"+password=REDACTED".to_string()));
    let text = wd.conflicted_texts[0].new.as_deref().expect("text");
    assert!(text.contains("<<<<<<<") && text.ends_with("password=REDACTED\n"));
    assert!(wd.conflicted[1].hunks.is_empty());
    assert_eq!(wd.conflicted_texts[1].new, None);
    assert_eq!(changes(&wd.conflicted[2]), ["+g"]);
    assert_eq!(changes(&wd.conflicted[3]), ["+g"]);
}

/// git-lfs stores a pointer in place of the file, and staging part of an
/// untracked file stores the pointer too. This needs `git lfs`, so it
/// skips itself without it.
#[tokio::test]
async fn untracked_files_in_git_lfs() {
    let s = Scratch::new();
    let lfs = std::process::Command::new("git")
        .current_dir(s.path())
        .args(["lfs", "install", "--local"])
        .output();
    if !lfs.is_ok_and(|o| o.status.success()) {
        eprintln!("skipped: git-lfs isn't installed");
        return;
    }
    s.write(
        ".gitattributes",
        "*.csv filter=lfs diff=lfs merge=lfs -text\n",
    );
    s.commit_all("attrs");
    s.write("a.csv", "id,name\n1,alice\n");
    s.write("b.csv", "id,name\n1,alice\n");
    s.sh(&["add", "a.csv"]);
    let wd = load(&s).await;
    let b = &wd.untracked[find(&wd.untracked, "b.csv")];
    assert!(changes(b)[0].starts_with("+version https://git-lfs"));
    stage(&s, b, &[]).await;
    assert_eq!(s.index("b.csv"), s.index("a.csv"));
    s.sh(&["commit", "-q", "-m", "both"]);
    assert_eq!(s.sh(&["lfs", "ls-files", "--name-only"]), "a.csv\nb.csv\n");
}

/// Rust lines 1 to 30, with lines 5 and 15 changed when `changed` is set.
/// With three lines of context, the changes make hunks of lines 2 to 8
/// and 12 to 18.
fn rust(changed: bool, eol: &str) -> String {
    (1..=30)
        .map(|i| match i {
            5 | 15 if changed => format!("let v{i} = {i} + 1;{eol}"),
            _ => format!("let v{i} = {i};{eol}"),
        })
        .collect()
}

/// Check the texts of the unstaged file `path` against git's diff: its
/// new side is `new`, the line above the first hunk can be shown, and
/// every added line gets colors.
async fn check_unstaged(s: &Scratch, path: &str, new: &str) {
    let wd = load(s).await;
    let i = find(&wd.unstaged, path);
    let (f, texts) = (&wd.unstaged[i], &wd.unstaged_texts[i]);
    assert_eq!(texts.new.as_deref(), Some(new), "the new side of {path}");

    let first = f.hunks[0].new_start;
    let choices = Choices::from([(first - 1, true)]);
    let view = context::view(&f.hunks, texts, Side::New, &choices);
    assert_eq!(
        view.groups[0].header.new_start,
        first - 1,
        "the edge of {path}"
    );

    let job = highlight::Job {
        key: highlight::Key {
            generation: 0,
            section: 0,
            file: 0,
        },
        path: path.into(),
        hunks: f.hunks.clone(),
        old: texts.old.clone(),
        new: texts.new.clone(),
    };
    let colors = highlight::highlight(&job).expect("colors");
    for (h, hunk) in f.hunks.iter().enumerate() {
        for (l, line) in hunk.lines.iter().enumerate() {
            if line.kind == LineKind::Add {
                assert!(!colors.lines[h][l].is_empty(), "colors of {:?}", line.text);
            }
        }
    }
}

/// The new side of an unstaged file is the file as git sees it, after
/// `core.autocrlf` or the `eol` attribute took out its carriage returns.
#[tokio::test]
async fn unstaged_texts_without_carriage_returns() {
    let s = Scratch::new();
    s.sh(&["config", "core.autocrlf", "input"]);
    s.write("a.rs", &rust(false, "\n"));
    s.commit_all("init");
    s.write("a.rs", &rust(true, "\r\n"));
    check_unstaged(&s, "a.rs", &rust(true, "\n")).await;

    let s = Scratch::new();
    s.write(".gitattributes", "*.rs text eol=crlf\n");
    s.write("a.rs", &rust(false, "\n"));
    s.commit_all("init");
    s.write("a.rs", &rust(true, "\r\n"));
    check_unstaged(&s, "a.rs", &rust(true, "\n")).await;
}

/// With the `ident` attribute, git collapses `$Id: ... $` on disk back to
/// `$Id$`.
#[tokio::test]
async fn unstaged_texts_with_ident() {
    let s = Scratch::new();
    s.write(".gitattributes", "*.rs ident\n");
    // The ident line is line 2, right above the first hunk.
    let with_id = |text: String| text.replacen("\n", "\n// $Id$\n", 1);
    s.write("a.rs", &with_id(rust(false, "\n")));
    s.commit_all("init");
    std::fs::remove_file(s.file("a.rs")).expect("rm");
    s.sh(&["checkout", "--", "a.rs"]);
    let expanded = s.read("a.rs");
    assert!(expanded.contains("$Id: "));
    s.write("a.rs", &expanded.replace("= 5;", "= 5 + 1;"));
    check_unstaged(
        &s,
        "a.rs",
        &with_id(rust(true, "\n")).replace("= 15 + 1;", "= 15;"),
    )
    .await;
}

/// A file in another encoding has NUL bytes on disk, so it would look
/// binary, but git diffs it as UTF-8 text.
#[tokio::test]
async fn unstaged_texts_in_another_encoding() {
    let s = Scratch::new();
    s.write(
        ".gitattributes",
        "*.rs text working-tree-encoding=UTF-16LE\n",
    );
    s.commit_all("attrs");
    std::fs::write(s.file("a.rs"), utf16(&rust(false, "\n"))).expect("write");
    s.commit_all("init");
    std::fs::write(s.file("a.rs"), utf16(&rust(true, "\n"))).expect("write");
    check_unstaged(&s, "a.rs", &rust(true, "\n")).await;
}

/// A clean filter that drops a line would move every line after it in a
/// text read from disk.
#[tokio::test]
async fn unstaged_texts_through_a_filter_that_drops_lines() {
    let s = Scratch::new();
    s.sh(&["config", "filter.local.clean", "sed /LOCAL/d"]);
    s.write(".gitattributes", "*.rs filter=local\n");
    s.write("a.rs", &rust(false, "\n"));
    s.commit_all("init");
    s.write("a.rs", &format!("// LOCAL debugging\n{}", rust(true, "\n")));
    check_unstaged(&s, "a.rs", &rust(true, "\n")).await;
}

/// The error of each file, by path.
fn errors(files: &[Arc<FileDiff>]) -> Vec<(String, Option<&str>)> {
    files
        .iter()
        .map(|f| (f.path().to_string(), f.error.as_deref()))
        .collect()
}

/// Git's diff stops at a file whose required filter fails, as git-lfs's
/// does when git-lfs isn't installed. The other files still have theirs.
#[tokio::test]
async fn a_failing_filter_only_hides_its_own_files() {
    let s = Scratch::new();
    s.write(".gitattributes", "*.bad filter=bad\n");
    for f in ["a", "b.bad", "c", "d", "e.bad", "gone"] {
        s.write(f, "old\n");
    }
    s.commit_all("init");
    s.sh(&["config", "filter.bad.clean", "false"]);
    s.sh(&["config", "filter.bad.required", "true"]);
    for f in ["a", "b.bad", "c", "d", "e.bad", "u.bad", "v", "w"] {
        s.write(f, "new\nlines\n");
    }
    std::fs::remove_file(s.file("gone")).expect("remove");

    let wd = load(&s).await;
    let why = |path: &str| {
        format!(
            "Could not diff: external filter 'false' failed 1; \
             error: external filter 'false' failed; \
             fatal: {path}: clean filter 'bad' failed"
        )
    };
    let (b, e, u) = (why("b.bad"), why("e.bad"), why("u.bad"));
    let want = [
        ("a", None),
        ("b.bad", Some(&*b)),
        ("c", None),
        ("d", None),
        ("e.bad", Some(&*e)),
        ("gone", None),
    ];
    assert_eq!(
        errors(&wd.unstaged),
        want.map(|(path, why)| (path.to_owned(), why))
    );
    let want = [("u.bad", Some(&*u)), ("v", None), ("w", None)];
    assert_eq!(
        errors(&wd.untracked),
        want.map(|(path, why)| (path.to_owned(), why))
    );
    for f in wd.unstaged.iter().chain(&wd.untracked) {
        let want = match (f.path().to_string().as_str(), f.status) {
            (_, _) if f.error.is_some() => (0, 0),
            (_, FileStatus::Untracked) => (2, 0),
            (_, FileStatus::Deleted) => (0, 1),
            _ => (2, 1),
        };
        assert_eq!(f.added_removed(), want, "{}", f.path());
    }
    // A file without a diff has no text either, rather than an empty one.
    let i = find(&wd.untracked, "u.bad");
    assert_eq!(wd.untracked_texts[i].new, None);
}

/// Many files that git can't diff don't make loading run git without end,
/// and none of them go missing.
#[tokio::test]
async fn many_files_with_a_failing_filter() {
    let s = Scratch::new();
    s.write(".gitattributes", "*.bad filter=bad\n");
    s.commit_all("init");
    s.sh(&["config", "filter.bad.clean", "false"]);
    s.sh(&["config", "filter.bad.required", "true"]);
    for i in 0..150 {
        s.write(&format!("{i:03}.bad"), "text\n");
    }
    let wd = load(&s).await;
    assert_eq!(wd.untracked.len(), 150);
    assert!(wd.untracked.iter().all(|f| f.error.is_some()));
}

/// Files that the user may not read show why they have no diff, and the
/// others have theirs.
#[tokio::test]
async fn unreadable_files_only_hide_themselves() {
    use std::os::unix::fs::PermissionsExt as _;
    let s = Scratch::new();
    s.write("a", "old\n");
    s.write("b", "old\n");
    s.commit_all("init");
    for f in ["a", "b", "u", "v"] {
        s.write(f, "new\n");
    }
    for f in ["a", "u"] {
        std::fs::set_permissions(s.file(f), std::fs::Permissions::from_mode(0o0)).expect("chmod");
    }
    if std::fs::read(s.file("a")).is_ok() {
        eprintln!("skipped: root can read every file");
        return;
    }
    let wd = load(&s).await;
    for (files, bad) in [(&wd.unstaged, "a"), (&wd.untracked, "u")] {
        assert_eq!(files.len(), 2);
        let why = files[0].error.as_deref().expect("error");
        assert_eq!(files[0].path(), bad);
        assert!(why.contains("Permission denied"), "{why}");
        assert_eq!(files[1].error, None);
        assert_eq!(files[1].added_removed().0, 1);
    }
}
