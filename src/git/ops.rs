//! Operations that change the repository. They all run the git CLI.
//!
//! A ref name can start with a dash, for example a tag fetched from
//! someone else's repository. Git would read a name like `-f` or
//! `--exec=cmd` as an option, so we put `--end-of-options` in front of
//! every ref and revision we pass.
//!
//! Ref names needn't be UTF-8, so the functions that take one take bytes.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStringExt as _;
use std::path::Path;

use anyhow::{Result, bail};
use bstr::BString;

use super::cli::{Git, RunOpts};
use super::diff::{DiffLine, FileDiff, LineKind};
use super::patch::build_patch;
use super::refs::short_ref;
use crate::git::ObjectId;
use crate::util::os_str;

/// A ref name or other bytes as an argument for git.
fn arg(name: &impl AsRef<[u8]>) -> &OsStr {
    os_str(name.as_ref())
}

/// How to name a ref to git: by its short name, such as `main`, when git
/// reads that as the ref, and otherwise by its full name, `rev`.
///
/// A branch can have the same name as a tag, and a local branch can be
/// called `origin/main`. For most commands, git then takes the tag, or the
/// local branch, or refuses. The full name is always exact, but the short
/// one is what shows in the command log, in reflogs and in the messages of
/// merges. Anything that isn't the full name of a branch or a tag, such as
/// a commit id, comes back as it is.
pub async fn exact_name(git: &Git, rev: &[u8]) -> BString {
    let short = short_ref(rev);
    if short != rev && is_name_of(git, short, rev).await {
        short.into()
    } else {
        rev.into()
    }
}

