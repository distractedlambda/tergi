//! Loading the working directory state: status plus the unstaged, staged
//! and untracked diffs shown in the staging view.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::sync::Arc;

use anyhow::Result;
use bstr::{BStr, BString, ByteSlice as _};

use super::cli::{Git, RunOpts};
use super::diff::{
    FileDiff, FileStatus, FileTexts, PLUMBING, Settings, file_texts, is_binary, old_blob,
    parse_unified,
};
use super::status::{Change, Entry, Status};
use crate::git::ObjectId;
use crate::util::{fs_path, one_line};

#[derive(Debug, Clone, Default)]
pub struct Workdir {
    pub status: Status,
    pub unstaged: Vec<Arc<FileDiff>>,
    pub staged: Vec<Arc<FileDiff>>,
    pub untracked: Vec<Arc<FileDiff>>,
    pub conflicted: Vec<Arc<FileDiff>>,
    /// Full text of both sides of each file, for syntax highlighting.
    /// Indexed like the lists above.
    pub unstaged_texts: Vec<FileTexts>,
    pub staged_texts: Vec<FileTexts>,
    pub untracked_texts: Vec<FileTexts>,
    pub conflicted_texts: Vec<FileTexts>,
}

/// Which changes of the working directory a diff shows, and the git
/// plumbing command that prints them.
#[derive(Debug, Clone)]
enum Changes {
    /// `git diff-files`, from the index to the working tree. It never
    /// finds renames. In the working tree, git can only pair a deleted
    /// file with one added by `git add -N`, whose index entry is empty.
    /// Lines of that rename would make a patch for the old file's text,
    /// which can't apply to the empty entry.
    Unstaged,
    /// `git diff-index --cached`, from a tree to the index: HEAD's, or
    /// the empty tree before the first commit. It finds renames, and
    /// copies, as `diff.renames` says, like `git diff --cached`.
    Staged(String),
}

impl Changes {
    /// The staged changes. Without a commit to compare with, the index
    /// is compared with the empty tree, whose id `git hash-object` gives,
    /// because it depends on the repository's hash.
    async fn staged(git: &Git, head: Option<&str>) -> Result<Changes> {
        if let Some(head) = head {
            return Ok(Changes::Staged(head.to_string()));
        }
        let opts = RunOpts {
            stdin: Some(Vec::new()),
            ..RunOpts::default()
        };
        let out = git
            .read_opts(&["hash-object", "-t", "tree", "--stdin"], &opts)
            .await?;
        Ok(Changes::Staged(out.text().trim().to_string()))
    }

    /// The command that prints these changes in `format`, such as `-p`,
    /// to the files in `paths`, or to every file if there are none.
    ///
    /// `--ita-invisible-in-index` leaves out the files that `git add -N`
    /// added, as `git diff` does. Their index entries are empty, so the
    /// staged diff would show them as new empty files. The unstaged diff
    /// shows them as new files either way.
    fn command(&self, settings: &Settings, format: &[&str], paths: &[&BStr]) -> Vec<OsString> {
        let (command, base): (&[&str], _) = match self {
            Changes::Unstaged => (&["diff-files"], None),
            Changes::Staged(base) => (&["diff-index", "--cached"], Some(base)),
        };
        let renames = matches!(self, Changes::Staged(_));
        let mut args: Vec<OsString> = [command, PLUMBING, &["--ita-invisible-in-index"], format]
            .concat()
            .into_iter()
            .map(OsString::from)
            .collect();
        args.extend(settings.args(renames).into_iter().map(OsString::from));
        args.extend(base.map(OsString::from));
        if !paths.is_empty() {
            args.push("--".into());
            args.extend(paths.iter().map(|p| super::ops::pathspec(p)));
        }
        args
    }

    /// The command that prints these changes as patches with `context`
    /// lines around each hunk, and the full ids of their blobs.
    fn patch(&self, settings: &Settings, context: u32, paths: &[&BStr]) -> Vec<OsString> {
        let u = format!("-U{context}");
        self.command(settings, &["-p", "--full-index", &u], paths)
    }
}

