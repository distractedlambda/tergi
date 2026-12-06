//! Splitting a commit in two. The changes that the user picked go into a
//! new commit, right before or right after the commit, and the rest stay
//! in a commit with the original message. Both get the original author and
//! author date.
//!
//! The two commits are built in a scratch index with `git commit-tree`, so
//! the user's index and working tree stay as they are. Whichever of them
//! comes second has the original commit's tree, so the commits after it
//! replay without conflicts.

use std::ffi::OsString;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, bail};

use super::ObjectId;
use super::cli::{Git, RunOpts};
use super::diff::{FileDiff, FileStatus};
use super::ops::{self, ApplyMode};
use super::rebase::{self, Author, Outcome, Plan};

/// Some changed lines of a file: the diff they come from, and sorted
/// `(hunk, line)` indexes into it.
pub type PickedLines = (Arc<FileDiff>, Vec<(usize, usize)>);

/// What to split out of a commit.
#[derive(Debug, Clone)]
pub struct Spec {
    pub commit: ObjectId,
    /// The message of the new commit, which gets the picked changes.
    pub message: String,
    /// Whether the new commit goes before the commit, rather than after it.
    pub before: bool,
    /// Files whose changes all go into the new commit.
    pub files: Vec<Arc<FileDiff>>,
    /// Files of which only some changed lines go into the new commit.
    pub lines: Vec<PickedLines>,
}

/// Whether the changes to a file of a commit's diff can only be split out
/// all together. That's the case for files without lines to pick, such as
/// binary files, and for files whose lines a patch can't hold: symlinks
/// and submodules, whose "lines" are a path and a commit, type changes,
/// and text that isn't UTF-8, which the commit's diff only has with the
/// bad bytes replaced.
///
/// `files` must come from `commit::load_plain`, so that a file has one
/// path.
pub fn whole_only(f: &FileDiff) -> bool {
    let special = |m: &Option<String>| matches!(m.as_deref(), Some("120000" | "160000"));
    f.binary
        || f.too_large
        || f.hunks.is_empty()
        || f.status == FileStatus::TypeChange
        || special(&f.old_mode)
        || special(&f.new_mode)
        || f.hunks
            .iter()
            .flat_map(|h| &h.lines)
            .any(|l| l.text.contains(char::REPLACEMENT_CHARACTER))
}

/// Fail if commit `id` can't be split: if it's a merge, isn't on the
/// current branch, has a merge commit after it, or if something else is in
/// progress.
pub async fn check(git: &Git, id: ObjectId) -> Result<()> {
    rebase::ensure_idle(git).await?;
    rebase::plan_from(git, id).await?;
    Ok(())
}

/// Split the commit as `spec` says. Commits after it on the branch are
/// replayed on top of the two, with `git rebase`, which can't stop for a
/// conflict, because the trees don't change.
pub async fn split(git: &Git, exe: &Path, spec: &Spec) -> Result<Outcome> {
    let id = spec.commit;
    rebase::ensure_idle(git).await?;
    let plan = rebase::plan_from(git, id).await?;
    let parent = plan.base;
    let message = clean_message(git, &spec.message).await?;
    if rebase::is_blank_message(&message) {
        bail!("The message for the new commit is empty.");
    }
    let (original, encoding) = raw_message(git, id).await?;
    let author = Author::of(git, id).await?;
    let commit_tree = tree_of(git, id).await?;
    let parent_tree = match parent {
        Some(p) => tree_of(git, p).await?,
        None => id.empty_tree(),
    };

    let tree = picked_tree(git, spec, parent).await?;
    let (unchanged, everything) = if spec.before {
        (parent_tree, commit_tree)
    } else {
        (commit_tree, parent_tree)
    };
    if tree == unchanged {
        bail!("None of the commit's changes are picked.");
    }
    if tree == everything {
        bail!(
            "All of the commit's changes are picked. Leave some of them in {}.",
            id.short()
        );
    }

    let new = |tree, parent| commit(git, tree, parent, message.as_bytes(), None, &author);
    let old = |tree, parent| commit(git, tree, parent, &original, encoding.as_deref(), &author);
    let top = if spec.before {
        let first = new(tree, parent).await?;
        old(commit_tree, Some(first)).await?
    } else {
        let first = old(tree, parent).await?;
        new(commit_tree, Some(first)).await?
    };

    // The plan runs from the commit to HEAD.
    let rest = plan.steps.get(1..).unwrap_or_default();
    if rest.is_empty() {
        // The new HEAD has the same tree as the old one, so the index and
        // the working tree still match it. Naming the old HEAD makes git
        // refuse if the branch moved in the meantime.
        let reason = format!("split {}", id.short());
        git.run(&[
            "update-ref",
            "-m",
            &reason,
            "HEAD",
            &top.to_string(),
            &id.to_string(),
        ])
        .await?;
        return Ok(Outcome::Done);
    }
    let rest = Plan {
        base: Some(id),
        steps: rest.to_vec(),
    };
    rebase::run_onto(git, &rest, exe, top).await
}

