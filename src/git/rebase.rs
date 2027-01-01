//! Rewriting history with `git rebase -i`, driven without an editor.
//!
//! We write the todo list ourselves and point `GIT_SEQUENCE_EDITOR` at
//! `tergi __seq-editor <our todo>`, which swaps it in. Commit messages for
//! reword and squash are applied with `exec git commit --amend -F <file>`
//! lines, so git never needs to open an editor.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStringExt as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use bstr::BString;

use super::cli::{Git, RunOpts, shell_quote};
use crate::git::ObjectId;
use crate::util::{fs_path, os_str, path_bytes};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Pick,
    /// Keep the commit but give it this message.
    Reword(String),
    /// Meld into the previous commit and use this message for the result.
    Squash(String),
    /// Meld into the previous commit and keep its message.
    Fixup,
    Drop,
    /// Stop after applying this commit so it can be changed.
    Edit,
}

impl Action {
    pub fn name(&self) -> &'static str {
        match self {
            Action::Pick => "pick",
            Action::Reword(_) => "reword",
            Action::Squash(_) => "squash",
            Action::Fixup => "fixup",
            Action::Drop => "drop",
            Action::Edit => "edit",
        }
    }

    pub fn melds(&self) -> bool {
        matches!(self, Action::Squash(_) | Action::Fixup)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub id: ObjectId,
    pub summary: String,
    pub action: Action,
}

/// A linear run of commits to rewrite, oldest first, on top of `base`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// The commit the rewritten commits are replayed onto. `None` means the
    /// range starts at the root commit.
    pub base: Option<ObjectId>,
    pub steps: Vec<Step>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Done,
    /// The rebase stopped, for an `edit` step or a conflict.
    Stopped,
}

/// The commits from `oldest` up to HEAD, which must be a straight line.
pub async fn plan_from(git: &Git, oldest: ObjectId) -> Result<Plan> {
    let oldest_hex = oldest.to_string();
    let parents = git
        .read_text(&["rev-list", "--parents", "-n1", &oldest_hex])
        .await?;
    let parent_ids: Vec<&str> = parents.split_whitespace().skip(1).collect();
    if parent_ids.len() > 1 {
        bail!("Editing merge commits isn't supported.");
    }
    if !super::ops::is_ancestor(git, &oldest_hex, "HEAD").await {
        bail!("That commit isn't part of the current branch.");
    }
    let base = parent_ids
        .first()
        .map(|p| ObjectId::from_hex(p.as_bytes()))
        .transpose()
        .context("bad commit id")?;
    let range = match base {
        Some(b) => format!("{b}..HEAD"),
        None => "HEAD".to_string(),
    };
    let out = git
        .read_text(&[
            "rev-list",
            "--reverse",
            "--topo-order",
            "--parents",
            "--format=%s",
            &range,
        ])
        .await?;
    let mut steps = Vec::new();
    let mut lines = out.lines();
    while let Some(header) = lines.next() {
        let Some(ids) = header.strip_prefix("commit ") else {
            continue;
        };
        let ids: Vec<&str> = ids.split_whitespace().collect();
        if ids.len() > 2 {
            bail!(
                "There's a merge commit between that commit and HEAD, which isn't supported yet."
            );
        }
        let summary = lines.next().unwrap_or("").to_string();
        steps.push(Step {
            id: ObjectId::from_hex(ids[0].as_bytes()).context("bad commit id")?,
            summary,
            action: Action::Pick,
        });
    }
    // The range starts with `oldest` unless the branch moved after we
    // checked that `oldest` is on it, for example because a reset ran
    // at the same time.
    if steps.first().map(|s| s.id) != Some(oldest) {
        bail!("The branch changed while tergi was reading it. Try again.");
    }
    Ok(Plan { base, steps })
}

/// Whether `git commit --cleanup=whitespace` would leave nothing of a
/// message. Git refuses to commit then, so a reword or squash with such a
/// message would stop the rebase partway. These are the characters git
/// counts as whitespace.
pub fn is_blank_message(msg: &str) -> bool {
    msg.chars().all(|c| matches!(c, ' ' | '\t' | '\n' | '\r'))
}

/// Refuse a plan that git would stop partway through, or carry out in a
/// way the user didn't ask for.
pub fn check(plan: &Plan) -> Result<()> {
    if plan.steps.first().is_some_and(|s| s.action.melds()) {
        bail!(
            "The oldest commit can't be squashed or fixed up, because there's nothing before it to meld into."
        );
    }
    for step in &plan.steps {
        if let Action::Reword(msg) | Action::Squash(msg) = &step.action
            && is_blank_message(msg)
        {
            bail!("The new message for commit {} is empty.", step.id.short());
        }
    }
    // A rebase with `--root` replays the commits onto an empty commit that
    // git makes for the purpose. If every commit is dropped, the branch
    // ends up on that empty commit, because git can't leave it with none.
    if plan.base.is_none()
        && !plan.steps.is_empty()
        && plan.steps.iter().all(|s| s.action == Action::Drop)
    {
        bail!("Dropping every commit down to the root would leave the branch with no commits.");
    }
    Ok(())
}

/// Write the todo list for `plan`, with message files in `dir`.
///
/// The list is bytes, because it names the message files by their paths,
/// and a path needn't be UTF-8. Git reads it as bytes too.
pub fn build_todo(plan: &Plan, dir: &Path) -> Result<Vec<u8>> {
    check(plan)?;
    let mut todo = Vec::new();
    for (i, step) in plan.steps.iter().enumerate() {
        let id = step.id;
        let summary = step.summary.replace('\n', " ");
        match &step.action {
            Action::Pick => todo.extend(format!("pick {id} {summary}\n").bytes()),
            Action::Edit => todo.extend(format!("edit {id} {summary}\n").bytes()),
            Action::Drop => todo.extend(format!("drop {id} {summary}\n").bytes()),
            Action::Fixup => todo.extend(format!("fixup {id} {summary}\n").bytes()),
            Action::Reword(msg) | Action::Squash(msg) => {
                let verb = if matches!(step.action, Action::Reword(_)) {
                    "pick"
                } else {
                    "fixup"
                };
                let file = dir.join(format!("msg-{i}"));
                // Each todo line ends at a newline, and quoting can't
                // hide one from git.
                if path_bytes(&file).contains(&b'\n') {
                    bail!(
                        "Can't rewrite history in a repository whose path contains a line break."
                    );
                }
                let quoted = shell_quote(path_bytes(&file))?;
                std::fs::write(&file, msg).context("could not write message file")?;
                todo.extend(format!("{verb} {id} {summary}\n").bytes());
                todo.extend(AMEND);
                todo.extend(quoted);
                todo.push(b'\n');
            }
        }
    }
    Ok(todo)
}

/// How the `exec` line after a reword or squash starts. It gives the commit
/// its new message.
const AMEND: &[u8] = b"exec git commit --amend --allow-empty --no-verify --cleanup=whitespace -F ";