/// Whether git reads `short` as the ref with the full name `refname`, and
/// as nothing else.
async fn is_name_of(git: &Git, short: &[u8], refname: &[u8]) -> bool {
    // Git reads "-" as the branch that was checked out before, and as many
    // hex digits as an id has as an id. `rev-parse` doesn't say so.
    if short == b"-" || ObjectId::from_hex(short).is_ok() {
        return false;
    }
    git.read(&[
        os_str(b"rev-parse"),
        os_str(b"--verify"),
        os_str(b"--quiet"),
        os_str(b"--symbolic-full-name"),
        os_str(b"--end-of-options"),
        os_str(short),
    ])
    .await
    .is_ok_and(|out| out.stdout.trim_ascii_end() == refname)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplyMode {
    /// Apply a working tree diff to the index.
    Stage,
    /// Remove a staged diff from the index.
    Unstage,
    /// Remove an unstaged diff from the working tree.
    Discard,
    /// Take a commit's diff back out of the working tree. The working
    /// tree needn't be at that commit, as long as the lines around each
    /// change are still there.
    Revert,
}

/// Stage, unstage, discard or revert the selected lines of `file`.
pub async fn apply_lines(
    git: &Git,
    file: &FileDiff,
    mode: ApplyMode,
    selected: &(dyn Fn(usize, usize) -> bool + Sync),
) -> Result<()> {
    apply_lines_with(git, file, mode, selected, Vec::new()).await
}

/// `apply_lines` with extra environment variables for git, such as
/// `GIT_INDEX_FILE` to stage the lines in another index.
pub async fn apply_lines_with(
    git: &Git,
    file: &FileDiff,
    mode: ApplyMode,
    selected: &(dyn Fn(usize, usize) -> bool + Sync),
    env: Vec<(&'static str, OsString)>,
) -> Result<()> {
    let reverse = mode != ApplyMode::Stage;
    // A staged diff or a commit's diff can rename or copy a file. Its
    // lines change the file where it is now. They don't move it back, or
    // change the file it was copied from, so the patch names the new path
    // on both sides.
    let renamed;
    let file = match (&file.old_path, &file.new_path) {
        (Some(old), Some(new)) if old != new => {
            renamed = FileDiff {
                old_path: Some(new.clone()),
                ..file.clone()
            };
            &renamed
        }
        _ => file,
    };
    let Some(patch) = build_patch(file, selected, reverse)? else {
        bail!("No changed lines are selected.");
    };
    let mut args = vec!["apply", "--recount", "--whitespace=nowarn"];
    // Without context lines around a hunk, `git apply` can't check where
    // it belongs, so it refuses the patch unless we say that this is
    // expected. That happens when `context_lines` is 0. Such a hunk can
    // still have context lines in the middle, because git joins hunks that
    // are close together when the user sets `diff.interHunkContext`. With
    // more context, only a hunk that covers the whole file starts and ends
    // with a change.
    let changed = |l: Option<&DiffLine>| l.is_some_and(|l| l.kind != LineKind::Context);
    let zero_context = file
        .hunks
        .iter()
        .all(|h| changed(h.lines.first()) && changed(h.lines.last()));
    if zero_context {
        args.push("--unidiff-zero");
    }
    match mode {
        ApplyMode::Stage => args.push("--cached"),
        ApplyMode::Unstage => args.extend(["--cached", "--reverse"]),
        ApplyMode::Discard | ApplyMode::Revert => args.push("--reverse"),
    }
    args.push("-");
    git.run_opts(
        &args,
        &RunOpts {
            env,
            stdin: Some(patch),
            ..Default::default()
        },
    )
    .await?;
    Ok(())
}

/// Git reads paths on the command line as patterns, so `[ab].txt` also
/// matches `a.txt`, and a leading colon starts special syntax. Mark every
/// path as literal so a command only touches the file we mean.
///
/// When the user has set `GIT_LITERAL_PATHSPECS`, git already reads every
/// path literally, and it would take the prefix as part of the file name.
/// Git children get our environment, so we can check it here.
///
/// The path is bytes, and so is the result, because a file name needn't be
/// UTF-8.
pub fn pathspec(path: &[u8]) -> OsString {
    pathspec_with(
        path,
        env_true(std::env::var_os("GIT_LITERAL_PATHSPECS").as_deref()),
    )
}

fn pathspec_with(path: &[u8], literal: bool) -> OsString {
    let prefix: &[u8] = if literal { b"" } else { b":(literal)" };
    OsString::from_vec([prefix, path].concat())
}

/// Whether git reads this value of a boolean environment variable as true.
/// Git also accepts numbers with a unit, such as `1k`. We read those as
/// false. A path then keeps its prefix, so the command fails instead of
/// matching other files.
fn env_true(value: Option<&std::ffi::OsStr>) -> bool {
    let Some(v) = value.and_then(std::ffi::OsStr::to_str) else {
        return false;
    };
    ["true", "yes", "on"]
        .iter()
        .any(|t| v.eq_ignore_ascii_case(t))
        || v.parse::<i64>().is_ok_and(|n| n != 0)
}

/// Run a git command on a list of paths.
async fn run_on_paths(git: &Git, command: &[&str], paths: &[impl AsRef<[u8]>]) -> Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    let mut args: Vec<OsString> = command.iter().map(OsString::from).collect();
    args.push("--".into());
    args.extend(paths.iter().map(|p| pathspec(p.as_ref())));
    git.run(&args).await?;
    Ok(())
}

pub async fn stage_paths(git: &Git, paths: &[impl AsRef<[u8]>]) -> Result<()> {
    run_on_paths(git, &["add", "-A"], paths).await
}

pub async fn stage_all(git: &Git) -> Result<()> {
    git.run(&["add", "-A"]).await?;
    Ok(())
}

pub async fn unstage_paths(git: &Git, paths: &[impl AsRef<[u8]>], has_head: bool) -> Result<()> {
    if has_head {
        run_on_paths(git, &["restore", "--staged"], paths).await
    } else {
        // Before the first commit there's nothing to restore from. Without
        // `-f`, git refuses when the file changed after it was staged. With
        // `--cached` the file itself is never touched.
        run_on_paths(git, &["rm", "--cached", "-r", "-f", "-q"], paths).await
    }
}

pub async fn unstage_all(git: &Git, has_head: bool) -> Result<()> {
    if has_head {
        git.run(&["reset", "-q"]).await?;
    } else {
        // Without `--ignore-unmatch`, this fails if nothing is staged.
        let args = ["rm", "--cached", "-r", "-f", "-q", "--ignore-unmatch", "."];
        git.run(&args).await?;
    }
    Ok(())
}

/// The branch that is checked out, or `None` when HEAD is detached.
pub async fn head_branch(git: &Git) -> Option<BString> {
    // With `--short`, git would say `heads/v1` for a branch `v1` when there
    // is a tag `v1` too.
    let out = git.read(&["symbolic-ref", "--quiet", "HEAD"]).await.ok()?;
    let name = out.stdout.trim_ascii_end().strip_prefix(b"refs/heads/")?;
    Some(name.into())
}

/// The remote that a plain `git push` would push to, for a push that has
/// to name one, such as pushing a tag. Like git, this takes the checked
/// out branch's `pushRemote`, then `remote.pushDefault`, then the
/// branch's own remote, then `origin`. When none of those names a
/// configured remote, it takes the first of `remotes`, the configured
/// ones.
pub async fn push_remote(git: &Git, remotes: &[BString]) -> Option<BString> {
    let get = async |key: &[u8]| {
        let value = config_value(git, key).await?;
        // A branch's remote is "." when it tracks a local branch.
        (value != ".").then_some(value)
    };
    let branch = head_branch(git).await;
    let key = |name: &[u8]| -> Option<Vec<u8>> {
        branch
            .as_ref()
            .map(|b| [b"branch.".as_slice(), b, b".", name].concat())
    };
    if let Some(k) = key(b"pushRemote")
        && let Some(r) = get(&k).await
    {
        return Some(r);
    }
    if let Some(r) = get(b"remote.pushDefault").await {
        return Some(r);
    }
    if let Some(k) = key(b"remote")
        && let Some(r) = get(&k).await
    {
        return Some(r);
    }
    remotes
        .iter()
        .find(|r| *r == "origin")
        .or(remotes.first())
        .cloned()
}

/// The value of config `key`, or `None` when it isn't set or is empty.
async fn config_value(git: &Git, key: &[u8]) -> Option<BString> {
    let out = git
        .read(&[os_str(b"config"), os_str(b"--get"), os_str(key)])
        .await
        .ok()?;
    let value = out.stdout.trim_ascii_end();
    (!value.is_empty()).then(|| BString::from(value))
}

/// How `push_branch` pushes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PushOpts {
    /// The branch to update on the remote, without `refs/heads/`. With
    /// none, it is the branch's upstream when the upstream is on that
    /// remote, and otherwise a branch with the same name as the local one.
    pub dest: Option<BString>,
    /// Make the remote branch the local branch's upstream (`-u`).
    pub set_upstream: bool,
    /// `--force-with-lease`.
    pub force: bool,
}