/// What `diff_worktree` got from git.
#[derive(Default)]
struct Diffed {
    /// The patches of the files that git could diff.
    patch: Vec<u8>,
    /// Why git couldn't diff the others, by path.
    failed: HashMap<BString, String>,
}

/// How often `diff_worktree` runs git at most.
const MAX_DIFF_RUNS: usize = 100;

/// Diff the working tree with the index, as `Changes::Unstaged`. `paths`
/// are the files that git will find changes in.
///
/// `git diff-files` stops at the first file that it can't read, or whose
/// required clean filter fails, such as git-lfs's when it isn't
/// installed. So if git fails, we diff each half of the files on its own,
/// and so on, until only the files at fault are left. That takes a few
/// runs for each of them. If there are too many, the files that we didn't
/// get to are in `failed` too.
async fn diff_worktree(
    git: &Git,
    settings: &Settings,
    context: u32,
    paths: &[&BStr],
    opts: &RunOpts,
) -> Diffed {
    let mut diffed = Diffed::default();
    let mut todo = vec![paths];
    let mut runs = 0;
    while let Some(part) = todo.pop() {
        runs += 1;
        let only = if runs == 1 { &[] } else { part };
        let args = Changes::Unstaged.patch(settings, context, only);
        let error = match git.read_opts(&args, opts).await {
            Ok(out) => {
                diffed.patch.extend(out.stdout);
                continue;
            }
            Err(e) => e,
        };
        if part.len() > 1 && runs + todo.len() + 2 <= MAX_DIFF_RUNS {
            let (a, b) = part.split_at(part.len() / 2);
            todo.extend([b, a]);
            continue;
        }
        let why = if part.len() > 1 {
            "Not diffed, because git failed on too many other files".to_owned()
        } else {
            diff_error(&error)
        };
        let failed = part.iter().map(|&p| (p.to_owned(), why.clone()));
        diffed.failed.extend(failed);
    }
    diffed
}

/// The line to show in place of the diff of a file that git couldn't
/// diff.
fn diff_error(e: &anyhow::Error) -> String {
    let text = format!("{e:#}");
    // The first line says which git command failed, which doesn't matter
    // here.
    let why = text.split_once('\n').map_or(text.as_str(), |(_, why)| why);
    let why = why.lines().collect::<Vec<_>>().join("; ");
    let why = why.strip_prefix("error: ").unwrap_or(&why);
    format!("Could not diff: {}", one_line(why, 1000))
}

/// Only this many untracked files get diffed and shown.
const MAX_UNTRACKED_DIFFS: usize = 200;