/// The file in `.git/rebase-merge/` where `fixup_staged_into` leaves the
/// id of its fixup commit when the rebase stops. Git deletes the folder
/// when the rebase ends, however it ends.
const FIXUP_FILE: &str = "tergi-fixup";

/// The git directory. Git prints it as bytes, and it needn't be UTF-8.
async fn git_dir(git: &Git) -> Result<PathBuf> {
    let out = git.read(&["rev-parse", "--absolute-git-dir"]).await?;
    let dir = out.stdout.strip_suffix(b"\n").unwrap_or(&out.stdout);
    Ok(fs_path(dir).to_path_buf())
}

pub(crate) async fn scratch_dir(git: &Git) -> Result<PathBuf> {
    let dir = git_dir(git).await?.join("tergi");
    tokio::fs::create_dir_all(&dir)
        .await
        .context("could not create scratch dir")?;
    Ok(dir)
}

/// Fail if a rebase, merge, cherry-pick, revert or `git am` is unfinished.
/// Git would refuse to start a rebase then anyway, but `finish` would see
/// the old operation and report that the new rebase stopped.
pub(crate) async fn ensure_idle(git: &Git) -> Result<()> {
    let what = match state(git).await {
        RepoState::Clean => return Ok(()),
        RepoState::Rebase { .. } => "rebase",
        RepoState::Am { .. } => "git am",
        RepoState::Merge => "merge",
        RepoState::CherryPick(_) => "cherry-pick",
        RepoState::Revert(_) => "revert",
    };
    bail!("A {what} is in progress. Continue or abort it first.");
}

/// How every `git rebase` that we run starts. `git pull` and the user's own
/// rebases start without it, which `adopt_messages` allows for.
///
/// When a rebase stops, git prepares the next commit message with comments
/// in it: the files that conflicted, the template for an amend, or the
/// messages of a fixup that conflicted. It expects `git commit` to strip
/// them, and with `GIT_EDITOR=true` nobody edits them out. So the rebase
/// runs with `commit.cleanup=strip`, whatever the user set.
///
/// Stripping removes every line that starts with the comment character.
/// With `#`, that would include lines such as `#42 Fix the crash`. tergi
/// keeps those lines when it commits, so a commit that only moves
/// shouldn't lose them. So the comment character is a control character
/// that no message line starts with. Git passes both settings on to the
/// `exec` lines, but those name their own cleanup.
const REBASE: [&str; 5] = [
    "-c",
    "commit.cleanup=strip",
    "-c",
    "core.commentChar=\x01",
    "rebase",
];

/// Run the rebase described by `plan`. `exe` is the tergi executable, used
/// as the sequence editor.
pub async fn run(git: &Git, plan: &Plan, exe: &Path) -> Result<Outcome> {
    run_with(git, plan, exe, None).await
}

/// Run the rebase described by `plan`, but replay the commits onto `onto`
/// instead of `plan.base`, which is where the range of commits starts.
pub async fn run_onto(git: &Git, plan: &Plan, exe: &Path, onto: ObjectId) -> Result<Outcome> {
    run_with(git, plan, exe, Some(onto)).await
}

async fn run_with(git: &Git, plan: &Plan, exe: &Path, onto: Option<ObjectId>) -> Result<Outcome> {
    if plan.steps.is_empty() {
        return Ok(Outcome::Done);
    }
    ensure_idle(git).await?;
    let dir = scratch_dir(git).await?;
    let todo = build_todo(plan, &dir)?;
    let todo_file = dir.join("todo");
    tokio::fs::write(&todo_file, todo)
        .await
        .context("could not write todo")?;
    // Git runs this through the shell, so the paths are quoted as bytes.
    let editor = [
        shell_quote(path_bytes(exe))?,
        b" __seq-editor ".to_vec(),
        shell_quote(path_bytes(&todo_file))?,
    ]
    .concat();
    let base = plan.base.map(|b| b.to_string());
    let onto = onto.map(|o| o.to_string());
    let mut args = REBASE.to_vec();
    args.extend(["-i", "--autostash"]);
    if let Some(o) = &onto {
        args.extend(["--onto", o]);
    }
    match &base {
        Some(b) => args.push(b),
        None => args.push("--root"),
    }
    let result = git
        .run_opts(
            &args,
            &RunOpts {
                env: vec![("GIT_SEQUENCE_EDITOR", OsString::from_vec(editor))],
                ..Default::default()
            },
        )
        .await;
    finish(git, result.map(|_| ())).await
}

/// Delete `.git/tergi/` once no rebase is in progress. A stopped rebase
/// still needs it, because its `exec` lines read the message files.
async fn remove_scratch_dir(git: &Git) {
    let Ok(git_dir) = git_dir(git).await else {
        return;
    };
    if matches!(state_in(&git_dir, None), RepoState::Rebase { .. }) {
        return;
    }
    // Leftover files do no harm, so a failure here isn't worth reporting.
    let _ = tokio::fs::remove_dir_all(git_dir.join("tergi")).await;
}

async fn finish(git: &Git, result: Result<()>) -> Result<Outcome> {
    let stopped = matches!(state(git).await, RepoState::Rebase { .. });
    if !stopped {
        remove_scratch_dir(git).await;
    } else if let Ok(dir) = git_dir(git).await {
        // If this fails, the messages only keep comments that the user can
        // delete. That's not worth failing a rebase that has started.
        let _ = release_messages(git, &dir).await;
    }
    match result {
        Ok(()) if stopped => Ok(Outcome::Stopped),
        Ok(()) => Ok(Outcome::Done),
        Err(_) if stopped => Ok(Outcome::Stopped),
        Err(e) => Err(e),
    }
}

/// Called as `tergi __seq-editor <prepared> <git's todo>`. Replace git's todo
/// with ours, after checking both mention the same commits. If they don't,
/// the history changed under us and the rebase is aborted.
pub fn seq_editor_main(prepared: &Path, target: &Path) -> Result<()> {
    // Both lists can hold bytes that aren't UTF-8, in paths, in branch
    // names and in commit subjects.
    let ours = std::fs::read(prepared).context("could not read prepared todo")?;
    let theirs = std::fs::read(target).context("could not read git's todo")?;
    let ids = |todo: &[u8]| -> Vec<Vec<u8>> {
        let lines = todo.split(|&b| b == b'\n');
        let mut v: Vec<_> = lines.filter_map(commit_of).map(<[u8]>::to_vec).collect();
        v.sort();
        v
    };
    let a = ids(&ours);
    let b = ids(&theirs);
    let same = a.len() == b.len()
        && a.iter()
            .all(|full| b.iter().any(|short| full.starts_with(short)));
    if !same {
        bail!("The commits to rebase changed since tergi planned this rebase.");
    }
    std::fs::write(target, keep_ref_updates(&ours, &theirs)).context("could not write todo")?;
    Ok(())
}