/// Build the tree of the first of the two commits in a scratch index, and
/// return it. Splitting out before, that's the parent with the picked
/// changes. Splitting out after, it's the commit without them.
async fn picked_tree(git: &Git, spec: &Spec, parent: Option<ObjectId>) -> Result<ObjectId> {
    let index = rebase::scratch_dir(git).await?.join("split-index");
    // A crash could have left one behind.
    let _ = tokio::fs::remove_file(&index).await;
    let env = vec![("GIT_INDEX_FILE", index.clone().into_os_string())];
    let tree = build_tree(git, spec, parent, &env).await;
    let _ = tokio::fs::remove_file(&index).await;
    tree
}

async fn build_tree(
    git: &Git,
    spec: &Spec,
    parent: Option<ObjectId>,
    env: &[(&'static str, OsString)],
) -> Result<ObjectId> {
    let opts = |stdin: Option<Vec<u8>>| RunOpts {
        env: env.to_vec(),
        stdin,
        ..Default::default()
    };
    let start = if spec.before {
        parent
    } else {
        Some(spec.commit)
    };
    let start = start.map(|rev| rev.to_string());
    let args = match &start {
        Some(rev) => ["read-tree", rev.as_str()],
        None => ["read-tree", "--empty"],
    };
    git.run_opts(&args, &opts(None)).await?;

    // Whole files get the index entry from the other side of the diff, or
    // none if the file isn't there.
    if !spec.files.is_empty() {
        let zeros = "0".repeat(spec.commit.to_string().len());
        let mut info = Vec::new();
        for f in &spec.files {
            let (path, mode, id) = if spec.before {
                (&f.new_path, &f.new_mode, f.new_id)
            } else {
                (&f.old_path, &f.old_mode, f.old_id)
            };
            match (path, mode, id) {
                (Some(path), Some(mode), Some(id)) => {
                    info.extend(format!("{mode} {id}\t").bytes());
                    info.extend_from_slice(path);
                }
                _ => {
                    info.extend(format!("0 {zeros}\t").bytes());
                    info.extend_from_slice(f.path());
                }
            }
            info.push(0);
        }
        git.run_opts(&["update-index", "-z", "--index-info"], &opts(Some(info)))
            .await?;
    }

    // The other files get a patch of their picked lines. Splitting out
    // before, the index has the old side of the diff, as when staging
    // lines. Splitting out after, it has the new side, as when unstaging
    // them.
    let mode = if spec.before {
        ApplyMode::Stage
    } else {
        ApplyMode::Unstage
    };
    for (file, lines) in &spec.lines {
        let selected = |h, l| lines.binary_search(&(h, l)).is_ok();
        ops::apply_lines_with(git, file, mode, &selected, env.to_vec())
            .await
            .with_context(|| format!("Could not split out the picked lines of {}", file.path()))?;
    }
    let out = git.run_opts(&["write-tree"], &opts(None)).await?;
    ObjectId::from_hex(out.stdout.trim_ascii()).context("bad tree id")
}

/// The tree of a commit.
async fn tree_of(git: &Git, id: ObjectId) -> Result<ObjectId> {
    let out = git.read(&["rev-parse", &format!("{id}^{{tree}}")]).await?;
    ObjectId::from_hex(out.stdout.trim_ascii()).context("bad tree id")
}

/// A message as `git commit --cleanup=whitespace` would leave it. Lines
/// that start with `#` stay, as they do when tergi commits.
async fn clean_message(git: &Git, message: &str) -> Result<String> {
    let out = git
        .read_opts(
            &["stripspace"],
            &RunOpts {
                stdin: Some(message.as_bytes().to_vec()),
                ..Default::default()
            },
        )
        .await?;
    Ok(out.text())
}

/// A commit's message as it is stored, and the encoding its header names,
/// if it names one. The commit that keeps the message gets it as it is,
/// in the same encoding.
async fn raw_message(git: &Git, id: ObjectId) -> Result<(Vec<u8>, Option<String>)> {
    let out = git.read(&["cat-file", "commit", &id.to_string()]).await?;
    let raw = out.stdout;
    let (headers, message) = match raw.windows(2).position(|w| w == b"\n\n") {
        Some(i) => (&raw[..i], &raw[i + 2..]),
        None => (&raw[..], &[][..]),
    };
    // Headers that go on over several lines, such as a signature, go on
    // with lines that start with a space.
    let encoding = headers
        .split(|&b| b == b'\n')
        .find_map(|l| l.strip_prefix(b"encoding "))
        .map(|e| String::from_utf8_lossy(e).into_owned());
    Ok((message.to_vec(), encoding))
}

/// Make a commit with `tree`, `parent` and `message`, which is in
/// `encoding` or else UTF-8, as written by `author`. `commit-tree` signs
/// it if the user's `commit.gpgSign` says so, as `git rebase` would.
async fn commit(
    git: &Git,
    tree: ObjectId,
    parent: Option<ObjectId>,
    message: &[u8],
    encoding: Option<&str>,
    author: &Author,
) -> Result<ObjectId> {
    let mut args = Vec::new();
    if let Some(e) = encoding {
        args.extend(["-c".to_string(), format!("i18n.commitEncoding={e}")]);
    }
    args.extend(["commit-tree".to_string(), tree.to_string()]);
    if let Some(p) = parent {
        args.extend(["-p".to_string(), p.to_string()]);
    }
    args.extend(["-F".to_string(), "-".to_string()]);
    let out = git
        .run_opts(
            &args,
            &RunOpts {
                env: author.env(),
                stdin: Some(message.to_vec()),
                ..Default::default()
            },
        )
        .await?;
    ObjectId::from_hex(out.stdout.trim_ascii()).context("bad commit id")
}

/// The `Co-authored-by` lines of a message, which the message of the new
/// commit starts with. Git reads trailers without regard to case.
pub fn co_authors(message: &str) -> Vec<&str> {
    message
        .lines()
        .map(str::trim)
        .filter(|l| {
            l.get(..15)
                .is_some_and(|k| k.eq_ignore_ascii_case("co-authored-by:"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::co_authors;

    #[test]
    fn finds_co_authors_in_any_case() {
        let msg = "Fix it\n\nCo-authored-by: A <a@x>\nSigned-off-by: B <b@x>\n  CO-AUTHORED-BY: C <c@x>\nco-authored-by:D\nCo-authored by: E\n";
        assert_eq!(
            co_authors(msg),
            [
                "Co-authored-by: A <a@x>",
                "CO-AUTHORED-BY: C <c@x>",
                "co-authored-by:D"
            ]
        );
        assert!(co_authors("Fix it").is_empty());
    }
}
