//! The working directory as git sees it. Git diffs the working tree after
//! its clean filters and conversions, such as `core.autocrlf`, the `eol`,
//! `ident` and `working-tree-encoding` attributes and filter drivers, and
//! it decides what's binary by the `diff` attribute. tergi gets its diffs
//! and texts from git, so these tests set up each one and check that the
//! detail pane and staging agree with git.

use crate::common;

use std::sync::Arc;

use common::Scratch;
use tergi::git::diff::{FileDiff, LineKind};
use tergi::git::ops::{ApplyMode, apply_lines};
use tergi::git::workdir::Workdir;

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