/// The id of the commit that a line of a todo list names.
fn commit_of(line: &[u8]) -> Option<&[u8]> {
    let mut words = line
        .split(u8::is_ascii_whitespace)
        .filter(|w| !w.is_empty());
    matches!(
        words.next()?,
        b"pick"
            | b"p"
            | b"fixup"
            | b"f"
            | b"drop"
            | b"d"
            | b"edit"
            | b"e"
            | b"squash"
            | b"s"
            | b"reword"
            | b"r"
    )
    // With `rebase.autoSquash`, git writes `fixup -C <id>` for a commit
    // that `git commit --fixup=amend:` or `--fixup=reword:` made.
    .then(|| words.find(|w| !matches!(*w, b"-C" | b"-c")))
    .flatten()
}

/// Our todo list with the `update-ref` lines of git's added.
///
/// With `rebase.updateRefs`, git's list has such a line after each commit
/// that another branch is at, and moves the branch to where the rebase is
/// then. In our list the line goes after the same commit, and after
/// everything that is melded into that or amends it, so that the branch
/// gets the finished commit.
fn keep_ref_updates(ours: &[u8], theirs: &[u8]) -> Vec<u8> {
    let mut updates: Vec<(&[u8], &[u8])> = Vec::new();
    let mut commit = None;
    for line in theirs.split_inclusive(|&b| b == b'\n') {
        if let Some(id) = commit_of(line) {
            commit = Some(id);
        } else if let Some(id) = commit
            && (line.starts_with(b"update-ref ") || line.starts_with(b"u "))
        {
            updates.push((id, line));
        }
    }
    let mut out = Vec::with_capacity(ours.len());
    let mut waiting: Vec<&[u8]> = Vec::new();
    for line in ours.split_inclusive(|&b| b == b'\n') {
        if line.starts_with(b"pick ") || line.starts_with(b"edit ") {
            out.extend(waiting.drain(..).flatten());
        }
        out.extend(line);
        if let Some(full) = commit_of(line) {
            let here = updates.iter().filter(|(id, _)| full.starts_with(id));
            waiting.extend(here.map(|(_, update)| update));
        }
    }
    out.extend(waiting.into_iter().flatten());
    out
}

pub async fn continue_rebase(git: &Git) -> Result<Outcome> {
    if let Ok(dir) = git_dir(git).await {
        let dir = dir.join("rebase-merge");
        take_back_messages(&dir)?;
        adopt_messages(git, &dir).await?;
    }
    let r = git.run(&[&REBASE[..], &["--continue"]].concat()).await;
    let r = r.map(|_| ());
    finish(git, r).await
}

pub async fn skip_rebase(git: &Git) -> Result<Outcome> {
    if let Ok(dir) = git_dir(git).await {
        let dir = dir.join("rebase-merge");
        take_back_messages(&dir)?;
        drop_amend_line(&dir)?;
        strip_head(git, &dir).await?;
        restart_fixup_chain(&dir)?;
    }
    let r = git.run(&[&REBASE[..], &["--skip"]].concat()).await;
    let r = r.map(|_| ());
    finish(git, r).await
}

/// The comment character of `REBASE`.
const COMMENT: &[u8] = b"\x01";

/// The messages in `.git/rebase-merge/` that git goes on with after a
/// stop. The second is the one that a chain of fixups builds up.
const MESSAGES: [&str; 2] = ["message", "message-squash"];

fn write_message(path: &Path, text: &[u8]) -> Result<()> {
    std::fs::write(path, text).context("could not write the message")
}

/// Where `release_messages` keeps one of the `MESSAGES` as git left it.
fn kept(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("tergi-{name}"))
}

/// Make the messages that a rebase of ours left for the next commit fit
/// the user's settings, when it stops.
///
/// The user may go on in a terminal, with `git rebase --continue` or
/// `git commit`. Git then takes comments that start with `COMMENT` for
/// text. So we take out the list of conflicts, and the comments in the
/// messages of a fixup chain get the user's own comment character.
async fn release_messages(git: &Git, git_dir: &Path) -> Result<()> {
    let dir = git_dir.join("rebase-merge");
    // `git commit` reads this one.
    let merge_msg = git_dir.join("MERGE_MSG");
    if let Some(texts) = chain_messages(&dir) {
        let comment = user_comment(git).await;
        for (name, text) in MESSAGES.iter().zip(texts) {
            std::fs::write(kept(&dir, name), &text).context("could not keep the message")?;
            write_message(&dir.join(name), &replace_comments(&text, COMMENT, &comment))?;
        }
        if let Ok(text) = std::fs::read(&merge_msg) {
            write_message(&merge_msg, &replace_comments(&text, COMMENT, &comment))?;
        }
        return Ok(());
    }
    for path in [dir.join("message"), merge_msg] {
        if let Ok(text) = std::fs::read(&path)
            && let Some(end) = conflicts_start(&text)
            && text[end..].starts_with(COMMENT)
        {
            write_message(&path, &text[..end])?;
        }
    }
    Ok(())
}

/// The `MESSAGES`, if the rebase stopped in a chain of fixups.
///
/// The second can be left over from an earlier chain. Only when a commit
/// of the chain conflicts do both start with the same line, git's comment
/// that says how many messages there are.
fn chain_messages(dir: &Path) -> Option<[Vec<u8>; 2]> {
    let [message, squash] = MESSAGES.map(|f| std::fs::read(dir.join(f)).unwrap_or_default());
    let first = |text: &[u8]| text.split(|&b| b == b'\n').next().map(<[u8]>::to_vec);
    (!squash.is_empty() && first(&message) == first(&squash)).then_some([message, squash])
}

/// Undo what `release_messages` did to the messages of a fixup chain, if
/// they are still as it left them. The comments in them can be told from
/// the user's own lines again then, such as `# Heading`.
fn take_back_messages(dir: &Path) -> Result<()> {
    let Some(now) = chain_messages(dir) else {
        return Ok(());
    };
    let before = MESSAGES.map(|f| std::fs::read(kept(dir, f)).unwrap_or_default());
    let same = before.iter().zip(&now).all(|(before, now)| {
        first_comment(now).is_some_and(|c| replace_comments(before, COMMENT, c) == *now)
    });
    if same {
        for (name, text) in MESSAGES.iter().zip(before) {
            write_message(&dir.join(name), &text)?;
        }
    }
    Ok(())
}

/// What git starts comments with in the user's own commands.
async fn user_comment(git: &Git) -> Vec<u8> {
    let names = r"^core\.comment(char|string)$";
    let out = git.read(&["config", "-z", "--get-regexp", names]).await;
    let set = out.ok().and_then(|out| {
        // The one that git reads last wins.
        let last = out.stdout.strip_suffix(b"\0")?.rsplit(|&b| b == 0).next()?;
        let at = last.iter().position(|&b| b == b'\n')?;
        Some(last[at + 1..].to_vec())
    });
    // With `auto`, git picks a character only once it has the message. In
    // a rebase it uses `#`.
    set.filter(|c| !c.is_empty() && !c.eq_ignore_ascii_case(b"auto"))
        .unwrap_or_else(|| b"#".to_vec())
}