/// Push local branch `branch` to `remote`.
///
/// This names both ends of the refspec in full, so it pushes `branch`
/// whether or not it is checked out, and a tag with the same name can't
/// get in the way. `progress` gets git's progress lines.
pub async fn push_branch(
    git: &Git,
    branch: impl AsRef<[u8]>,
    remote: impl AsRef<[u8]>,
    opts: &PushOpts,
    progress: impl FnMut(&str),
) -> Result<()> {
    let (branch, remote) = (branch.as_ref(), remote.as_ref());
    let dest: BString = match &opts.dest {
        Some(d) => [b"refs/heads/".as_slice(), d].concat().into(),
        None => {
            let key = |k: &[u8]| [b"branch.".as_slice(), branch, b".", k].concat();
            let merge = match config_value(git, &key(b"remote")).await {
                Some(r) if r == remote => config_value(git, &key(b"merge")).await,
                _ => None,
            };
            merge
                .filter(|m| m.starts_with(b"refs/heads/"))
                .unwrap_or_else(|| [b"refs/heads/".as_slice(), branch].concat().into())
        }
    };
    let refspec = [b"refs/heads/".as_slice(), branch, b":", &dest].concat();
    let mut args = vec![os_str(b"push"), os_str(b"--progress")];
    if opts.force {
        args.push(os_str(b"--force-with-lease"));
    }
    if opts.set_upstream {
        args.push(os_str(b"--set-upstream"));
    }
    args.extend([
        os_str(b"--end-of-options"),
        os_str(remote),
        os_str(&refspec),
    ]);
    git.run_streaming(&args, &RunOpts::default(), progress)
        .await?;
    Ok(())
}

/// Throw away unstaged changes to tracked files.
pub async fn discard_paths(git: &Git, paths: &[impl AsRef<[u8]>]) -> Result<()> {
    run_on_paths(git, &["restore", "--worktree"], paths).await
}

/// Delete untracked files.
pub async fn delete_untracked(git: &Git, paths: &[impl AsRef<[u8]>]) -> Result<()> {
    run_on_paths(git, &["clean", "-f", "-q"], paths).await
}

pub async fn commit(git: &Git, message: &str, amend: bool) -> Result<String> {
    commit_with(git, message, amend, Vec::new()).await
}