impl Workdir {
    pub async fn load(git: &Git, context: u32, line_limit: usize) -> Result<Workdir> {
        let status = Status::load(git).await?;
        let settings = Settings::load(git).await?;
        let staged = Changes::staged(git, status.head_oid.as_deref()).await?;
        let unstaged_paths: Vec<&BStr> = status.unstaged().map(Entry::path).collect();
        let unstaged_diff = if unstaged_paths.is_empty() {
            Diffed::default()
        } else {
            let opts = RunOpts::default();
            diff_worktree(git, &settings, context, &unstaged_paths, &opts).await
        };
        let staged_diff = if status.has_staged() {
            let args = staged.patch(&settings, context, &[]);
            Some(git.read(&args).await?.stdout)
        } else {
            None
        };

        // Untracked and conflicted files aren't in the index, so git diffs
        // them as new files, in a scratch index of their own.
        let new_paths: Vec<&BStr> = status
            .untracked()
            .take(MAX_UNTRACKED_DIFFS)
            .chain(status.conflicted())
            .map(Entry::path)
            .collect();
        let new_diff = diff_new_files(git, &settings, &new_paths, context).await;

        // Parsing can take a while for big changes, so do it off the async
        // threads.
        let mut wd = crate::util::blocking(move || {
            let mut unstaged = parse_unified(&unstaged_diff.patch, line_limit);
            if !unstaged_diff.failed.is_empty() {
                let failed = status.unstaged().filter_map(|e| {
                    let why = unstaged_diff.failed.get(e.path())?;
                    Some(undiffed_file(e, why.clone()))
                });
                unstaged.extend(failed);
                // Git lists the files in this order too.
                unstaged.sort_by(|a, b| a.path().cmp(b.path()));
            }
            let staged = staged_diff.map_or_else(Vec::new, |d| parse_unified(&d, line_limit));
            let mut new_files = new_files_by_path(new_diff);

            let (conflicted, conflicted_texts): (Vec<_>, Vec<_>) = status
                .conflicted()
                .map(|e| {
                    // The unstaged diff lists conflicted files as
                    // "unmerged" with a combined diff. We show them
                    // separately, so drop them from `unstaged`.
                    unstaged.retain(|u| u.path() != e.path());
                    conflicted_file(e.path(), new_files.remove(e.path()))
                })
                .unzip();

            let (untracked, untracked_texts): (Vec<_>, Vec<_>) = status
                .untracked()
                .enumerate()
                .map(|(i, e)| {
                    if i < MAX_UNTRACKED_DIFFS {
                        untracked_file(e.path(), new_files.remove(e.path()), line_limit)
                    } else {
                        let path = Some(e.path().to_owned());
                        let mut f = FileDiff::new(FileStatus::Untracked, None, path);
                        f.too_large = true;
                        (f, FileTexts::default())
                    }
                })
                .unzip();

            let arcs = |files: Vec<FileDiff>| files.into_iter().map(Arc::new).collect();
            Workdir {
                status,
                unstaged: arcs(unstaged),
                staged: arcs(staged),
                untracked: arcs(untracked),
                conflicted: arcs(conflicted),
                unstaged_texts: Vec::new(),
                staged_texts: Vec::new(),
                untracked_texts,
                conflicted_texts,
            }
        })
        .await;

        mark_unchanged_binaries(git, &settings, &staged, &mut wd.staged).await;
        mark_unchanged_binaries(git, &settings, &Changes::Unstaged, &mut wd.unstaged).await;

        // The old side of a staged file is in HEAD, and the old side of an
        // unstaged one is in the index. `--full-index` gives us their ids,
        // so we never have to name a blob by its path. The new sides come
        // from the old ones and the diffs (`file_texts`).
        let ids: Vec<_> = wd
            .staged
            .iter()
            .chain(&wd.unstaged)
            .map(|f| old_blob(f))
            .collect();
        let blobs = read_blobs(git, &ids).await;
        Ok(crate::util::blocking(move || {
            let mut blobs = blobs.into_iter();
            for f in &wd.staged {
                let texts = file_texts(f, blobs.next().flatten().as_deref());
                wd.staged_texts.push(texts);
            }
            for f in &wd.unstaged {
                let texts = file_texts(f, blobs.next().flatten().as_deref());
                wd.unstaged_texts.push(texts);
            }
            wd
        })
        .await)
    }

    pub fn change_count(&self) -> usize {
        let mut paths: Vec<&BStr> = self.status.entries.iter().map(Entry::path).collect();
        paths.dedup();
        paths.len()
    }
}