/// Make the messages that a stopped rebase left for the next commit fit
/// the settings in `REBASE`.
///
/// A rebase that was started in a terminal or by `git pull` has written
/// its comments with the user's comment character. With `REBASE`, git
/// would take them for text and commit them.
async fn adopt_messages(git: &Git, dir: &Path) -> Result<()> {
    // A fixup or squash conflicted. Its message and the one that the next
    // in the chain adds to both start with a comment.
    if let Some(texts) = chain_messages(dir) {
        for (name, text) in MESSAGES.iter().zip(texts) {
            if let Some(comment) = first_comment(&text).filter(|c| *c != COMMENT) {
                write_message(&dir.join(name), &replace_comments(&text, comment, COMMENT))?;
            }
        }
        return Ok(());
    }
    // Otherwise the only comments are the list of conflicts at the end.
    let message = dir.join("message");
    let Ok(text) = std::fs::read(&message) else {
        return Ok(());
    };
    let Some(end) = conflicts_start(&text) else {
        return Ok(());
    };
    // At an `edit` step git adds no comments, so the list is the commit's
    // own, perhaps from a conflict long ago.
    if let Ok(stopped) = std::fs::read_to_string(dir.join("stopped-sha"))
        && let Ok(original) = super::ops::commit_message(git, stopped.trim()).await
        && original.as_bytes() == text.trim_ascii_end()
    {
        return Ok(());
    }
    write_message(&message, &text[..end])
}

/// What the comments start with in the message of a fixup chain. Git always
/// starts it with one. A comment string with a space in it gives only the
/// part before the space, which all the comments start with too.
fn first_comment(text: &[u8]) -> Option<&[u8]> {
    text.split(|&b| b == b' ').next().filter(|c| !c.is_empty())
}

/// Make the comments in the message of a fixup chain that start with
/// `comment` start with `with` instead.
/// Git puts a space or a tab after the comment character unless the line
/// is empty, so a line such as `#42 Fix the crash` isn't a comment. We
/// can't tell a line such as `# Heading` from one, so it goes, as it
/// would with git alone.
fn replace_comments(text: &[u8], comment: &[u8], with: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for line in text.split_inclusive(|&b| b == b'\n') {
        match line.strip_prefix(comment) {
            Some(rest) if matches!(rest.first(), None | Some(b' ' | b'\t' | b'\n')) => {
                out.extend(with);
                out.extend(rest);
            }
            _ => out.extend(line),
        }
    }
    out
}

/// Where the comments start that git puts below the message of a pick that
/// conflicted. They are the line `# Conflicts:` and a line for each file,
/// with `#`, a tab and the path.
///
/// Whatever comes before `Conflicts:` is the comment character. With
/// `commit.cleanup=scissors`, a scissors line and some more comments come
/// first.
fn conflicts_start(text: &[u8]) -> Option<usize> {
    let lines: Vec<&[u8]> = text.split_inclusive(|&b| b == b'\n').collect();
    let heading = lines.iter().rposition(|l| l.ends_with(b" Conflicts:\n"))?;
    let comment = lines[heading].strip_suffix(b" Conflicts:\n")?;
    let commented = |lines: &[&[u8]]| lines.iter().all(|l| l.starts_with(comment));
    let paths = &lines[heading + 1..];
    if comment.is_empty()
        || !commented(paths)
        || !paths.first()?[comment.len()..].starts_with(b"\t")
    {
        return None;
    }
    let scissors = [comment, b" ------------------------ >8 "].concat();
    let start = lines[..heading]
        .iter()
        .rposition(|l| l.starts_with(&scissors))
        .filter(|&i| commented(&lines[i..heading]))
        .unwrap_or(heading);
    Some(lines[..start].iter().map(|l| l.len()).sum())
}

/// Take git's comments out of HEAD's message, if HEAD is the unfinished
/// commit of a fixup chain that was started without `REBASE`.
///
/// Until a chain ends, git leaves the comments in, unless
/// `commit.cleanup` is `strip`. When the user skips a fixup, git goes on
/// from HEAD's message, and with `REBASE` it would take them for text.
/// Git amends the commit at the end of the chain, so it doesn't matter
/// that a signature is lost here.
async fn strip_head(git: &Git, dir: &Path) -> Result<()> {
    let read = |file: &str| std::fs::read(dir.join(file)).unwrap_or_default();
    // Git lists the fixups of the chain up to the one that conflicted. With
    // only one, HEAD is still the commit that the chain started from.
    if read("current-fixups")
        .trim_ascii()
        .split(|&b| b == b'\n')
        .count()
        < 2
    {
        return Ok(());
    }
    let head = git.read_text(&["rev-parse", "HEAD"]).await?;
    if read("amend").trim_ascii() != head.trim().as_bytes() {
        return Ok(());
    }
    let squash = read("message-squash");
    let Some(comment) = first_comment(&squash) else {
        return Ok(());
    };
    let raw = git.read(&["cat-file", "commit", head.trim()]).await?.stdout;
    let Some(end) = raw.windows(2).position(|w| w == b"\n\n") else {
        return Ok(());
    };
    let (headers, message) = raw.split_at(end + 2);
    let message = replace_comments(message, comment, COMMENT);
    if !message.starts_with(COMMENT) {
        return Ok(());
    }
    let mut commit = Vec::new();
    let mut signature = false;
    for line in headers.split_inclusive(|&b| b == b'\n') {
        // A header that goes on over several lines goes on with lines that
        // start with a space.
        signature = line.starts_with(b"gpgsig") || signature && line.starts_with(b" ");
        if !signature {
            commit.extend(line);
        }
    }
    let stdin = |input| RunOpts {
        stdin: Some(input),
        ..Default::default()
    };
    let strip = [REBASE[2], REBASE[3], "stripspace", "--strip-comments"];
    commit.extend(git.read_opts(&strip, &stdin(message)).await?.stdout);
    let store = ["hash-object", "-t", "commit", "-w", "--stdin"];
    let id = git.run_opts(&store, &stdin(commit)).await?.text();
    git.run(&["update-ref", "--no-deref", "HEAD", id.trim(), head.trim()])
        .await?;
    // Git only goes on if HEAD is the commit that it meant to amend.
    std::fs::write(dir.join("amend"), id).context("could not write the commit to amend")
}

/// A reword or squash is a `pick` or `fixup` followed by an `exec` line
/// that amends the commit with the new message. When the pick or fixup
/// conflicts and the user skips it, git would still run that line, and it
/// would give the message to the commit before. So skipping takes the line
/// out of the todo list too.
fn drop_amend_line(dir: &Path) -> Result<()> {
    let (Ok(done), Ok(todo)) = (
        std::fs::read(dir.join("done")),
        std::fs::read(dir.join("git-rebase-todo")),
    ) else {
        return Ok(());
    };
    let last = done.trim_ascii_end().rsplit(|&b| b == b'\n').next();
    let verb = last.and_then(|l| l.split(u8::is_ascii_whitespace).next());
    if !matches!(verb, Some(b"pick" | b"p" | b"fixup" | b"f")) || !todo.starts_with(AMEND) {
        return Ok(());
    }
    let rest = todo
        .iter()
        .position(|&b| b == b'\n')
        .map_or(&[][..], |i| &todo[i + 1..]);
    std::fs::write(dir.join("git-rebase-todo"), rest).context("could not write the todo list")
}

