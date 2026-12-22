use crate::common;

use std::sync::Arc;

use common::Scratch;
use tergi::git::ObjectId;
use tergi::git::commit;
use tergi::git::diff::{FileDiff, FileStatus, LineKind, parse_unified};
use tergi::git::ops::{ApplyMode, apply_lines};
use tergi::git::workdir::{Workdir, load_full_diff};

async fn unstaged(s: &Scratch, path: &str) -> FileDiff {
    let wd = Workdir::load(&s.git, 3, 100_000).await.expect("load");
    let f = wd
        .unstaged
        .into_iter()
        .chain(wd.untracked)
        .find(|f| f.path() == path);
    Arc::unwrap_or_clone(f.expect("file in diff"))
}

async fn staged(s: &Scratch, path: &str) -> FileDiff {
    let wd = Workdir::load(&s.git, 3, 100_000).await.expect("load");
    Arc::unwrap_or_clone(
        wd.staged
            .into_iter()
            .find(|f| f.path() == path)
            .expect("file in diff"),
    )
}

/// Select changed lines whose text is in `texts`.
fn select<'a>(f: &'a FileDiff, texts: &'a [&str]) -> impl Fn(usize, usize) -> bool + 'a {
    move |h, l| {
        let line = &f.hunks[h].lines[l];
        line.kind != LineKind::Context && texts.contains(&line.text.as_str())
    }
}

#[tokio::test]
async fn stage_single_added_line() {
    let s = Scratch::new();
    s.write("f.txt", "a\nb\nc\n");
    s.commit_all("init");
    s.write("f.txt", "a\nx\nb\ny\nc\n");
    let f = unstaged(&s, "f.txt").await;
    apply_lines(&s.git, &f, ApplyMode::Stage, &select(&f, &["y"]))
        .await
        .expect("stage");
    assert_eq!(s.index("f.txt"), "a\nb\ny\nc\n");
    assert_eq!(s.read("f.txt"), "a\nx\nb\ny\nc\n");
}

#[tokio::test]
async fn stage_part_of_a_replacement() {
    let s = Scratch::new();
    s.write("f.txt", "1\n2\n3\n4\n5\n");
    s.commit_all("init");
    s.write("f.txt", "1\nTWO\nTHREE\n4\n5\n");
    let f = unstaged(&s, "f.txt").await;
    // Replace only "3" with "THREE".
    apply_lines(&s.git, &f, ApplyMode::Stage, &select(&f, &["3", "THREE"]))
        .await
        .expect("stage");
    assert_eq!(s.index("f.txt"), "1\n2\nTHREE\n4\n5\n");
}

#[tokio::test]
async fn stage_lines_across_hunks() {
    let s = Scratch::new();
    let base: String = (1..=30).map(|i| format!("{i}\n")).collect();
    s.write("f.txt", &base);
    s.commit_all("init");
    let changed = base
        .replacen("2\n", "two\n", 1)
        .replace("\n25\n", "\n25\nnew\n");
    s.write("f.txt", &changed);
    let f = unstaged(&s, "f.txt").await;
    assert_eq!(f.hunks.len(), 2);
    // Only the second hunk's addition. The first hunk's offset must not matter.
    apply_lines(&s.git, &f, ApplyMode::Stage, &select(&f, &["new"]))
        .await
        .expect("stage");
    assert_eq!(s.index("f.txt"), base.replace("\n25\n", "\n25\nnew\n"));
}

#[tokio::test]
async fn unstage_some_lines() {
    let s = Scratch::new();
    s.write("f.txt", "a\nb\nc\n");
    s.commit_all("init");
    s.write("f.txt", "a\nB\nc\nd\n");
    s.sh(&["add", "f.txt"]);
    let f = staged(&s, "f.txt").await;
    apply_lines(&s.git, &f, ApplyMode::Unstage, &select(&f, &["d"]))
        .await
        .expect("unstage");
    assert_eq!(s.index("f.txt"), "a\nB\nc\n");
    // The working tree is untouched.
    assert_eq!(s.read("f.txt"), "a\nB\nc\nd\n");
}

#[tokio::test]
async fn discard_some_lines() {
    let s = Scratch::new();
    s.write("f.txt", "a\nb\nc\n");
    s.commit_all("init");
    s.write("f.txt", "a\nB\nc\nd\n");
    let f = unstaged(&s, "f.txt").await;
    apply_lines(&s.git, &f, ApplyMode::Discard, &select(&f, &["b", "B"]))
        .await
        .expect("discard");
    assert_eq!(s.read("f.txt"), "a\nb\nc\nd\n");
}