/// Mark the files whose contents didn't change (`FileDiff::same_contents`)
/// as binary if git would call them binary. Git's diff prints an `index`
/// line, and says whether the file is binary, only for contents that
/// changed. `git diff --numstat` says for every file, with `-` for the
/// counts, and it decides the way the diff does: by the `diff` attribute,
/// which the `binary` attribute unsets, and otherwise by a NUL byte in
/// the first 8000 bytes of either side. `changes` are the ones that the
/// diff that listed `files` showed. If git fails, the files stay as they
/// are.
///
/// Git pairs a renamed or copied file with its source only when both
/// paths are in the pathspec, so we name both.
async fn mark_unchanged_binaries(
    git: &Git,
    settings: &Settings,
    changes: &Changes,
    files: &mut [Arc<FileDiff>],
) {
    let mut paths: Vec<&BStr> = files
        .iter()
        .filter(|f| f.same_contents())
        .flat_map(|f| f.old_path.iter().chain(&f.new_path))
        .map(|p| p.as_bstr())
        .collect();
    if paths.is_empty() {
        return;
    }
    paths.sort_unstable();
    paths.dedup();
    let args = changes.command(settings, &["--numstat", "-z"], &paths);
    let Ok(out) = git.read(&args).await else {
        return;
    };
    let binary = binary_paths(&out.stdout);
    for f in files {
        if f.same_contents() && binary.contains(f.path()) {
            Arc::make_mut(f).binary = true;
        }
    }
}