/// Git commits each fixup in a chain as it goes, and expects the message
/// of every commit but the last to keep its comments. When the user skips
/// a fixup in the middle of a chain, git reads the message so far back
/// from HEAD. But `commit.cleanup=strip` has already removed the comments
/// there, and git then loses the message, so continuing at a later
/// conflict fails because the message is empty.
///
/// HEAD's message is already what the chain should end up with, so we
/// make git start a new chain from it. Git counts the fixups in the chain
/// by the lines of `current-fixups`, and starts a new chain when the file
/// is missing. If the skipped fixup was the last of its chain, git needs
/// the file to finish the chain, so we leave it alone then.
fn restart_fixup_chain(dir: &Path) -> Result<()> {
    let Ok(todo) = std::fs::read(dir.join("git-rebase-todo")) else {
        return Ok(());
    };
    let next = todo
        .split(|&b| b == b'\n')
        .map(<[u8]>::trim_ascii)
        .find(|l| !l.is_empty() && !l.starts_with(b"#") && !l.starts_with(b"\x01"));
    let verb = next.and_then(|l| l.split(u8::is_ascii_whitespace).next());
    if !matches!(verb, Some(b"fixup" | b"f" | b"squash" | b"s")) {
        return Ok(());
    }
    match std::fs::remove_file(dir.join("current-fixups")) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).context("could not reset the fixup chain")
        }
        _ => Ok(()),
    }
}

pub async fn abort_rebase(git: &Git) -> Result<()> {
    let fixup = match git_dir(git).await {
        Ok(dir) => std::fs::read_to_string(dir.join("rebase-merge").join(FIXUP_FILE)).ok(),
        Err(_) => None,
    };
    git.run(&["rebase", "--abort"]).await?;
    // Aborting goes back to where the rebase started, which for
    // `fixup_staged_into` is its fixup commit. Take that commit off again,
    // so the changes are staged as they were.
    if let Some(fixup) = fixup
        && git
            .read_text(&["rev-parse", "HEAD"])
            .await
            .is_ok_and(|head| head.trim() == fixup.trim())
    {
        git.run(&["reset", "--soft", "HEAD~1"]).await?;
    }
    remove_scratch_dir(git).await;
    Ok(())
}

/// Rebase the current branch onto a ref, given by its full name, or onto
/// another commit.
pub async fn rebase_onto(git: &Git, upstream: impl AsRef<[u8]>) -> Result<Outcome> {
    ensure_idle(git).await?;
    let upstream = super::ops::exact_name(git, upstream.as_ref()).await;
    let mut args: Vec<&OsStr> = REBASE.iter().map(OsStr::new).collect();
    args.extend([
        OsStr::new("--autostash"),
        OsStr::new("--end-of-options"),
        os_str(&upstream),
    ]);
    let r = git.run(&args).await.map(|_| ());
    finish(git, r).await
}

/// Commit the staged changes as a fixup of `target` and meld them in.
///
/// The plan does that rather than `--autosquash`, which finds the target
/// by its subject, so it can miss it, and melds every other `fixup!`
/// commit in the range too.
pub async fn fixup_staged_into(git: &Git, exe: &Path, target: ObjectId) -> Result<Outcome> {
    let t = target.to_string();
    if !super::ops::is_ancestor(git, &t, "HEAD").await {
        bail!("That commit isn't part of the current branch.");
    }
    ensure_idle(git).await?;
    let mut plan = plan_from(git, target).await?;
    git.run(&["commit", "--no-verify", &format!("--fixup={t}")])
        .await?;
    let fixup = git.read_text(&["rev-parse", "HEAD"]).await?;
    let step = Step {
        id: ObjectId::from_hex(fixup.trim().as_bytes()).context("bad commit id")?,
        summary: format!("fixup! {}", plan.steps[0].summary),
        action: Action::Fixup,
    };
    plan.steps.insert(1, step);
    let r = run(git, &plan, exe).await;
    if r.is_err()
        && state(git).await == RepoState::Clean
        && git
            .read_text(&["rev-parse", "HEAD"])
            .await
            .is_ok_and(|head| head == fixup)
    {
        // The rebase never started. Take the fixup commit off again, so the
        // changes are staged as they were.
        let _ = git.run(&["reset", "--soft", "HEAD~1"]).await;
    }
    if let Ok(dir) = git_dir(git).await {
        let dir = dir.join("rebase-merge");
        if dir.is_dir() {
            // Without the file, aborting would leave the fixup commit
            // behind. That's not worth failing a rebase that has started.
            let _ = std::fs::write(dir.join(FIXUP_FILE), fixup.trim());
        }
    }
    r
}

/// Change the message of a single commit.
pub async fn reword(git: &Git, exe: &Path, id: ObjectId, message: &str) -> Result<Outcome> {
    let head = git.read_text(&["rev-parse", "HEAD"]).await?;
    if ObjectId::from_hex(head.trim().as_bytes()).ok() == Some(id) {
        git.run_opts(
            &[
                "commit",
                "--amend",
                "--only",
                "--allow-empty",
                "--cleanup=whitespace",
                "-F",
                "-",
            ],
            &RunOpts {
                stdin: Some(message.as_bytes().to_vec()),
                ..Default::default()
            },
        )
        .await?;
        return Ok(Outcome::Done);
    }
    let mut plan = plan_from(git, id).await?;
    plan.steps[0].action = Action::Reword(message.to_string());
    run(git, &plan, exe).await
}

/// Apply one action to a single commit, keeping everything else.
pub async fn single(git: &Git, exe: &Path, id: ObjectId, action: Action) -> Result<Outcome> {
    let mut plan = if action.melds() {
        // Meld into the parent, so the range has to start one earlier.
        let parent = git.read_text(&["rev-parse", &format!("{id}^")]).await?;
        let parent =
            ObjectId::from_hex(parent.trim().as_bytes()).context("commit has no parent")?;
        plan_from(git, parent).await?
    } else {
        plan_from(git, id).await?
    };
    let step = plan
        .steps
        .iter_mut()
        .find(|s| s.id == id)
        .context("commit not found in range")?;
    step.action = action;
    run(git, &plan, exe).await
}

/// Who wrote a commit and when, as git prints them. Editing a commit's
/// contents makes a new commit, which gets these, so that it doesn't
/// change who wrote the changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Author {
    name: Vec<u8>,
    email: Vec<u8>,
    /// In git's own format, `<seconds> <offset>`.
    date: Vec<u8>,
}