#[tokio::test]
async fn stage_part_of_untracked_file() {
    let s = Scratch::new();
    s.write("keep.txt", "x\n");
    s.commit_all("init");
    s.write("new.txt", "one\ntwo\nthree\n");
    let f = unstaged(&s, "new.txt").await;
    apply_lines(&s.git, &f, ApplyMode::Stage, &select(&f, &["one", "three"]))
        .await
        .expect("stage");
    assert_eq!(s.index("new.txt"), "one\nthree\n");
}

#[tokio::test]
async fn unstage_part_of_new_file() {
    let s = Scratch::new();
    s.write("keep.txt", "x\n");
    s.commit_all("init");
    s.write("new.txt", "one\ntwo\nthree\n");
    s.sh(&["add", "new.txt"]);
    let f = staged(&s, "new.txt").await;
    apply_lines(&s.git, &f, ApplyMode::Unstage, &select(&f, &["two"]))
        .await
        .expect("unstage");
    assert_eq!(s.index("new.txt"), "one\nthree\n");
}

#[tokio::test]
async fn stage_part_of_deletion() {
    let s = Scratch::new();
    s.write("f.txt", "a\nb\nc\n");
    s.commit_all("init");
    std::fs::remove_file(s.file("f.txt")).expect("rm");
    let f = unstaged(&s, "f.txt").await;
    apply_lines(&s.git, &f, ApplyMode::Stage, &select(&f, &["b"]))
        .await
        .expect("stage");
    assert_eq!(s.index("f.txt"), "a\nc\n");
}

#[tokio::test]
async fn stage_whole_deletion_through_patch() {
    let s = Scratch::new();
    s.write("f.txt", "a\nb\n");
    s.write("g.txt", "keep\n");
    s.commit_all("init");
    std::fs::remove_file(s.file("f.txt")).expect("rm");
    let f = unstaged(&s, "f.txt").await;
    apply_lines(&s.git, &f, ApplyMode::Stage, &|_, _| true)
        .await
        .expect("stage");
    let out = s.sh(&["diff", "--cached", "--name-status"]);
    assert_eq!(out.trim(), "D\tf.txt");
}

#[tokio::test]
async fn no_newline_at_end() {
    let s = Scratch::new();
    s.write("f.txt", "a\nb");
    s.commit_all("init");
    s.write("f.txt", "a\nb\nc");
    let f = unstaged(&s, "f.txt").await;
    // Taking the whole change at the end of the file works.
    apply_lines(&s.git, &f, ApplyMode::Stage, &select(&f, &["b", "c"]))
        .await
        .expect("stage");
    assert_eq!(s.index("f.txt"), "a\nb\nc");
}

