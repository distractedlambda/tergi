//! Loading the working directory state: status plus the unstaged, staged
//! and untracked diffs shown in the staging view.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::sync::Arc;

use anyhow::Result;
use bstr::{BStr, BString, ByteSlice as _};

use super::cli::{Git, RunOpts};
use super::commit::{FileTexts, is_binary};
use super::context::Side;
use super::diff::{FileDiff, FileStatus, LineKind, parse_unified};
use super::status::{Entry, Status};
use crate::git::ObjectId;
use crate::util::fs_path;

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

/// How every `git diff` we parse starts. The user's config can change what
/// git prints. `diff.mnemonicPrefix` and `diff.noprefix` change the prefixes
/// on the paths, which `parse_unified` strips, so we name the usual ones.
/// A textconv driver, which the `diff` attribute can name, would print
/// its own text in place of the file's lines, and a patch made of those
/// lines wouldn't apply, so we turn textconv off, as `git add -p` does.
///
/// The staged diff finds renames as `diff.renames` says, like `git diff
/// --cached`. The unstaged diff never does (`UNSTAGED`).
const DIFF: &[&str] = &[
    "diff",
    "--no-ext-diff",
    "--no-textconv",
    "--no-color",
    "--src-prefix=a/",
    "--dst-prefix=b/",
];

/// What the unstaged diff adds to `DIFF`. In the working tree, git can
/// only pair a deleted file with one added by `git add -N`, whose index
/// entry is empty. Lines of that rename would make a patch for the old
/// file's text, which can't apply to the empty entry.
const UNSTAGED: &str = "--no-renames";

/// The context of the unstaged diff that the texts come from: more lines
/// than any file has, so that each file's diff is one hunk with every
/// line of the file in it.
const FULL_CONTEXT: u32 = 1_000_000_000;

/// Only this many untracked files get diffed and shown.
const MAX_UNTRACKED_DIFFS: usize = 200;