impl Author {
    pub(crate) async fn of(git: &Git, id: ObjectId) -> Result<Author> {
        let out = git
            .read(&[
                "log",
                "-1",
                "--format=%an%x00%ae%x00%ad",
                "--date=raw",
                &id.to_string(),
            ])
            .await?;
        let text = out.stdout.strip_suffix(b"\n").unwrap_or(&out.stdout);
        let mut parts = text.split(|&b| b == 0).map(<[u8]>::to_vec);
        let (Some(name), Some(email), Some(date)) = (parts.next(), parts.next(), parts.next())
        else {
            bail!("Could not read the author of commit {}.", id.short());
        };
        Ok(Author { name, email, date })
    }

    pub(crate) fn env(&self) -> Vec<(&'static str, OsString)> {
        // A leading `@` makes git read the date in its own format, whatever
        // the number looks like.
        vec![
            ("GIT_AUTHOR_NAME", OsString::from_vec(self.name.clone())),
            ("GIT_AUTHOR_EMAIL", OsString::from_vec(self.email.clone())),
            (
                "GIT_AUTHOR_DATE",
                OsString::from_vec([b"@", &self.date[..]].concat()),
            ),
        ]
    }
}

/// A commit whose contents are being edited, after `edit_contents` took it
/// off the branch and staged its changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Editing {
    /// The commit being edited.
    pub commit: ObjectId,
    author: Author,
    /// Where HEAD has to be for a commit to be part of the edit. `None`
    /// means the branch has no commits, because the edited commit was its
    /// root.
    head: Option<ObjectId>,
    /// Whether a rebase stopped for the edit, so that committing should
    /// continue it.
    pub rebase: bool,
}

/// What `commit_edited` did.
#[derive(Debug)]
pub struct Committed {
    /// Git's summary line for the commit.
    pub summary: String,
    /// The edit, if it goes on because changes are left to commit.
    pub editing: Option<Editing>,
    /// How the rebase went, if the commit continued it.
    pub outcome: Option<Outcome>,
}

/// HEAD, or `None` on a branch with no commits.
pub(crate) async fn head(git: &Git) -> Result<Option<ObjectId>> {
    let out = git
        .read(&["rev-parse", "-q", "--verify", "HEAD^{commit}"])
        .await;
    match out {
        Ok(out) => Ok(Some(
            ObjectId::from_hex(out.stdout.trim_ascii()).context("bad commit id")?,
        )),
        Err(_) => Ok(None),
    }
}

/// Whether a rebase is stopped at an `edit` step, with HEAD still on the
/// commit it stopped at. Git writes that commit to `amend` then.
fn stopped_for_edit(git_dir: &Path, head: ObjectId) -> bool {
    std::fs::read_to_string(git_dir.join("rebase-merge").join("amend"))
        .is_ok_and(|id| id.trim() == head.to_string())
}

/// Take commit `id` off the branch, with its changes staged, so that the
/// user can change them and commit them again. Returns the edit and the
/// commit's message.
///
/// When `id` is HEAD, this is `git reset --soft HEAD^`, and the working
/// tree stays as it is. That also works while a rebase is stopped at an
/// `edit` step for HEAD. An older commit needs a rebase that stops at it
/// first, which stashes uncommitted changes until the rebase ends.
pub async fn edit_contents(git: &Git, exe: &Path, id: ObjectId) -> Result<(Editing, String)> {
    let hex = id.to_string();
    let parents = git
        .read_text(&["rev-list", "--parents", "-n1", &hex])
        .await?;
    let parents: Vec<ObjectId> = parents
        .split_whitespace()
        .skip(1)
        .map(|p| ObjectId::from_hex(p.as_bytes()))
        .collect::<Result<_, _>>()
        .context("bad commit id")?;
    if parents.len() > 1 {
        bail!("Editing merge commits isn't supported.");
    }
    let message = super::ops::commit_message(git, &hex).await?;
    let author = Author::of(git, id).await?;
    let git_dir = git_dir(git).await?;
    let on_branch = git.read(&["symbolic-ref", "-q", "HEAD"]).await.is_ok();
    let rebase = if head(git).await? == Some(id) {
        match state(git).await {
            RepoState::Clean => false,
            RepoState::Rebase { .. } if stopped_for_edit(&git_dir, id) => true,
            _ => bail!("Something is in progress. Continue or abort it first."),
        }
    } else {
        if parents.is_empty() {
            bail!("The contents of the root commit can only be edited while it's the only commit.");
        }
        if single(git, exe, id, Action::Edit).await? != Outcome::Stopped
            || !head(git)
                .await?
                .is_some_and(|h| stopped_for_edit(&git_dir, h))
        {
            bail!("The rebase didn't stop at the commit.");
        }
        true
    };
    match parents.first() {
        Some(_) => {
            git.run(&["reset", "--soft", "HEAD^"]).await?;
        }
        // A root commit has no parent to reset to. Deleting the branch
        // leaves it with no commits and the changes staged, as they were
        // before the first commit. A detached HEAD can't be deleted, though.
        None if on_branch && !rebase => {
            git.run(&["update-ref", "-d", "HEAD", &hex]).await?;
        }
        None => bail!("The contents of the root commit can only be edited on a branch."),
    }
    let editing = Editing {
        commit: id,
        author,
        head: parents.first().copied(),
        rebase,
    };
    Ok((editing, message))
}

/// Commit the staged changes with `message`, as part of `editing`. The
/// commit gets the edited commit's author. If it leaves nothing else to
/// commit, it continues the rebase that stopped for the edit.
///
/// If HEAD has moved since, something else changed the branch, and the
/// edit is over. The commit is then an ordinary one.
pub async fn commit_edited(git: &Git, message: &str, editing: &Editing) -> Result<Committed> {
    if head(git).await? != editing.head {
        return Ok(Committed {
            summary: super::ops::commit(git, message, false).await?,
            editing: None,
            outcome: None,
        });
    }
    let summary = super::ops::commit_with(git, message, false, editing.author.env()).await?;
    let mut committed = Committed {
        summary,
        editing: None,
        outcome: None,
    };
    if !editing.rebase || !matches!(state(git).await, RepoState::Rebase { .. }) {
        return Ok(committed);
    }
    if !changes_left(git, editing.commit).await? {
        committed.outcome = Some(continue_rebase(git).await?);
    } else {
        committed.editing = Some(Editing {
            head: head(git).await?,
            ..editing.clone()
        });
    }
    Ok(committed)
}