#[tokio::test]
async fn splitting_last_line_change_is_refused() {
    let s = Scratch::new();
    s.write("f.txt", "a\nb");
    s.commit_all("init");
    s.write("f.txt", "a\nb\nc");
    let f = unstaged(&s, "f.txt").await;
    // Selecting only "+b" (with newline) but not "-b" (without) can't work.
    let only_add_b = |h: usize, l: usize| {
        let line = &f.hunks[h].lines[l];
        line.kind == LineKind::Add && line.text == "b"
    };
    assert!(
        apply_lines(&s.git, &f, ApplyMode::Stage, &only_add_b)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn remove_last_line_without_newline_or_context() {
    // The line before has the same text. Without context lines, git apply
    // has to go by the hunk header to tell the two apart.
    let s = Scratch::new();
    s.write("f.txt", "a\nb\nb");
    s.commit_all("init");
    s.write("f.txt", "a\nb\n");
    let f = Workdir::load(&s.git, 0, 100_000)
        .await
        .expect("load")
        .unstaged
        .remove(0);
    apply_lines(&s.git, &f, ApplyMode::Stage, &|_, _| true)
        .await
        .expect("stage");
    assert_eq!(s.index("f.txt"), "a\nb\n");

    s.commit_all("remove");
    s.write("f.txt", "a\nb\nb");
    s.sh(&["add", "f.txt"]);
    let f = Workdir::load(&s.git, 0, 100_000)
        .await
        .expect("load")
        .staged
        .remove(0);
    apply_lines(&s.git, &f, ApplyMode::Unstage, &|_, _| true)
        .await
        .expect("unstage");
    assert_eq!(s.index("f.txt"), "a\nb\n");
}

#[tokio::test]
async fn crlf_lines() {
    let s = Scratch::new();
    s.write("f.txt", "a\r\nb\r\nc\r\n");
    s.commit_all("init");
    s.write("f.txt", "a\r\nB\r\nc\r\nd\r\n");
    let f = unstaged(&s, "f.txt").await;
    apply_lines(&s.git, &f, ApplyMode::Stage, &select(&f, &["d\r"]))
        .await
        .expect("stage");
    assert_eq!(s.index("f.txt"), "a\r\nb\r\nc\r\nd\r\n");
}

#[tokio::test]
async fn paths_with_spaces_and_unicode() {
    let s = Scratch::new();
    s.write("dir with space/fïle.txt", "a\n");
    s.commit_all("init");
    s.write("dir with space/fïle.txt", "a\nb\nc\n");
    let f = unstaged(&s, "dir with space/fïle.txt").await;
    apply_lines(&s.git, &f, ApplyMode::Stage, &select(&f, &["c"]))
        .await
        .expect("stage");
    assert_eq!(s.index("dir with space/fïle.txt"), "a\nc\n");
}

#[tokio::test]
async fn every_single_line_of_a_mixed_hunk() {
    // Stage each changed line on its own, from a fresh state, and check the
    // index matches what we expect from applying just that line.
    let s = Scratch::new();
    let old = "1\n2\n3\n4\n5\n6\n";
    let new = "1\nX\n3\nY\nZ\n6\n7\n";
    s.write("f.txt", old);
    s.commit_all("init");
    s.write("f.txt", new);
    let f = unstaged(&s, "f.txt").await;
    let changed: Vec<(usize, usize)> = f
        .hunks
        .iter()
        .enumerate()
        .flat_map(|(h, hunk)| hunk.changed_lines().map(move |l| (h, l)))
        .collect();
    for &(h, l) in &changed {
        s.sh(&["reset", "-q"]);
        let line = f.hunks[h].lines[l].clone();
        apply_lines(&s.git, &f, ApplyMode::Stage, &|a, b| (a, b) == (h, l))
            .await
            .expect("stage");
        let idx = s.index("f.txt");
        match line.kind {
            LineKind::Del => assert!(!idx.lines().any(|x| x == line.text), "{idx:?}"),
            LineKind::Add => assert!(idx.lines().any(|x| x == line.text), "{idx:?}"),
            LineKind::Context => unreachable!(),
        }
        // Everything not touched stays as it was.
        assert_eq!(
            idx.lines().count(),
            old.lines().count() + usize::from(line.kind == LineKind::Add)
                - usize::from(line.kind == LineKind::Del)
        );
    }
}

/// What a file should contain after applying only the selected changes.
/// Going forward, the result is the old file plus the selected changes. In
/// reverse, it's the new file minus them.
fn expected(
    f: &FileDiff,
    base: &str,
    selected: &dyn Fn(usize, usize) -> bool,
    reverse: bool,
) -> String {
    let base: Vec<&str> = base.lines().collect();
    let mut out: Vec<&str> = Vec::new();
    let mut pos = 0;
    for (hi, h) in f.hunks.iter().enumerate() {
        let (start, len) = if reverse {
            (h.new_start, h.new_len)
        } else {
            (h.old_start, h.old_len)
        };
        // For an empty range the header gives the line before it.
        let first = if len == 0 {
            start as usize
        } else {
            start as usize - 1
        };
        out.extend(&base[pos..first]);
        pos = first + len as usize;
        for (li, line) in h.lines.iter().enumerate() {
            let keep = match (line.kind, reverse) {
                (LineKind::Context, _) => true,
                (LineKind::Add, false) | (LineKind::Del, true) => selected(hi, li),
                (LineKind::Del, false) | (LineKind::Add, true) => !selected(hi, li),
            };
            if keep {
                out.push(&line.text);
            }
        }
    }
    out.extend(&base[pos..]);
    out.iter().map(|l| format!("{l}\n")).collect()
}

#[tokio::test]
async fn every_selection_with_every_context_size() {
    // Repeated lines make it matter exactly where a hunk is applied, most of
    // all without context lines.
    let cases = [
        (
            "1\n2\n3\n4\n5\n6\n7\n8\n9\n",
            "1\nA\n3\n4\n6\n7\nB\nC\n8\n9\n",
        ),
        ("x\nx\nx\nx\nx\nx\n", "x\nx\ny\nx\nx\nx\nx\nz\n"),
        ("a\nb\na\nb\na\nb\n", "b\na\nb\nc\na\n"),
        ("a\nb\nc\n", "new\na\nb\n"),
    ];
    for (old, new) in cases {
        let s = Scratch::new();
        s.write("f.txt", old);
        s.commit_all("init");
        for context in [0, 1, 3] {
            s.write("f.txt", new);
            s.sh(&["reset", "-q"]);
            let load = async || Workdir::load(&s.git, context, 100_000).await.expect("load");
            let f = load().await.unstaged.remove(0);
            let changed: Vec<(usize, usize)> = f
                .hunks
                .iter()
                .enumerate()
                .flat_map(|(h, hunk)| hunk.changed_lines().map(move |l| (h, l)))
                .collect();
            assert!(changed.len() <= 7, "too many subsets to try");
            s.sh(&["add", "f.txt"]);
            let staged = load().await.staged.remove(0);
            assert_eq!(staged, f);
            for mask in 1u32..(1 << changed.len()) {
                let sel = |h: usize, l: usize| {
                    changed
                        .iter()
                        .position(|&c| c == (h, l))
                        .is_some_and(|i| mask & (1 << i) != 0)
                };
                let what = format!("{old:?} to {new:?}, context {context}, selection {mask:b}");

                s.sh(&["reset", "-q"]);
                apply_lines(&s.git, &f, ApplyMode::Stage, &sel)
                    .await
                    .unwrap_or_else(|e| panic!("stage {what}: {e:#}"));
                assert_eq!(
                    s.index("f.txt"),
                    expected(&f, old, &sel, false),
                    "stage {what}"
                );

                s.sh(&["add", "f.txt"]);
                apply_lines(&s.git, &f, ApplyMode::Unstage, &sel)
                    .await
                    .unwrap_or_else(|e| panic!("unstage {what}: {e:#}"));
                assert_eq!(
                    s.index("f.txt"),
                    expected(&f, new, &sel, true),
                    "unstage {what}"
                );

                s.sh(&["reset", "-q"]);
                apply_lines(&s.git, &f, ApplyMode::Discard, &sel)
                    .await
                    .unwrap_or_else(|e| panic!("discard {what}: {e:#}"));
                assert_eq!(
                    s.read("f.txt"),
                    expected(&f, new, &sel, true),
                    "discard {what}"
                );
                s.write("f.txt", new);
            }
        }
    }
}

/// The staged content of a file, as bytes.
fn index_bytes(s: &Scratch, path: &str) -> Vec<u8> {
    let out = std::process::Command::new("git")
        .current_dir(s.path())
        .args(["show", &format!(":{path}")])
        .output()
        .expect("run git");
    assert!(out.status.success(), "git show :{path} failed");
    out.stdout
}

#[tokio::test]
async fn lines_in_a_file_that_is_not_utf8() {
    // Latin-1, where "\xe9" is "é". Lines show up with U+FFFD in place of
    // the bytes that aren't UTF-8, but the patch must use the real bytes.
    let old: &[u8] = b"caf\xe9\nna\xefve\nr\xe9sum\xe9\n";
    let new: &[u8] = b"caf\xe9\nNA\xcfVE\nr\xe9sum\xe9\nd\xe9j\xe0\n";
    let s = Scratch::new();
    std::fs::write(s.file("f.txt"), old).expect("write");
    s.commit_all("init");
    std::fs::write(s.file("f.txt"), new).expect("write");

    let f = unstaged(&s, "f.txt").await;
    let sel = select(&f, &["d\u{fffd}j\u{fffd}"]);
    apply_lines(&s.git, &f, ApplyMode::Stage, &sel)
        .await
        .expect("stage");
    assert_eq!(
        index_bytes(&s, "f.txt"),
        b"caf\xe9\nna\xefve\nr\xe9sum\xe9\nd\xe9j\xe0\n"
    );

    let f = staged(&s, "f.txt").await;
    apply_lines(
        &s.git,
        &f,
        ApplyMode::Unstage,
        &select(&f, &["d\u{fffd}j\u{fffd}"]),
    )
    .await
    .expect("unstage");
    assert_eq!(index_bytes(&s, "f.txt"), old);

    let f = unstaged(&s, "f.txt").await;
    let sel = select(&f, &["na\u{fffd}ve", "NA\u{fffd}VE"]);
    apply_lines(&s.git, &f, ApplyMode::Discard, &sel)
        .await
        .expect("discard");
    assert_eq!(
        std::fs::read(s.file("f.txt")).expect("read"),
        b"caf\xe9\nna\xefve\nr\xe9sum\xe9\nd\xe9j\xe0\n"
    );
}

#[tokio::test]
async fn lines_in_an_untracked_file_that_is_not_utf8() {
    let s = Scratch::new();
    s.write("keep.txt", "x\n");
    s.commit_all("init");
    std::fs::write(s.file("new.txt"), b"caf\xe9\nthe\nd\xe9j\xe0\n").expect("write");
    let f = unstaged(&s, "new.txt").await;
    apply_lines(
        &s.git,
        &f,
        ApplyMode::Stage,
        &select(&f, &["caf\u{fffd}", "d\u{fffd}j\u{fffd}"]),
    )
    .await
    .expect("stage");
    assert_eq!(index_bytes(&s, "new.txt"), b"caf\xe9\nd\xe9j\xe0\n");
}

/// Highlighting needs the whole file on each side of a diff. For staged
/// files those come from HEAD and the index, not from the disk.
#[tokio::test]
async fn texts_for_staged_and_unstaged_files() {
    let s = Scratch::new();
    s.write("both.rs", "a\nb\n");
    s.write("gone.rs", "gone\n");
    s.commit_all("init");
    s.write("both.rs", "a\nstaged\n");
    s.write("new file é.rs", "new\n");
    std::fs::write(s.file("bin"), b"\0binary").expect("write");
    s.sh(&["add", "-A"]);
    s.sh(&["rm", "-q", "gone.rs"]);
    s.write("both.rs", "a\nstaged\nunstaged\n");

    let wd = Workdir::load(&s.git, 3, 100_000).await.expect("load");
    let texts = |files: &[Arc<FileDiff>], all: &[tergi::git::diff::FileTexts], path: &str| {
        let i = files.iter().position(|f| f.path() == path).expect("file");
        let t = &all[i];
        (
            t.old.as_deref().map(str::to_string),
            t.new.as_deref().map(str::to_string),
        )
    };
    let some = |t: &str| Some(t.to_string());
    let staged = |path| texts(&wd.staged, &wd.staged_texts, path);
    assert_eq!(staged("both.rs"), (some("a\nb\n"), some("a\nstaged\n")));
    assert_eq!(staged("new file é.rs"), (None, some("new\n")));
    assert_eq!(staged("gone.rs"), (some("gone\n"), None));
    assert_eq!(staged("bin"), (None, None));
    assert_eq!(
        texts(&wd.unstaged, &wd.unstaged_texts, "both.rs"),
        (some("a\nstaged\n"), some("a\nstaged\nunstaged\n"))
    );
}

/// Before the first commit there is no HEAD to read the old side from.
#[tokio::test]
async fn texts_for_staged_files_before_the_first_commit() {
    let s = Scratch::new();
    s.write("f.rs", "f\n");
    s.sh(&["add", "f.rs"]);
    let wd = Workdir::load(&s.git, 3, 100_000).await.expect("load");
    assert_eq!(wd.staged_texts.len(), 1);
    assert_eq!(wd.staged_texts[0].old, None);
    assert_eq!(wd.staged_texts[0].new.as_deref(), Some("f\n"));
}

/// A conflicted file's text is what's on disk, conflict markers and all.
#[tokio::test]
async fn texts_for_conflicted_files() {
    let s = Scratch::new();
    s.write("f.rs", "a\n");
    s.commit_all("init");
    s.sh(&["checkout", "-q", "-b", "other"]);
    s.write("f.rs", "b\n");
    s.commit_all("b");
    s.sh(&["checkout", "-q", "-"]);
    s.write("f.rs", "c\n");
    s.commit_all("c");
    // The merge fails because it leaves a conflict.
    let _ = s.git.run(&["merge", "-q", "--no-edit", "other"]).await;

    let wd = Workdir::load(&s.git, 3, 100_000).await.expect("load");
    assert_eq!(wd.conflicted.len(), 1);
    assert_eq!(wd.conflicted_texts[0].old, None);
    assert_eq!(
        wd.conflicted_texts[0].new.as_deref(),
        Some(&*s.read("f.rs"))
    );
    assert!(s.read("f.rs").contains("<<<<<<<"));
}

/// Text files have their texts whatever their size, and binary files
/// have none.
#[tokio::test]
async fn texts_of_large_files() {
    let s = Scratch::new();
    // Over 4 MiB, but on few lines, so that the line limit doesn't apply.
    let big = format!("{}\n", "x".repeat(1 << 20)).repeat(5);
    s.write("staged.rs", "old\n");
    s.write("unstaged.rs", "old\n");
    s.commit_all("init");
    s.write("staged.rs", &big);
    s.sh(&["add", "staged.rs"]);
    s.write("unstaged.rs", &big);
    s.write("untracked.rs", &big);
    let mut bin = big.clone().into_bytes();
    bin[100] = 0;
    std::fs::write(s.file("untracked.bin"), &bin).expect("write");

    let wd = Workdir::load(&s.git, 3, 100_000).await.expect("load");
    let find = |files: &[Arc<FileDiff>], path: &str| {
        files
            .iter()
            .position(|f| f.path() == path)
            .expect("file in diff")
    };
    let i = find(&wd.staged, "staged.rs");
    assert!(!wd.staged[i].too_large);
    assert_eq!(wd.staged_texts[i].new.as_deref(), Some(&*big));
    let i = find(&wd.unstaged, "unstaged.rs");
    assert!(!wd.unstaged[i].too_large);
    assert_eq!(wd.unstaged_texts[i].new.as_deref(), Some(&*big));
    let i = find(&wd.untracked, "untracked.rs");
    assert!(!wd.untracked[i].too_large);
    assert!(!wd.untracked[i].hunks.is_empty());
    assert_eq!(wd.untracked_texts[i].new.as_deref(), Some(&*big));
    let i = find(&wd.untracked, "untracked.bin");
    assert!(wd.untracked[i].binary);
    assert_eq!(wd.untracked_texts[i].new, None);
}

/// The id of a staged submodule names a commit that isn't in the
/// repository. Git says it's missing, and the blobs after it are still
/// read.
#[tokio::test]
async fn texts_after_a_missing_submodule_commit() {
    let s = Scratch::new();
    s.write("b.rs", "b\n");
    let head = s.commit_all("init");
    let missing = "1".repeat(head.len());
    s.sh(&[
        "update-index",
        "--add",
        "--cacheinfo",
        &format!("160000,{missing},a-sub"),
    ]);
    s.write("b.rs", "b\nc\n");
    s.sh(&["add", "b.rs"]);

    let wd = Workdir::load(&s.git, 3, 100_000).await.expect("load");
    let paths: Vec<String> = wd.staged.iter().map(|f| f.path().to_string()).collect();
    assert_eq!(paths, ["a-sub", "b.rs"]);
    assert_eq!(wd.staged_texts[0].new, None);
    assert_eq!(wd.staged_texts[1].old.as_deref(), Some("b\n"));
    assert_eq!(wd.staged_texts[1].new.as_deref(), Some("b\nc\n"));
}

/// Ten numbered lines.
fn numbers() -> String {
    (1..=10).map(|i| format!("{i}\n")).collect()
}

/// A staged rename is one file. Unstaging its lines changes the file
/// where it is now, and the rename stays staged.
#[tokio::test]
async fn lines_of_a_staged_rename() {
    let s = Scratch::new();
    let text = numbers();
    s.write("old.txt", &text);
    s.commit_all("init");
    s.sh(&["mv", "old.txt", "new.txt"]);
    let changed = text.replace("2\n", "two\n").replace("9\n", "nine\n");
    s.write("new.txt", &changed);
    s.sh(&["add", "new.txt"]);

    let wd = Workdir::load(&s.git, 1, 100_000).await.expect("load");
    assert_eq!(wd.staged.len(), 1);
    let f = &wd.staged[0];
    assert_eq!(f.status, FileStatus::Renamed);
    assert_eq!(f.display_path(), "old.txt → new.txt");
    assert_eq!(f.renamed_from(), Some("old.txt".into()));
    assert_eq!(f.hunks.len(), 2);
    assert_eq!(wd.staged_texts[0].old.as_deref(), Some(&*text));
    assert_eq!(wd.staged_texts[0].new.as_deref(), Some(&*changed));

    apply_lines(&s.git, f, ApplyMode::Unstage, &select(f, &["2", "two"]))
        .await
        .expect("unstage");
    assert_eq!(s.index("new.txt"), text.replace("9\n", "nine\n"));
    assert_eq!(s.sh(&["ls-files", "old.txt"]), "");
    assert_eq!(s.read("new.txt"), changed);

    // With every line unstaged, the file is still renamed.
    let f = staged(&s, "new.txt").await;
    assert_eq!(f.status, FileStatus::Renamed);
    apply_lines(&s.git, &f, ApplyMode::Unstage, &|_, _| true)
        .await
        .expect("unstage");
    assert_eq!(s.index("new.txt"), text);
    let f = staged(&s, "new.txt").await;
    assert_eq!(f.status, FileStatus::Renamed);
    assert_eq!(f.renamed_from(), Some("old.txt".into()));
    assert!(f.hunks.is_empty());
}

/// With `diff.renames` set to `copies`, a staged copy is one file.
/// Unstaging its lines leaves the file it was copied from alone.
#[tokio::test]
async fn lines_of_a_staged_copy() {
    let s = Scratch::new();
    s.sh(&["config", "diff.renames", "copies"]);
    let text = numbers();
    s.write("a.txt", &text);
    s.commit_all("init");
    // Git only looks for copies of files that changed too.
    s.write("a.txt", &text.replace("10\n", "ten\n"));
    s.write("b.txt", &text.replace("2\n", "two\n"));
    s.sh(&["add", "-A"]);

    let f = staged(&s, "b.txt").await;
    assert_eq!(f.status, FileStatus::Copied);
    assert_eq!(f.display_path(), "a.txt → b.txt");
    assert_eq!(f.renamed_from(), None);
    apply_lines(&s.git, &f, ApplyMode::Unstage, &|_, _| true)
        .await
        .expect("unstage");
    assert_eq!(s.index("b.txt"), text);
    assert_eq!(s.index("a.txt"), text.replace("10\n", "ten\n"));
}

/// With `diff.renames` off, a staged rename is a deleted file and an
/// added one, as `git diff --cached` shows it.
#[tokio::test]
async fn staged_renames_follow_the_config() {
    let s = Scratch::new();
    s.sh(&["config", "diff.renames", "false"]);
    s.write("old.txt", &numbers());
    s.commit_all("init");
    s.sh(&["mv", "old.txt", "new.txt"]);
    let wd = Workdir::load(&s.git, 3, 100_000).await.expect("load");
    let files: Vec<(FileStatus, String)> = wd
        .staged
        .iter()
        .map(|f| (f.status, f.path().to_string()))
        .collect();
    assert_eq!(
        files,
        [
            (FileStatus::Added, "new.txt".into()),
            (FileStatus::Deleted, "old.txt".into())
        ]
    );
}

/// In the working tree, git can pair a deleted file with one added by
/// `git add -N`. The unstaged diff keeps them apart, because the added
/// file's index entry is empty, and the lines of the rename couldn't be
/// staged into it.
#[tokio::test]
async fn unstaged_changes_have_no_renames() {
    let s = Scratch::new();
    s.write("old.txt", &numbers());
    s.commit_all("init");
    std::fs::rename(s.file("old.txt"), s.file("new.txt")).expect("rename");
    s.sh(&["add", "-N", "new.txt"]);
    let wd = Workdir::load(&s.git, 3, 100_000).await.expect("load");
    let files: Vec<(FileStatus, String)> = wd
        .unstaged
        .iter()
        .map(|f| (f.status, f.path().to_string()))
        .collect();
    assert_eq!(
        files,
        [
            (FileStatus::Added, "new.txt".into()),
            (FileStatus::Deleted, "old.txt".into())
        ]
    );
    let f = unstaged(&s, "new.txt").await;
    apply_lines(&s.git, &f, ApplyMode::Stage, &select(&f, &["1", "2"]))
        .await
        .expect("stage");
    assert_eq!(s.index("new.txt"), "1\n2\n");
}

/// "Show anyway" finds a staged rename that was too large to show.
#[tokio::test]
async fn a_large_staged_rename_in_full() {
    let s = Scratch::new();
    let text = numbers();
    s.write("old.txt", &text);
    s.commit_all("init");
    s.sh(&["mv", "old.txt", "new.txt"]);
    s.write("new.txt", &text.replace("5\n", "five\n"));
    s.sh(&["add", "new.txt"]);
    let wd = Workdir::load(&s.git, 3, 2).await.expect("load");
    let f = &wd.staged[0];
    assert!(f.too_large);
    let (full, texts) = load_full_diff(&s.git, f, true, 3)
        .await
        .expect("load")
        .expect("the file");
    assert_eq!(
        texts.new.as_deref(),
        Some(text.replace("5\n", "five\n").as_str())
    );
    assert_eq!(full.status, FileStatus::Renamed);
    assert_eq!(full.display_path(), "old.txt → new.txt");
    assert!(!full.too_large);
    assert_eq!(full.added_removed(), (1, 1));
}

/// Git's diff says nothing about the contents of a file that didn't
/// change, not even whether they are binary. That's a rename or copy
/// without changes, or a change of mode alone. Such a file is still
/// marked binary when git would call it binary, by a NUL byte or by
/// the `binary` attribute, and its texts aren't read.
#[tokio::test]
async fn binary_files_without_changes() {
    use std::os::unix::fs::PermissionsExt as _;

    let s = Scratch::new();
    s.sh(&["config", "diff.renames", "copies"]);
    s.write(".gitattributes", "*.dat binary\n");
    s.write("a.bin", "a\0\n");
    s.write("b.txt", "b\n");
    s.write("c.dat", "c\n");
    s.write("d.bin", "d\0\n");
    s.write("e.bin", "e\0\n");
    s.write("f.txt", "f\n");
    s.write("g.bin", "g\0\n");
    s.commit_all("init");
    s.sh(&["mv", "a.bin", "renamed.bin"]);
    s.sh(&["mv", "b.txt", "renamed.txt"]);
    s.sh(&["mv", "c.dat", "renamed.dat"]);
    // Git only looks for copies of files that changed too.
    std::fs::copy(s.file("d.bin"), s.file("copied.bin")).expect("copy");
    s.write("d.bin", "d\0changed\n");
    let exec = || std::fs::Permissions::from_mode(0o755);
    for path in ["e.bin", "f.txt", "g.bin"] {
        std::fs::set_permissions(s.file(path), exec()).expect("chmod");
    }
    s.sh(&["add", "d.bin", "copied.bin", "e.bin", "f.txt"]);

    let wd = Workdir::load(&s.git, 3, 100_000).await.expect("load");
    let mut staged: Vec<(String, FileStatus, bool)> = wd
        .staged
        .iter()
        .map(|f| (f.display_path(), f.status, f.binary))
        .collect();
    staged.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        staged,
        [
            ("a.bin → renamed.bin".into(), FileStatus::Renamed, true),
            ("b.txt → renamed.txt".into(), FileStatus::Renamed, false),
            ("c.dat → renamed.dat".into(), FileStatus::Renamed, true),
            ("d.bin".into(), FileStatus::Modified, true),
            ("d.bin → copied.bin".into(), FileStatus::Copied, true),
            ("e.bin".into(), FileStatus::Modified, true),
            ("f.txt".into(), FileStatus::Modified, false),
        ]
    );
    let unstaged: Vec<(String, bool)> = wd
        .unstaged
        .iter()
        .map(|f| (f.path().to_string(), f.binary))
        .collect();
    assert_eq!(unstaged, [("g.bin".into(), true)]);
    for (f, t) in wd.staged.iter().zip(&wd.staged_texts) {
        if f.binary {
            assert_eq!((&t.old, &t.new), (&None, &None), "{}", f.path());
        }
    }
    assert_eq!(wd.unstaged_texts[0].old, None);
    assert_eq!(wd.unstaged_texts[0].new, None);
}

/// A commit's diff decides which files are binary as `git show` does: by
/// the `diff` attribute, and by a NUL byte only without it. So a file
/// reads the same in a commit as it did while it was staged.
#[tokio::test]
async fn commit_diffs_follow_the_diff_attribute() {
    let s = Scratch::new();
    s.write(".gitattributes", "*.lock -diff\n*.nul diff\n");
    let files = ["a.lock", "b.nul", "c.bin", "d.txt"];
    for (path, text) in files.iter().zip(["a\n", "b\0\n", "c\0\n", "d\n"]) {
        s.write(path, text);
    }
    s.commit_all("init");
    for path in files {
        s.write(path, &format!("{}changed\n", s.read(path)));
    }
    s.sh(&["add", "-A"]);
    let wd = Workdir::load(&s.git, 3, 100_000).await.expect("load");
    let id = ObjectId::from_hex(s.commit_all("next").as_bytes()).expect("id");
    let detail = commit::load(&s.git, id, 3, 100_000).await.expect("commit");

    let flags = |files: &[Arc<FileDiff>]| -> Vec<(String, bool, usize)> {
        files
            .iter()
            .map(|f| (f.path().to_string(), f.binary, f.hunks.len()))
            .collect()
    };
    let want: Vec<(String, bool, usize)> = [
        ("a.lock", true, 0),
        ("b.nul", false, 1),
        ("c.bin", true, 0),
        ("d.txt", false, 1),
    ]
    .map(|(p, b, n)| (p.to_string(), b, n))
    .into();
    assert_eq!(flags(&detail.files), want);
    assert_eq!(flags(&wd.staged), want);
    for (f, t) in detail.files.iter().zip(&detail.texts) {
        let texts = (t.old.is_some(), t.new.is_some());
        assert_eq!(texts, (!f.binary, !f.binary), "{}", f.path());
    }
}

/// The staged and unstaged diffs come from git's plumbing, which doesn't
/// read the settings that decide which lines a diff pairs up. tergi
/// passes them on, so its hunks are the ones `git diff` shows. Myers,
/// patience and histogram each split the first change differently, and
/// the indent heuristic moves the blank line in the second. The diffs of
/// commits follow them too.
#[tokio::test]
async fn diffs_follow_the_users_diff_settings() {
    let (old, new) = ("z\nx\nz\nz\n}\ny\n", "z\n}\nz\n}\nz\nx\n");
    let (old2, new2) = (
        "b {\n  z\n  z\n  z\na {\n",
        "b {\n  z\n\n  z\n  z\n  z\na {\n",
    );
    type Case<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str)]);
    let cases: &[Case] = &[
        (old, new, &[]),
        (old, new, &[("diff.algorithm", "patience")]),
        (old, new, &[("diff.algorithm", "histogram")]),
        (old2, new2, &[]),
        (old2, new2, &[("diff.indentHeuristic", "false")]),
    ];
    let mut seen = Vec::new();
    for (old, new, settings) in cases {
        let s = Scratch::new();
        for (key, value) in *settings {
            s.sh(&["config", key, value]);
        }
        s.write("staged.txt", old);
        s.write("unstaged.txt", old);
        s.commit_all("init");
        s.write("staged.txt", new);
        s.write("unstaged.txt", new);
        s.sh(&["add", "staged.txt"]);
        let wd = Workdir::load(&s.git, 3, 100_000).await.expect("load");
        let want = |args: &[&str]| parse_unified(s.sh(args), usize::MAX)[0].hunks.clone();
        assert_eq!(
            wd.staged[0].hunks,
            want(&["diff", "--cached"]),
            "{settings:?}"
        );
        assert_eq!(wd.unstaged[0].hunks, want(&["diff"]), "{settings:?}");
        seen.push(wd.unstaged[0].hunks.clone());

        let id = ObjectId::from_hex(s.commit_all("next").as_bytes()).expect("id");
        let detail = commit::load(&s.git, id, 3, 100_000).await.expect("commit");
        let shown = want(&["show", "--format=", "--", "staged.txt"]);
        assert_eq!(detail.files[0].hunks, shown, "{settings:?}");
    }
    // Each setting changes the diff of the case before it.
    seen.dedup();
    assert_eq!(seen.len(), cases.len());
}