/// The paths that `git diff --numstat -z` calls binary, by the counts of
/// `-` it gives them. A renamed or copied file goes by its new path.
fn binary_paths(numstat: &[u8]) -> HashSet<BString> {
    let mut binary = HashSet::new();
    let mut fields = numstat.split(|&b| b == 0);
    while let Some(field) = fields.next() {
        // "<added>\t<removed>\t<path>". For a rename or copy, the path is
        // empty, and the old and new paths follow in fields of their own.
        let mut parts = field.splitn(3, |&b| b == b'\t');
        let (Some(added), Some(_), Some(path)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let path = if path.is_empty() {
            fields.nth(1)
        } else {
            Some(path)
        };
        if let Some(path) = path
            && added == b"-"
        {
            binary.insert(path.into());
        }
    }
    binary
}

/// Read each blob. Ids that aren't there or aren't blobs, and blobs that
/// are binary, give `None`. If git fails, every id does.
///
/// The ids come from the diff's `index` lines. The caller leaves out the
/// files that git's diff calls binary, so we don't read those. The id of
/// a submodule names a commit in the submodule, which usually isn't
/// here.
async fn read_blobs(git: &Git, ids: &[Option<ObjectId>]) -> Vec<Option<Vec<u8>>> {
    let mut texts = vec![None; ids.len()];
    let asked: Vec<(usize, String)> = ids
        .iter()
        .enumerate()
        .filter_map(|(i, id)| Some((i, id.as_ref()?.to_string())))
        .collect();
    if asked.is_empty() {
        return texts;
    }
    let mut input = Vec::new();
    for (_, id) in &asked {
        input.extend_from_slice(id.as_bytes());
        input.push(b'\n');
    }
    let opts = RunOpts {
        stdin: Some(input),
        ..Default::default()
    };
    let Ok(out) = git.read_opts(&["cat-file", "--batch"], &opts).await else {
        return texts;
    };
    // Each object comes as "<id> <type> <size>\n", its contents and a
    // newline. An id that isn't there gives only "<id> missing\n".
    let mut rest = out.stdout.as_slice();
    for (i, id) in asked {
        let Some(end) = rest.iter().position(|&b| b == b'\n') else {
            break;
        };
        let header = String::from_utf8_lossy(&rest[..end]);
        rest = &rest[end + 1..];
        let fields: Vec<&str> = header.split(' ').collect();
        let [got, kind, size] = fields[..] else {
            continue;
        };
        let Some(data) = size.parse::<usize>().ok().and_then(|n| rest.get(..n)) else {
            break;
        };
        rest = rest.get(data.len() + 1..).unwrap_or_default();
        if got != id {
            break;
        }
        if kind == "blob" && !is_binary(data) {
            texts[i] = Some(data.to_vec());
        }
    }
    texts
}

/// Diff files that aren't in the index, untracked and conflicted ones, as
/// new files, the way git would stage them. `git add -N` puts them in a
/// scratch index with their modes but no contents, and `git diff-files`
/// then compares those entries with the working tree. So git runs its clean
/// filters and conversions on the files, decides which are binary, and
/// gives each its mode, as it would for `git add`. The scratch index holds
/// nothing else, so the diff lists only these files. `new_files_by_path`
/// parses it.
///
/// Folders, such as a repository inside the working tree, are left out,
/// and so are files that are gone, such as one that both sides of a merge
/// deleted. If git can't make the scratch index, the result is empty, and
/// the files show no contents until the next reload.
async fn diff_new_files(git: &Git, settings: &Settings, paths: &[&BStr], context: u32) -> Diffed {
    use std::os::unix::ffi::OsStringExt as _;
    let mut list = Vec::new();
    let mut listed = Vec::new();
    for p in paths {
        if p.ends_with(b"/") {
            continue;
        }
        // `git add` fails as a whole if a path is gone, as it would be if
        // the file was deleted after `git status` ran.
        match tokio::fs::symlink_metadata(git.workdir().join(fs_path(p))).await {
            Ok(meta) if !meta.is_dir() => {}
            _ => continue,
        }
        list.extend(super::ops::pathspec(p).into_vec());
        list.push(0);
        listed.push(*p);
    }
    if list.is_empty() {
        return Diffed::default();
    }
    // The scratch index goes outside the repository, so that loading never
    // writes to it, and two loads never share one.
    let Ok(dir) = tempfile::Builder::new().prefix("tergi-index-").tempdir() else {
        return Diffed::default();
    };
    let env = vec![("GIT_INDEX_FILE", dir.path().join("index").into_os_string())];
    let add = RunOpts {
        env: env.clone(),
        stdin: Some(list),
        ..Default::default()
    };
    // A split index would keep part of the scratch index in the git
    // directory. `--force` adds conflicted files that the ignore rules
    // match, which git still tracks. Git writes the index when only some
    // paths can't be added, such as ones outside a sparse checkout, so we
    // diff whatever it holds.
    let _ = git
        .read_opts(
            &[
                "-c",
                "core.splitIndex=false",
                "add",
                "--intent-to-add",
                "--force",
                "--pathspec-from-file=-",
                "--pathspec-file-nul",
            ],
            &add,
        )
        .await;
    let diff = RunOpts {
        env,
        ..Default::default()
    };
    diff_worktree(git, settings, context, &listed, &diff).await
}

/// The files in the output of `diff_new_files`, by path.
fn new_files_by_path(diff: Diffed) -> HashMap<BString, FileDiff> {
    let failed = diff.failed.into_iter().map(|(path, why)| {
        let mut f = FileDiff::new(FileStatus::Added, None, Some(path));
        f.error = Some(why);
        f
    });
    parse_unified(&diff.patch, usize::MAX)
        .into_iter()
        .chain(failed)
        .map(|f| (f.path().to_owned(), f))
        .collect()
}

/// A file with unstaged changes that git couldn't diff, with the reason.
fn undiffed_file(e: &Entry, why: String) -> FileDiff {
    let status = match e {
        Entry::Changed { unstaged, .. } => match unstaged {
            Change::Added => FileStatus::Added,
            Change::Deleted => FileStatus::Deleted,
            Change::TypeChange => FileStatus::TypeChange,
            _ => FileStatus::Modified,
        },
        _ => FileStatus::Modified,
    };
    let path = || Some(e.path().to_owned());
    let old = (status != FileStatus::Added).then(path).flatten();
    let new = (status != FileStatus::Deleted).then(path).flatten();
    let mut f = FileDiff::new(status, old, new);
    f.error = Some(why);
    f
}

/// An untracked file and its text, from its diff as a new file. Files
/// with more than `line_limit` lines are marked `too_large` instead.
/// Without a diff, the file shows no contents.
fn untracked_file(path: &BStr, diff: Option<FileDiff>, line_limit: usize) -> (FileDiff, FileTexts) {
    let Some(mut f) = diff else {
        let f = FileDiff::new(FileStatus::Untracked, None, Some(path.to_owned()));
        return (f, FileTexts::default());
    };
    f.status = FileStatus::Untracked;
    if f.line_count() > line_limit {
        f.too_large = true;
        f.hunks.clear();
    }
    let texts = file_texts(&f, None);
    (f, texts)
}

/// A conflicted file and its text, from its diff as a new file, which
/// shows the whole file as added, conflict markers and all. Without a
/// diff, the file shows no contents.
fn conflicted_file(path: &BStr, diff: Option<FileDiff>) -> (FileDiff, FileTexts) {
    let path = Some(path.to_owned());
    let mut f = FileDiff::new(FileStatus::Conflicted, path.clone(), path);
    let mut texts = FileTexts::default();
    if let Some(d) = diff {
        texts = file_texts(&d, None);
        f.hunks = d.hunks;
        f.binary = d.binary;
        f.error = d.error;
    }
    (f, texts)
}

/// Load an untracked file's diff without the line limit, for "show
/// anyway".
pub async fn load_full_untracked(git: &Git, path: &BStr, context: u32) -> (FileDiff, FileTexts) {
    // If the settings can't be read, git's diff fails on them too.
    let settings = Settings::load(git).await.unwrap_or_default();
    let diff = diff_new_files(git, &settings, &[path], context).await;
    let path = path.to_owned();
    crate::util::blocking(move || {
        let f = new_files_by_path(diff).remove(path.as_bstr());
        untracked_file(path.as_bstr(), f, usize::MAX)
    })
    .await
}

/// Load the diff of `file` again without the line limit, and its texts,
/// for "show anyway".
pub async fn load_full_diff(
    git: &Git,
    file: &FileDiff,
    staged: bool,
    context: u32,
) -> Result<Option<(FileDiff, FileTexts)>> {
    let settings = Settings::load(git).await?;
    let changes = if staged {
        let opts = RunOpts {
            // Git exits with 1 before the first commit.
            ok_codes: vec![1],
            ..RunOpts::default()
        };
        let head = git
            .read_opts(&["rev-parse", "--verify", "--quiet", "HEAD"], &opts)
            .await?
            .text();
        let head = head.trim();
        Changes::staged(git, (!head.is_empty()).then_some(head)).await?
    } else {
        Changes::Unstaged
    };
    // Git only pairs a renamed or copied file with its source when both
    // paths are in the pathspec.
    let paths = file.old_path.iter().chain(&file.new_path);
    let mut paths: Vec<&BStr> = paths.map(|p| p.as_bstr()).collect();
    paths.dedup();
    let out = git.read(&changes.patch(&settings, context, &paths)).await?;
    let (old_path, new_path) = (file.old_path.clone(), file.new_path.clone());
    let status = file.status;
    // A file that changed type shows up twice under the same path, once
    // deleted and once added. A copy of a file that git also renamed to
    // another path comes back as a rename, because that path isn't in the
    // pathspec, and then nothing matches.
    let Some(full) = crate::util::blocking(move || {
        parse_unified(&out.stdout, usize::MAX)
            .into_iter()
            .find(|d| d.old_path == old_path && d.new_path == new_path && d.status == status)
    })
    .await
    else {
        return Ok(None);
    };
    let old = read_blobs(git, &[old_blob(&full)]).await.pop().flatten();
    Ok(Some(
        crate::util::blocking(move || {
            let texts = file_texts(&full, old.as_deref());
            (full, texts)
        })
        .await,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_paths_from_numstat() {
        let numstat = b"-\t-\ta\tb\0\
0\t0\ttext\0\
-\t-\t\0old\0new\0\
0\t0\t\0-\0x\0\
-\t-\tlast\0";
        let mut got: Vec<BString> = binary_paths(numstat).into_iter().collect();
        got.sort();
        assert_eq!(got, ["a\tb", "last", "new"]);
    }
}