/// Whether anything of an edit is left to commit: changes to tracked files,
/// which git won't continue with, or files that the edited commit added
/// and that are now untracked, because the user unstaged them to commit
/// them separately. Other untracked files don't count, since they may
/// have been there all along.
async fn changes_left(git: &Git, edited: ObjectId) -> Result<bool> {
    // Git exits with 1 when the index or the working tree differs from HEAD.
    if git
        .read(&["diff", "--quiet", "--no-ext-diff", "HEAD", "--"])
        .await
        .is_err()
    {
        return Ok(true);
    }
    let added = git
        .read(&[
            "diff-tree",
            "-r",
            "-z",
            "--no-commit-id",
            "--name-only",
            "--no-renames",
            "--diff-filter=A",
            "--root",
            &edited.to_string(),
        ])
        .await?
        .stdout;
    if added.is_empty() {
        return Ok(false);
    }
    let tracked = git
        .read(&["ls-files", "-z", "--cached", "--full-name"])
        .await?
        .stdout;
    let tracked: std::collections::HashSet<&[u8]> = tracked.split(|&b| b == 0).collect();
    let top = git.read(&["rev-parse", "--show-toplevel"]).await?.stdout;
    let top = fs_path(top.strip_suffix(b"\n").unwrap_or(&top)).to_path_buf();
    Ok(added
        .split(|&b| b == 0)
        .filter(|p| !p.is_empty() && !tracked.contains(p))
        .any(|p| top.join(fs_path(p)).symlink_metadata().is_ok()))
}

/// Drop several commits, or meld them together. A fixup or squash melds
/// them all into the oldest of them, which keeps its place in the branch.
/// The others move down to it, past any commits between them. A fixup
/// keeps the oldest commit's message, and a squash gives the result the
/// new message.
pub async fn several(git: &Git, exe: &Path, ids: &[ObjectId], action: Action) -> Result<Outcome> {
    let oldest = oldest_of(git, ids).await?;
    let mut plan = plan_from(git, oldest).await?;
    apply_to_several(&mut plan, ids, action)?;
    run(git, &plan, exe).await
}

/// The commit that all of `ids` descend from, if it's one of them.
async fn oldest_of(git: &Git, ids: &[ObjectId]) -> Result<ObjectId> {
    let mut args = vec!["merge-base".to_string(), "--octopus".to_string()];
    args.extend(ids.iter().map(ObjectId::to_string));
    let base = git
        .read_text(&args)
        .await
        .ok()
        .and_then(|out| ObjectId::from_hex(out.trim().as_bytes()).ok());
    match base {
        Some(b) if ids.contains(&b) => Ok(b),
        _ => bail!("The selected commits aren't all part of the current branch."),
    }
}

/// Set the steps for `several`. The plan starts at the oldest of `ids`.
pub fn apply_to_several(plan: &mut Plan, ids: &[ObjectId], action: Action) -> Result<()> {
    if ids.iter().any(|id| !plan.steps.iter().any(|s| s.id == *id)) {
        bail!("The selected commits aren't all part of the current branch.");
    }
    let chosen = |s: &Step| ids.contains(&s.id);
    if !action.melds() {
        for step in plan.steps.iter_mut().filter(|s| chosen(s)) {
            step.action = action.clone();
        }
        return Ok(());
    }
    let n = plan.steps.iter().filter(|s| chosen(s)).count();
    if n < 2 {
        bail!("Select at least two commits to meld together.");
    }
    if !plan.steps.first().is_some_and(chosen) {
        bail!("The oldest of the selected commits has to start the plan.");
    }
    // Commits with others between them move down to the oldest, in their
    // order, as `--autosquash` would move them. The others keep theirs.
    let (mut melded, rest): (Vec<Step>, Vec<Step>) = std::mem::take(&mut plan.steps)
        .into_iter()
        .partition(|s| chosen(s));
    melded.extend(rest);
    plan.steps = melded;
    for step in &mut plan.steps[1..n] {
        step.action = Action::Fixup;
    }
    // The message goes on the newest one, so that it applies once all of
    // them are melded in.
    plan.steps[n - 1].action = action;
    Ok(())
}

/// Move a commit one step towards HEAD (`newer`) or away from it.
pub async fn move_commit(git: &Git, exe: &Path, id: ObjectId, newer: bool) -> Result<Outcome> {
    let start = if newer {
        id
    } else {
        let parent = git.read_text(&["rev-parse", &format!("{id}^")]).await?;
        ObjectId::from_hex(parent.trim().as_bytes()).context("commit has no parent")?
    };
    let mut plan = plan_from(git, start).await?;
    let pos = plan
        .steps
        .iter()
        .position(|s| s.id == id)
        .context("commit not found")?;
    let other = if newer { pos + 1 } else { pos.wrapping_sub(1) };
    if other >= plan.steps.len() {
        bail!("Can't move the commit any further.");
    }
    plan.steps.swap(pos, other);
    run(git, &plan, exe).await
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoState {
    Clean,
    Rebase {
        /// The branch being rebased. Its name needn't be UTF-8.
        head_name: Option<BString>,
        step: Option<u32>,
        total: Option<u32>,
        /// The commit the rebase stopped at, for `edit` steps and conflicts.
        stopped: Option<String>,
    },
    /// `git am` is applying patches.
    Am {
        step: Option<u32>,
        total: Option<u32>,
    },
    Merge,
    CherryPick(Sequence),
    Revert(Sequence),
}

/// How far a cherry-pick or revert got. Both can take several commits,
/// and git calls that a sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sequence {
    /// It stopped at a commit, for example because of a conflict.
    Stopped,
    /// The user has committed or reset the commit it stopped at without
    /// continuing, and `left` more commits come after it.
    Between { left: usize },
}

impl RepoState {
    /// Whether there is a commit to skip. A merge has none. Once the user
    /// has committed the one that a cherry-pick or revert stopped at, git
    /// refuses to skip anything until it stops again.
    pub fn can_skip(&self) -> bool {
        match self {
            RepoState::Rebase { .. } | RepoState::Am { .. } => true,
            RepoState::CherryPick(s) | RepoState::Revert(s) => *s == Sequence::Stopped,
            RepoState::Merge | RepoState::Clean => false,
        }
    }
}

/// A cherry-pick or revert that is stopped at a commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Picking {
    CherryPick,
    Revert,
}

/// Ask git for the cherry-pick or revert that is stopped at a commit, in a
/// repository with the reftable format. Git keeps `CHERRY_PICK_HEAD` and
/// `REVERT_HEAD` in the tables there, where `state_in` can't see them.
/// With any other format, this is `None`.
pub async fn picking_in_tables(git: &Git) -> Option<Picking> {
    if !uses_tables(&git_dir(git).await.ok()?) {
        return None;
    }
    let out = git
        .read_text(&[
            "for-each-ref",
            "--include-root-refs",
            "--format=%(refname)",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
        ])
        .await
        .ok()?;
    match out.lines().next()? {
        "CHERRY_PICK_HEAD" => Some(Picking::CherryPick),
        "REVERT_HEAD" => Some(Picking::Revert),
        _ => None,
    }
}

fn uses_tables(git_dir: &Path) -> bool {
    git_dir.join("reftable").is_dir()
}

pub async fn state(git: &Git) -> RepoState {
    let Ok(dir) = git_dir(git).await else {
        return RepoState::Clean;
    };
    state_in(&dir, picking_in_tables(git).await)
}