impl Workdir {
    pub async fn load(git: &Git, context: u32, line_limit: usize) -> Result<Workdir> {
        let status = Status::load(git).await?;
        let u = format!("-U{context}");
        // What each diff adds to `DIFF` to pick out its changes.
        let unstaged_side: &[&str] = &[UNSTAGED];
        let staged_side: &[&str] = if status.head_oid.is_none() {
            // There is no HEAD to compare against yet.
            &["--cached", "--root"]
        } else {
            &["--cached"]
        };
        let unstaged_diff = if status.unstaged().next().is_some() {
            let mut args = [DIFF, unstaged_side].concat();
            args.extend(["--full-index", &u]);
            let out = git.read(&args).await?;
            Some(out.stdout)
        } else {
            None
        };
        // The texts of the unstaged files, for syntax highlighting and for
        // moving the edges of hunks. The new side is the file as git sees
        // it, after its clean filters, which only git can give us. So we
        // ask for the same diff again with every line in it. Without it,
        // the files just have no texts.
        let unstaged_full = if unstaged_diff.is_some() {
            let mut args = [DIFF, unstaged_side].concat();
            let full = format!("-U{FULL_CONTEXT}");
            args.push(&full);
            git.read(&args).await.ok().map(|out| out.stdout)
        } else {
            None
        };
        let staged_diff = if status.has_staged() {
            let mut args = [DIFF, staged_side].concat();
            args.extend(["--full-index", &u]);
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
        let new_diff = diff_new_files(git, &new_paths, context).await;

        // Parsing can take a while for big changes, so do it off the async
        // threads.
        let mut wd = crate::util::blocking(move || {
            let mut unstaged =
                unstaged_diff.map_or_else(Vec::new, |d| parse_unified(&d, line_limit));
            let staged = staged_diff.map_or_else(Vec::new, |d| parse_unified(&d, line_limit));
            let mut new_files = new_files_by_path(&new_diff);

            let (conflicted, conflicted_texts): (Vec<_>, Vec<_>) = status
                .conflicted()
                .map(|e| {
                    // `git diff` lists conflicted files as "unmerged" with a
                    // combined diff. We show them separately, so drop them
                    // from `unstaged`.
                    unstaged.retain(|u| u.path() != e.path());
                    conflicted_file(e.path(), new_files.remove(e.path()))
                })
                .unzip();
            let unstaged_texts = unstaged_texts(unstaged_full.as_deref(), &unstaged);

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
                unstaged_texts,
                staged_texts: Vec::new(),
                untracked_texts,
                conflicted_texts,
            }
        })
        .await;

        mark_unchanged_binaries(git, staged_side, &mut wd.staged).await;
        mark_unchanged_binaries(git, unstaged_side, &mut wd.unstaged).await;

        // The old side of a staged file is in HEAD, and its new side is in
        // the index. `--full-index` gives us their ids, so we never have to
        // name a blob by its path.
        let blob = |f: &FileDiff, id: Option<ObjectId>| id.filter(|id| !f.binary && !id.is_null());
        let mut ids = Vec::new();
        for f in &wd.staged {
            ids.push(blob(f, f.old_id));
            ids.push(blob(f, f.new_id));
        }
        let mut blobs = read_blobs(git, &ids).await.into_iter();
        for _ in &wd.staged {
            let old = blobs.next().flatten();
            let new = blobs.next().flatten();
            wd.staged_texts.push(FileTexts { old, new });
        }
        Ok(wd)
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
/// the first 8000 bytes of either side. `side` picks out the same changes
/// as the diff that listed `files`. If git fails, the files stay as they
/// are.
///
/// Git pairs a renamed or copied file with its source only when both
/// paths are in the pathspec, so we name both.
async fn mark_unchanged_binaries(git: &Git, side: &[&str], files: &mut [Arc<FileDiff>]) {
    let mut paths: Vec<&BString> = files
        .iter()
        .filter(|f| f.same_contents())
        .flat_map(|f| f.old_path.iter().chain(&f.new_path))
        .collect();
    if paths.is_empty() {
        return;
    }
    paths.sort_unstable();
    paths.dedup();
    let mut args: Vec<OsString> = [DIFF, side, &["--numstat", "-z", "--"]]
        .concat()
        .into_iter()
        .map(OsString::from)
        .collect();
    args.extend(paths.into_iter().map(|p| super::ops::pathspec(p)));
    let Ok(out) = git.read_opts(&args, &RunOpts::default()).await else {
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

/// Read the text of each blob. Ids that aren't there or aren't blobs, and
/// blobs that are binary, give `None`. If git fails, every id does.
///
/// The ids come from the diff's `index` lines. The caller leaves out the
/// files that git's diff calls binary, so we don't read those. The id of
/// a submodule names a commit in the submodule, which usually isn't
/// here.
async fn read_blobs(git: &Git, ids: &[Option<ObjectId>]) -> Vec<Option<Arc<str>>> {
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
            texts[i] = Some(String::from_utf8_lossy(data).into());
        }
    }
    texts
}

/// Diff files that aren't in the index, untracked and conflicted ones, as
/// new files, the way git would stage them. `git add -N` puts them in a
/// scratch index with their modes but no contents, and `git diff` then
/// compares those entries with the working tree. So git runs its clean
/// filters and conversions on the files, decides which are binary, and
/// gives each its mode, as it would for `git add`. The scratch index holds
/// nothing else, so the diff lists only these files. `new_files_by_path`
/// parses it.
///
/// Folders, such as a repository inside the working tree, are left out,
/// and so are files that are gone, such as one that both sides of a merge
/// deleted. If git fails, the result is empty, and the files show no
/// contents until the next reload.
async fn diff_new_files(git: &Git, paths: &[&BStr], context: u32) -> Vec<u8> {
    use std::os::unix::ffi::OsStringExt as _;
    let mut list = Vec::new();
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
    }
    if list.is_empty() {
        return Vec::new();
    }
    // The scratch index goes outside the repository, so that loading never
    // writes to it, and two loads never share one.
    let Ok(dir) = tempfile::Builder::new().prefix("tergi-index-").tempdir() else {
        return Vec::new();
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
    let u = format!("-U{context}");
    let mut args = [DIFF, &[UNSTAGED]].concat();
    args.extend(["--full-index", &u]);
    let diff = RunOpts {
        env,
        ..Default::default()
    };
    git.read_opts(&args, &diff)
        .await
        .map(|out| out.stdout)
        .unwrap_or_default()
}

/// The files in the output of `diff_new_files`, by path.
fn new_files_by_path(diff: &[u8]) -> HashMap<BString, FileDiff> {
    parse_unified(diff, usize::MAX)
        .into_iter()
        .map(|f| (f.path().to_owned(), f))
        .collect()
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
    let new = side_text(&f, Side::New);
    (f, FileTexts { old: None, new })
}

/// A conflicted file and its text, from its diff as a new file, which
/// shows the whole file as added, conflict markers and all. Without a
/// diff, the file shows no contents.
fn conflicted_file(path: &BStr, diff: Option<FileDiff>) -> (FileDiff, FileTexts) {
    let path = Some(path.to_owned());
    let mut f = FileDiff::new(FileStatus::Conflicted, path.clone(), path);
    let mut texts = FileTexts::default();
    if let Some(d) = diff {
        texts.new = side_text(&d, Side::New);
        f.hunks = d.hunks;
        f.binary = d.binary;
    }
    (f, texts)
}

/// The texts of both sides of each of `files`, from `full`, the same diff
/// with `FULL_CONTEXT`. Indexed like `files`.
fn unstaged_texts(full: Option<&[u8]>, files: &[FileDiff]) -> Vec<FileTexts> {
    // The unstaged diff finds no renames, but a file whose type changed
    // shows up twice under its path, once deleted and once added.
    let key = |f: &FileDiff| (f.old_path.clone(), f.new_path.clone());
    let mut texts: HashMap<_, _> = full
        .map(|d| parse_unified(d, usize::MAX))
        .unwrap_or_default()
        .into_iter()
        .map(|f| {
            let old = side_text(&f, Side::Old);
            let new = side_text(&f, Side::New);
            (key(&f), FileTexts { old, new })
        })
        .collect();
    files
        .iter()
        .map(|f| texts.remove(&key(f)).unwrap_or_default())
        .collect()
}

/// One side of a file, put together from the lines of its diff. That
/// takes a diff with every line of the file in one hunk, such as the diff
/// of a new file, or one with `FULL_CONTEXT`. A binary file has no text,
/// and neither does the old side of a new file or the new side of a
/// deleted one.
fn side_text(f: &FileDiff, side: Side) -> Option<Arc<str>> {
    let (gone, only, other) = match side {
        Side::Old => (f.is_new(), f.is_deleted(), LineKind::Add),
        Side::New => (f.is_deleted(), f.is_new(), LineKind::Del),
    };
    if f.binary || f.too_large || gone {
        return None;
    }
    if f.hunks.is_empty() {
        // A new or deleted file without hunks is empty. Any other diff
        // without hunks, such as one that only changes the mode, doesn't
        // say what's in the file.
        return only.then(|| Arc::from(""));
    }
    if f.hunks.len() != 1 {
        return None;
    }
    let mut text = Vec::new();
    for line in f.hunks.iter().flat_map(|h| &h.lines) {
        if line.kind != other {
            text.extend_from_slice(line.bytes());
            if !line.no_eol {
                text.push(b'\n');
            }
        }
    }
    Some(String::from_utf8_lossy(&text).into())
}

/// Load an untracked file's diff without the line limit, for "show
/// anyway".
pub async fn load_full_untracked(git: &Git, path: &BStr, context: u32) -> (FileDiff, FileTexts) {
    let diff = diff_new_files(git, &[path], context).await;
    let path = path.to_owned();
    crate::util::blocking(move || {
        let f = new_files_by_path(&diff).remove(path.as_bstr());
        untracked_file(path.as_bstr(), f, usize::MAX)
    })
    .await
}

/// Load the diff of `file` again without the line limit, for "show anyway".
pub async fn load_full_diff(
    git: &Git,
    file: &FileDiff,
    staged: bool,
    context: u32,
) -> Result<Option<FileDiff>> {
    let u = format!("-U{context}");
    let mut args: Vec<OsString> = DIFF
        .iter()
        .chain([&u.as_str()])
        .map(OsString::from)
        .collect();
    args.push(if staged { "--cached" } else { UNSTAGED }.into());
    args.push("--".into());
    // Git only pairs a renamed or copied file with its source when both
    // paths are in the pathspec.
    let mut paths: Vec<&BString> = file.old_path.iter().chain(&file.new_path).collect();
    paths.dedup();
    args.extend(paths.into_iter().map(|p| super::ops::pathspec(p)));
    let out = git.read_opts(&args, &RunOpts::default()).await?;
    let (old_path, new_path) = (file.old_path.clone(), file.new_path.clone());
    let status = file.status;
    // A file that changed type shows up twice under the same path, once
    // deleted and once added. A copy of a file that git also renamed to
    // another path comes back as a rename, because that path isn't in the
    // pathspec, and then nothing matches.
    Ok(crate::util::blocking(move || {
        parse_unified(&out.stdout, usize::MAX)
            .into_iter()
            .find(|d| d.old_path == old_path && d.new_path == new_path && d.status == status)
    })
    .await)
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