/// Commit with extra environment variables, such as `GIT_AUTHOR_NAME`.
pub async fn commit_with(
    git: &Git,
    message: &str,
    amend: bool,
    env: Vec<(&'static str, OsString)>,
) -> Result<String> {
    // `--cleanup=strip` would also remove every line that starts with "#",
    // such as a subject like "#42 Fix the crash". Nothing we pass in has
    // comment lines, so only tidy up the whitespace.
    let mut args = vec!["commit", "-F", "-", "--cleanup=whitespace"];
    if amend {
        args.push("--amend");
    }
    let out = git
        .run_opts(
            &args,
            &RunOpts {
                env,
                stdin: Some(message.as_bytes().to_vec()),
                ..Default::default()
            },
        )
        .await?;
    // Hooks can print anything, but git's own summary line looks like
    // "[main 1147b8e] Subject", and it's the one worth showing.
    let text = out.text();
    let summary = text
        .lines()
        .find(|l| l.starts_with('['))
        .unwrap_or("Committed");
    Ok(summary.to_string())
}

/// The full message of a commit, for amending and rewording.
pub async fn commit_message(git: &Git, rev: &str) -> Result<String> {
    Ok(git
        .read_text(&["log", "-1", "--format=%B", "--end-of-options", rev])
        .await?
        .trim_end()
        .to_string())
}

pub async fn checkout(git: &Git, target: impl AsRef<[u8]>) -> Result<()> {
    git.run(&[
        OsStr::new("checkout"),
        OsStr::new("--end-of-options"),
        arg(&target),
    ])
    .await?;
    Ok(())
}

/// Check out branch `name` of `remote`, creating or reusing a local
/// tracking branch with the same name.
///
/// We name the remote branch by its full ref. A remote can have a slash
/// in its name, and a short name like `a/b/main` could also be a local
/// branch.
pub async fn checkout_remote(
    git: &Git,
    remote: impl AsRef<[u8]>,
    name: impl AsRef<[u8]>,
    local_exists: bool,
) -> Result<()> {
    let name = name.as_ref();
    if local_exists {
        checkout(git, name).await
    } else {
        let full = [b"refs/remotes/", remote.as_ref(), b"/", name].concat();
        git.run(&[
            OsStr::new("checkout"),
            OsStr::new("--track"),
            OsStr::new("-b"),
            os_str(name),
            OsStr::new("--end-of-options"),
            os_str(&full),
        ])
        .await?;
        Ok(())
    }
}

/// Create a branch named `name`, which the user typed, at `at`, the full
/// name of a ref or a commit id. The branch has no upstream, even when
/// `at` is a remote branch or `branch.autoSetupMerge` is `always`. Pushing
/// it the first time asks where to.
pub async fn create_branch(
    git: &Git,
    name: &str,
    at: impl AsRef<[u8]>,
    checkout: bool,
) -> Result<()> {
    let at = exact_name(git, at.as_ref()).await;
    if checkout {
        git.run(&[
            OsStr::new("checkout"),
            OsStr::new("--no-track"),
            OsStr::new("-b"),
            OsStr::new(name),
            OsStr::new("--end-of-options"),
            arg(&at),
        ])
        .await?;
    } else {
        git.run(&[
            OsStr::new("branch"),
            OsStr::new("--no-track"),
            OsStr::new("--end-of-options"),
            OsStr::new(name),
            arg(&at),
        ])
        .await?;
    }
    Ok(())
}

pub async fn rename_branch(git: &Git, old: impl AsRef<[u8]>, new: &str) -> Result<()> {
    git.run(&[
        OsStr::new("branch"),
        OsStr::new("-m"),
        OsStr::new("--end-of-options"),
        arg(&old),
        OsStr::new(new),
    ])
    .await?;
    Ok(())
}

pub async fn delete_branch(git: &Git, name: impl AsRef<[u8]>, force: bool) -> Result<()> {
    git.run(&[
        OsStr::new("branch"),
        OsStr::new(if force { "-D" } else { "-d" }),
        OsStr::new("--end-of-options"),
        arg(&name),
    ])
    .await?;
    Ok(())
}

/// Delete branch `name` on `remote`.
pub async fn delete_remote_branch(
    git: &Git,
    remote: impl AsRef<[u8]>,
    name: impl AsRef<[u8]>,
) -> Result<()> {
    // The remote can have a tag with the same name. We may not know of it,
    // so this always gives the full name. With the short one, git refuses,
    // or deletes the tag if the branch is already gone.
    let full = [b"refs/heads/", name.as_ref()].concat();
    git.run(&[
        OsStr::new("push"),
        OsStr::new("--delete"),
        OsStr::new("--end-of-options"),
        arg(&remote),
        os_str(&full),
    ])
    .await?;
    Ok(())
}

/// Make `branch` track `upstream`, which the user typed. When a remote
/// branch has that name, it is the one meant, even if a local branch or a
/// tag has it too.
pub async fn set_upstream(git: &Git, branch: impl AsRef<[u8]>, upstream: &str) -> Result<()> {
    let mut exact = BString::from(upstream);
    for dir in ["refs/remotes/", "refs/heads/"] {
        let full = format!("{dir}{upstream}");
        if git
            .read(&["show-ref", "--verify", "--quiet", &full])
            .await
            .is_ok()
        {
            exact = exact_name(git, full.as_bytes()).await;
            break;
        }
    }
    git.run(&[
        OsStr::new("branch"),
        OsStr::new("--set-upstream-to"),
        arg(&exact),
        OsStr::new("--end-of-options"),
        arg(&branch),
    ])
    .await?;
    Ok(())
}

pub async fn create_tag(git: &Git, name: &str, at: &str, message: Option<&str>) -> Result<()> {
    match message {
        Some(m) if !m.trim().is_empty() => {
            git.run(&["tag", "-a", "-m", m, "--end-of-options", name, at])
                .await?
        }
        // Only a tag with a message can be signed, so with `tag.gpgSign`
        // git would ask for one in an editor.
        _ => {
            git.run(&["tag", "--no-sign", "--end-of-options", name, at])
                .await?
        }
    };
    Ok(())
}

pub async fn delete_tag(git: &Git, name: impl AsRef<[u8]>) -> Result<()> {
    git.run(&[
        OsStr::new("tag"),
        OsStr::new("-d"),
        OsStr::new("--end-of-options"),
        arg(&name),
    ])
    .await?;
    Ok(())
}

/// Merge a branch, given by its full name, or any other revision into the
/// checked out branch.
pub async fn merge(git: &Git, rev: impl AsRef<[u8]>) -> Result<()> {
    let name = exact_name(git, rev.as_ref()).await;
    let message = merge_message(git, &name).await;
    let mut args = vec![OsStr::new("merge"), OsStr::new("--no-edit")];
    if let Some(m) = &message {
        // The message has the log that `merge.log` asks for already.
        args.extend([OsStr::new("--no-log"), OsStr::new("-m"), m]);
    }
    args.extend([OsStr::new("--end-of-options"), arg(&name)]);
    git.run(&args).await?;
    Ok(())
}

/// The message for merging `name`, or `None` if the one that `git merge`
/// writes will do.
///
/// Git puts the name into the message as it is on the command line. For a
/// full name, that gives "Merge branch 'refs/heads/v1'". So we have git
/// write the message for the short name, the way `git merge` has it
/// written, with the user's settings.
async fn merge_message(git: &Git, name: &[u8]) -> Option<OsString> {
    let kind: &[u8] = if name.starts_with(b"refs/heads/") {
        b"branch"
    } else if name.starts_with(b"refs/remotes/") {
        b"remote-tracking branch"
    } else {
        return None;
    };
    let commit = [name, b"^{commit}"].concat();
    let id = git
        .read(&[
            os_str(b"rev-parse"),
            os_str(b"--verify"),
            os_str(b"--end-of-options"),
            os_str(&commit),
        ])
        .await
        .ok()?;
    // A line of `FETCH_HEAD`, where "." is this repository.
    let line = [
        id.stdout.trim_ascii_end(),
        b"\t\t",
        kind,
        b" '",
        short_ref(name),
        b"' of .\n",
    ]
    .concat();
    let out = git
        .read_opts(
            &["fmt-merge-msg"],
            &RunOpts {
                stdin: Some(line),
                ..Default::default()
            },
        )
        .await
        .ok()?;
    // It is empty when there is nothing to merge.
    let message = out.stdout.trim_ascii_end();
    (!message.is_empty()).then(|| OsString::from_vec(message.to_vec()))
}

/// Fast-forward the checked out branch to `rev`. Like a checkout, this
/// keeps uncommitted changes, and it fails without changing anything if
/// it would have to overwrite them, or if `rev` isn't ahead of `HEAD`.
pub async fn fast_forward(git: &Git, rev: &str) -> Result<()> {
    // With merge.autoStash, git would stash the changes and could then
    // leave them in the stash, half applied.
    git.run(&[
        "merge",
        "--ff-only",
        "--no-autostash",
        "--end-of-options",
        rev,
    ])
    .await?;
    Ok(())
}

/// Cherry-pick commits in the order given.
pub async fn cherry_pick(git: &Git, revs: &[String]) -> Result<()> {
    let mut args = vec!["cherry-pick", "--end-of-options"];
    args.extend(revs.iter().map(String::as_str));
    git.run(&args).await?;
    Ok(())
}

/// Revert commits in the order given.
pub async fn revert(git: &Git, revs: &[String]) -> Result<()> {
    let mut args = vec!["revert", "--no-edit", "--end-of-options"];
    args.extend(revs.iter().map(String::as_str));
    git.run(&args).await?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResetMode {
    Soft,
    Mixed,
    Hard,
}

pub async fn reset(git: &Git, rev: &str, mode: ResetMode) -> Result<()> {
    let flag = match mode {
        ResetMode::Soft => "--soft",
        ResetMode::Mixed => "--mixed",
        ResetMode::Hard => "--hard",
    };
    git.run(&["reset", "-q", flag, "--end-of-options", rev])
        .await?;
    Ok(())
}

pub async fn stash_push(
    git: &Git,
    message: &str,
    include_untracked: bool,
    staged_only: bool,
) -> Result<()> {
    let mut args = vec!["stash", "push"];
    if include_untracked {
        args.push("--include-untracked");
    }
    if staged_only {
        args.push("--staged");
    }
    if !message.trim().is_empty() {
        args.extend(["-m", message]);
    }
    git.run(&args).await?;
    Ok(())
}

pub async fn stash_apply(git: &Git, stash: ObjectId, pop: bool) -> Result<()> {
    git.run(&[
        "stash",
        if pop { "pop" } else { "apply" },
        &stash_ref(git, stash).await?,
    ])
    .await?;
    Ok(())
}

pub async fn stash_drop(git: &Git, stash: ObjectId) -> Result<()> {
    git.run(&["stash", "drop", &stash_ref(git, stash).await?])
        .await?;
    Ok(())
}

/// Stash the changes to one file, staged, unstaged or untracked, and put
/// the file back the way it is in HEAD.
///
/// `git stash push -- <path>` would leave the other files alone, but the
/// stash would still hold everything that is staged. Applying it later
/// would bring back staged changes to other files, even ones the user has
/// thrown away since. So we build the stash commits ourselves, the way
/// git lays them out, in a temporary index that starts from HEAD and only
/// takes this file's entry. The commit for the index has this file as it
/// is staged. The commit for the working tree has it as it is on disk. An
/// untracked file goes in a third commit on its own, like
/// `--include-untracked` does.
///
/// `paths` are the file's paths. A staged rename has two, the new one and
/// the one it deleted, and the stash holds both, so that applying it
/// renames the file again. An empty `message` names the stash after the
/// first path.
pub async fn stash_file(git: &Git, paths: &[impl AsRef<[u8]>], message: &str) -> Result<()> {
    let Some(first) = paths.first() else {
        bail!("There is no file to stash.");
    };
    let Ok(head) = git.read(&["rev-parse", "--verify", "-q", "HEAD"]).await else {
        bail!("There is nothing to stash before the first commit.");
    };
    let head = head.text().trim().to_string();
    let mut sides = Vec::new();
    for path in paths {
        sides.push(StashPath::read(git, path.as_ref()).await?);
    }

    let index = super::rebase::scratch_dir(git)
        .await?
        .join(format!("stash-index-{}", std::process::id()));
    let made = stash_commits(git, &index, &head, &sides, first.as_ref(), message).await;
    let _ = tokio::fs::remove_file(&index).await;
    let (Some(stash), subject) = made? else {
        bail!("This file has no changes to stash.");
    };
    let o = OsStr::new::<str>;
    git.run(&[o("stash"), o("store"), o("-m"), os_str(&subject), o(&stash)])
        .await?;

    // The stash is saved, so from here on a failure only leaves the file
    // as it was.
    let untracked: Vec<&[u8]> = sides
        .iter()
        .filter(|p| p.untracked)
        .map(|p| p.path)
        .collect();
    delete_untracked(git, &untracked).await?;
    let reset: Vec<&[u8]> = sides
        .iter()
        .filter(|p| p.entry.is_some() || p.in_head)
        .map(|p| p.path)
        .collect();
    run_on_paths(
        git,
        &["restore", "--source=HEAD", "--staged", "--worktree"],
        &reset,
    )
    .await?;
    Ok(())
}

/// What `stash_file` needs to know about one path.
struct StashPath<'a> {
    path: &'a [u8],
    /// The mode and id of its index entry, if it has one.
    entry: Option<(Vec<u8>, Vec<u8>)>,
    /// It isn't in the index, but it is on disk, and git doesn't ignore it.
    untracked: bool,
    in_head: bool,
}

impl<'a> StashPath<'a> {
    async fn read(git: &Git, path: &'a [u8]) -> Result<StashPath<'a>> {
        let o = OsStr::new::<str>;
        let spec = pathspec(path);
        let entry = git
            .read(&[o("ls-files"), o("-s"), o("-z"), o("--"), spec.as_os_str()])
            .await?
            .stdout;
        // An entry is "<mode> <id> <stage>\t<path>\0". A conflicted file has
        // one for each side, and git can't stash those either.
        let entry = match entry
            .split(|&b| b == 0)
            .filter(|e| !e.is_empty())
            .collect::<Vec<_>>()[..]
        {
            [] => None,
            [e] => {
                let meta = e.split(|&b| b == b'\t').next().unwrap_or_default();
                let mut fields = meta.split(|&b| b == b' ');
                let (Some(mode), Some(id), Some(b"0")) =
                    (fields.next(), fields.next(), fields.next())
                else {
                    bail!("Resolve the conflict in this file before stashing it.");
                };
                if mode == b"160000" {
                    bail!("Submodules can't be stashed one at a time.");
                }
                Some((mode.to_vec(), id.to_vec()))
            }
            _ => bail!("Resolve the conflict in this file before stashing it."),
        };
        let untracked = !git
            .read(&[
                o("ls-files"),
                o("--others"),
                o("--exclude-standard"),
                o("-z"),
                o("--"),
                spec.as_os_str(),
            ])
            .await?
            .stdout
            .is_empty();
        let in_head = git
            .read(&[
                o("cat-file"),
                o("-e"),
                os_concat(b"HEAD:", path).as_os_str(),
            ])
            .await
            .is_ok();
        Ok(StashPath {
            path,
            entry,
            untracked,
            in_head,
        })
    }
}

/// Write the commits of a stash of one file's `paths`, using `index` as
/// a scratch index. Returns the stash commit, or `None` if the file has
/// no changes, and the subject that names the stash. `name` names the
/// stash when `message` is empty.
async fn stash_commits(
    git: &Git,
    index: &Path,
    head: &str,
    paths: &[StashPath<'_>],
    name: &[u8],
    message: &str,
) -> Result<(Option<String>, Vec<u8>)> {
    let o = OsStr::new::<str>;
    let opts = RunOpts {
        env: vec![("GIT_INDEX_FILE", index.as_os_str().to_owned())],
        ..Default::default()
    };
    let read = async |args: &[&OsStr]| -> Result<String> {
        Ok(git.read_opts(args, &opts).await?.text().trim().to_string())
    };

    // These are the subjects git gives a stash's commits.
    let branch = head_branch(git)
        .await
        .unwrap_or_else(|| "(no branch)".into());
    let head_line = git
        .read(&["log", "-1", "--format=%h %s", "HEAD"])
        .await?
        .stdout;
    let on = |what: &str| {
        [
            what.as_bytes(),
            b" on ",
            &branch,
            b": ",
            head_line.trim_ascii(),
        ]
        .concat()
    };
    // Git would read a name that isn't UTF-8 as Latin-1. We show it with
    // replacement characters everywhere else, so the stash gets the same.
    // The reflog that lists stashes turns each run of whitespace into one
    // space, and we do too, so a name with a newline stays on one line.
    let name = match message.trim() {
        "" => String::from_utf8_lossy(name),
        m => m.into(),
    };
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    let subject = [b"On ", &branch[..], b": ", name.as_bytes()].concat();
    let commit = async |tree: &str, parents: &[&str], subject: Vec<u8>| -> Result<String> {
        // Git doesn't sign stashes, and commit-tree would follow
        // `commit.gpgSign`.
        let subject = OsString::from_vec(subject);
        let mut args = vec![o("commit-tree"), o("--no-gpg-sign")];
        for p in parents {
            args.extend([o("-p"), o(p)]);
        }
        args.extend([o("-m"), subject.as_os_str(), o(tree)]);
        read(&args).await
    };

    read(&[o("read-tree"), o(head)]).await?;
    for p in paths {
        let path = os_str(p.path);
        match &p.entry {
            Some((mode, id)) => {
                let info = [mode.as_slice(), b",", id, b",", p.path].concat();
                read(&[
                    o("update-index"),
                    o("--add"),
                    o("--cacheinfo"),
                    os_str(&info),
                ])
                .await?;
            }
            None => {
                read(&[o("update-index"), o("--force-remove"), o("--"), path]).await?;
            }
        }
    }
    let index_tree = read(&[o("write-tree")]).await?;
    for p in paths.iter().filter(|p| p.entry.is_some()) {
        // This reads the file from disk, through the user's filters, and
        // removes the entry if the file is gone.
        let path = os_str(p.path);
        read(&[o("update-index"), o("--add"), o("--remove"), o("--"), path]).await?;
    }
    let work_tree = read(&[o("write-tree")]).await?;
    let untracked: Vec<&OsStr> = paths
        .iter()
        .filter(|p| p.untracked)
        .map(|p| os_str(p.path))
        .collect();
    let untracked_tree = if untracked.is_empty() {
        None
    } else {
        read(&[o("read-tree"), o("--empty")]).await?;
        let mut args = vec![o("update-index"), o("--add"), o("--")];
        args.extend(untracked);
        read(&args).await?;
        Some(read(&[o("write-tree")]).await?)
    };
    let head_tree = read(&[o("rev-parse"), o(&format!("{head}^{{tree}}"))]).await?;
    if work_tree == head_tree && index_tree == head_tree && untracked_tree.is_none() {
        return Ok((None, subject));
    }

    let index_commit = commit(&index_tree, &[head], on("index")).await?;
    let mut parents = vec![head, index_commit.as_str()];
    let untracked_commit = match &untracked_tree {
        Some(t) => Some(commit(t, &[], on("untracked files")).await?),
        None => None,
    };
    parents.extend(untracked_commit.as_deref());
    let stash = commit(&work_tree, &parents, subject.clone()).await?;
    Ok((Some(stash), subject))
}

fn os_concat(a: &[u8], b: &[u8]) -> OsString {
    OsString::from_vec([a, b].concat())
}

/// Find the current `stash@{n}` name of a stash. Pushing or dropping a
/// stash elsewhere renumbers the others, so an index from an earlier
/// listing could name a different stash. Pop and drop only accept these
/// names, not a commit id.
async fn stash_ref(git: &Git, stash: ObjectId) -> Result<String> {
    let out = git.read_text(&["stash", "list", "--format=%H"]).await?;
    match out
        .lines()
        .position(|l| ObjectId::from_hex(l.as_bytes()).ok() == Some(stash))
    {
        // With a branch or a tag called `stash`, git says that `stash@{0}`
        // is not a stash reference.
        Some(i) if is_name_of(git, b"stash", b"refs/stash").await => Ok(format!("stash@{{{i}}}")),
        Some(i) => Ok(format!("refs/stash@{{{i}}}")),
        None => bail!("The stash no longer exists."),
    }
}

/// Resolve a conflicted file by taking one side.
pub async fn take_side(git: &Git, path: &[u8], ours: bool) -> Result<()> {
    let spec = pathspec(path);
    let args = |cmd: &[&str]| -> Vec<OsString> {
        let mut args: Vec<OsString> = cmd.iter().map(OsString::from).collect();
        args.extend(["--".into(), spec.clone()]);
        args
    };
    // Unmerged entries are listed as "<mode> <id> <stage>\t<path>", where
    // stage 2 is our version and stage 3 is theirs. A side that deleted the
    // file has no entry, and taking that side means deleting the file.
    let entries = git
        .read_text(&args(&["ls-files", "--unmerged", "-z"]))
        .await?;
    let stage = if ours { "2" } else { "3" };
    let has_side = entries
        .split('\0')
        .filter_map(|e| e.split_once('\t'))
        .any(|(meta, _)| meta.split(' ').nth(2) == Some(stage));
    if has_side {
        let side = if ours { "--ours" } else { "--theirs" };
        git.run(&args(&["checkout", side])).await?;
        git.run(&args(&["add"])).await?;
    } else {
        git.run(&args(&["rm", "-q"])).await?;
    }
    Ok(())
}

pub async fn is_ancestor(git: &Git, ancestor: &str, descendant: &str) -> bool {
    git.read(&[
        "merge-base",
        "--is-ancestor",
        "--end-of-options",
        ancestor,
        descendant,
    ])
    .await
    .is_ok()
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::*;

    #[test]
    fn literal_pathspecs_setting() {
        for v in ["1", "true", "YES", "on", "2", "-1"] {
            assert!(env_true(Some(OsStr::new(v))), "{v}");
        }
        for v in ["", "0", "false", "no", "off", "1k", "junk"] {
            assert!(!env_true(Some(OsStr::new(v))), "{v}");
        }
        assert!(!env_true(None));
        assert_eq!(pathspec_with(b"a*", false), ":(literal)a*");
        assert_eq!(pathspec_with(b"a*", true), "a*");
        assert_eq!(
            pathspec_with(b"caf\xe9", false),
            OsString::from_vec(b":(literal)caf\xe9".to_vec())
        );
    }
}