/// What is in progress in the repository. This only looks at files, so
/// that the app can call it while it handles an event. What
/// `picking_in_tables` found comes along, since no file says it.
pub fn state_in(git_dir: &Path, in_tables: Option<Picking>) -> RepoState {
    let read = |p: &Path| {
        std::fs::read_to_string(p)
            .ok()
            .map(|s| s.trim().to_string())
    };
    for sub in ["rebase-merge", "rebase-apply"] {
        let d = git_dir.join(sub);
        if d.is_dir() {
            let (step, total) = if sub == "rebase-merge" {
                (read(&d.join("msgnum")), read(&d.join("end")))
            } else {
                (read(&d.join("next")), read(&d.join("last")))
            };
            let (step, total) = (
                step.and_then(|s| s.parse().ok()),
                total.and_then(|s| s.parse().ok()),
            );
            // `git rebase --apply` and `git am` share a folder, but only
            // `git am` makes this file in it.
            if sub == "rebase-apply" && d.join("applying").exists() {
                return RepoState::Am { step, total };
            }
            return RepoState::Rebase {
                head_name: std::fs::read(d.join("head-name")).ok().map(|h| {
                    let h = h.trim_ascii();
                    h.strip_prefix(b"refs/heads/").unwrap_or(h).into()
                }),
                step,
                total,
                stopped: read(&d.join("stopped-sha")),
            };
        }
    }
    if git_dir.join("MERGE_HEAD").exists() {
        return RepoState::Merge;
    }
    let picking = if uses_tables(git_dir) {
        in_tables
    } else if git_dir.join("CHERRY_PICK_HEAD").exists() {
        Some(Picking::CherryPick)
    } else if git_dir.join("REVERT_HEAD").exists() {
        Some(Picking::Revert)
    } else {
        None
    };
    match picking {
        Some(Picking::CherryPick) => RepoState::CherryPick(Sequence::Stopped),
        Some(Picking::Revert) => RepoState::Revert(Sequence::Stopped),
        None => sequence_in(git_dir).unwrap_or(RepoState::Clean),
    }
}

/// A cherry-pick or revert of several commits that has some left, though
/// git has deleted `CHERRY_PICK_HEAD` or `REVERT_HEAD`, as it does when
/// the user commits. `git status` tells the two apart by the first line
/// of the todo list too. That line is the commit git stopped at, which
/// stays in the list until git continues. When it's the last one, git
/// deletes the list along with the ref.
fn sequence_in(git_dir: &Path) -> Option<RepoState> {
    // Git writes the list with the subjects of the commits, which needn't
    // be UTF-8.
    let todo = std::fs::read(git_dir.join("sequencer").join("todo")).ok()?;
    let mut lines = todo
        .split(|&b| b == b'\n')
        .map(<[u8]>::trim_ascii)
        .filter(|l| !l.is_empty());
    let verb = lines.next()?.split(u8::is_ascii_whitespace).next()?;
    let sequence = Sequence::Between {
        left: lines.count(),
    };
    match verb {
        b"pick" | b"p" => Some(RepoState::CherryPick(sequence)),
        b"revert" => Some(RepoState::Revert(sequence)),
        _ => None,
    }
}

/// Whether aborting would leave the branch as it is, rather than take it
/// back to where the operation started. Git does that when HEAD isn't at
/// the commit where git left it, so that it doesn't throw away a commit
/// that the user made. It then only forgets the commits that are left.
pub fn abort_keeps_commits(git_dir: &Path, state: &RepoState, head: Option<ObjectId>) -> bool {
    let dir = match state {
        RepoState::CherryPick(_) | RepoState::Revert(_) => git_dir.join("sequencer"),
        RepoState::Am { .. } => git_dir.join("rebase-apply"),
        _ => return false,
    };
    // A cherry-pick or revert of one commit has no `sequencer` folder.
    if !dir.is_dir() {
        return false;
    }
    // The file is empty if the branch had no commits.
    let left_at = std::fs::read(dir.join("abort-safety"))
        .ok()
        .and_then(|id| ObjectId::from_hex(id.trim_ascii()).ok());
    left_at != head
}

/// How `git am` goes on or ends.
///
/// When it stops, it says why on stdout, such as that nothing is staged,
/// and only the advice on which commands to run goes to stderr. The error
/// we show is stderr unless that's empty, so the advice is off.
const AM: [&str; 3] = ["-c", "advice.mergeConflict=false", "am"];

async fn run_am(git: &Git, how: &str) -> Result<()> {
    git.run(&[&AM[..], &[how]].concat()).await.map(|_| ())
}

pub async fn continue_op(git: &Git, state: &RepoState) -> Result<Outcome> {
    match state {
        RepoState::Rebase { .. } => continue_rebase(git).await,
        RepoState::Am { .. } => run_am(git, "--continue").await.map(|()| Outcome::Done),
        RepoState::Merge => {
            git.run(&["merge", "--continue"]).await?;
            Ok(Outcome::Done)
        }
        RepoState::CherryPick(_) => {
            git.run(&["cherry-pick", "--continue"]).await?;
            Ok(Outcome::Done)
        }
        RepoState::Revert(_) => {
            git.run(&["revert", "--continue"]).await?;
            Ok(Outcome::Done)
        }
        RepoState::Clean => Ok(Outcome::Done),
    }
}

/// What aborting did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Aborted {
    /// The branch is back where the operation started.
    Undone,
    /// The operation is over, but git left the branch as it was. See
    /// `abort_keeps_commits`.
    Kept,
}

pub async fn abort_op(git: &Git, state: &RepoState) -> Result<Aborted> {
    // Git only prints a warning when it keeps the commits, so we find out
    // the way it does.
    let kept = abort_keeps_commits(&git_dir(git).await?, state, head(git).await?);
    match state {
        RepoState::Rebase { .. } => abort_rebase(git).await?,
        RepoState::Am { .. } => run_am(git, "--abort").await?,
        RepoState::Merge => git.run(&["merge", "--abort"]).await.map(|_| ())?,
        RepoState::CherryPick(_) => git.run(&["cherry-pick", "--abort"]).await.map(|_| ())?,
        RepoState::Revert(_) => git.run(&["revert", "--abort"]).await.map(|_| ())?,
        RepoState::Clean => {}
    }
    Ok(if kept { Aborted::Kept } else { Aborted::Undone })
}

pub async fn skip_op(git: &Git, state: &RepoState) -> Result<Outcome> {
    match state {
        RepoState::Rebase { .. } => skip_rebase(git).await,
        RepoState::Am { .. } => run_am(git, "--skip").await.map(|()| Outcome::Done),
        RepoState::CherryPick(_) => {
            git.run(&["cherry-pick", "--skip"]).await?;
            Ok(Outcome::Done)
        }
        RepoState::Revert(_) => {
            git.run(&["revert", "--skip"]).await?;
            Ok(Outcome::Done)
        }
        _ => Ok(Outcome::Done),
    }
}
