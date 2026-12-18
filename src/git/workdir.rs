//! Loading the working directory state: status plus the unstaged, staged
//! and untracked diffs shown in the staging view.

use std::collections::HashSet;
use std::ffi::OsString;
use std::sync::Arc;

use anyhow::Result;
use bstr::{BStr, BString, ByteSlice as _};

use super::cli::{Git, RunOpts};
use super::commit::{BINARY_TEST_LEN, FileTexts, diff_texts, is_binary};
use super::diff::{FileDiff, FileStatus, parse_unified};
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
///
/// The staged diff finds renames as `diff.renames` says, like `git diff
/// --cached`. The unstaged diff never does (`UNSTAGED`).
const DIFF: &[&str] = &[
    "diff",
    "--no-ext-diff",
    "--no-color",
    "--src-prefix=a/",
    "--dst-prefix=b/",
];

/// What the unstaged diff adds to `DIFF`. In the working tree, git can
/// only pair a deleted file with one added by `git add -N`, whose index
/// entry is empty. Lines of that rename would make a patch for the old
/// file's text, which can't apply to the empty entry.
const UNSTAGED: &str = "--no-renames";

/// Only this many untracked files get their contents read and shown.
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
        let staged_diff = if status.has_staged() {
            let mut args = [DIFF, staged_side].concat();
            args.extend(["--full-index", &u]);
            Some(git.read(&args).await?.stdout)
        } else {
            None
        };

        let mut conflicted_files = Vec::new();
        for e in status.conflicted() {
            let data = read_worktree(&git.workdir().join(fs_path(e.path()))).await;
            conflicted_files.push((e.path().to_owned(), data));
        }

        let mut untracked_files = Vec::new();
        let mut modes = FileModes::new(git);
        for (i, e) in status.untracked().enumerate() {
            untracked_files.push(if i < MAX_UNTRACKED_DIFFS {
                read_untracked(&mut modes, e.path()).await
            } else {
                let mut f = FileDiff::new(FileStatus::Untracked, None, Some(e.path().to_owned()));
                f.too_large = true;
                Untracked { f, data: None }
            });
        }

        // Parsing and diffing can take a while for big changes, so do it
        // off the async threads.
        let mut wd = crate::util::blocking(move || {
            let mut unstaged =
                unstaged_diff.map_or_else(Vec::new, |d| parse_unified(&d, line_limit));
            let staged = staged_diff.map_or_else(Vec::new, |d| parse_unified(&d, line_limit));

            let mut conflicted = Vec::new();
            let mut conflicted_texts = Vec::new();
            for (path, data) in conflicted_files {
                let mut f = FileDiff::new(
                    FileStatus::Conflicted,
                    Some(path.clone()),
                    Some(path.clone()),
                );
                // `git diff` lists conflicted files as "unmerged" with a
                // combined diff. We show them separately, so drop them from
                // `unstaged`.
                unstaged.retain(|u| u.path() != path.as_bstr());
                let mut texts = FileTexts::default();
                match data {
                    Some(Contents::Binary) => f.binary = true,
                    Some(Contents::Text(text)) => {
                        f.hunks = diff_texts(b"", &text, context);
                        f.old_path = Some(path);
                        texts.new = Some(String::from_utf8_lossy(&text).into());
                    }
                    None => {}
                }
                conflicted.push(f);
                conflicted_texts.push(texts);
            }

            let (untracked, untracked_texts): (Vec<_>, _) = untracked_files
                .into_iter()
                .map(|u| diff_untracked(u, context, line_limit))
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

        mark_unchanged_binaries(git, staged_side, &mut wd.staged).await;
        mark_unchanged_binaries(git, unstaged_side, &mut wd.unstaged).await;

        // The old side of a staged file is in HEAD, and its new side is in
        // the index. The index also has the old side of an unstaged file.
        // `--full-index` gives us their ids, so we never have to name a
        // blob by its path.
        let blob = |f: &FileDiff, id: Option<ObjectId>| id.filter(|id| !f.binary && !id.is_null());
        let mut ids = Vec::new();
        for f in &wd.staged {
            ids.push(blob(f, f.old_id));
            ids.push(blob(f, f.new_id));
        }
        for f in &wd.unstaged {
            ids.push(blob(f, f.old_id));
        }
        let mut blobs = read_blobs(git, &ids).await.into_iter();
        for _ in &wd.staged {
            let old = blobs.next().flatten();
            let new = blobs.next().flatten();
            wd.staged_texts.push(FileTexts { old, new });
        }
        for f in &wd.unstaged {
            let old = blobs.next().flatten();
            let new = match &f.new_path {
                Some(p) if !f.binary => read_text(&git.workdir().join(fs_path(p))).await,
                _ => None,
            };
            wd.unstaged_texts.push(FileTexts { old, new });
        }
        Ok(wd)
    }

    pub fn change_count(&self) -> usize {
        let mut paths: Vec<&BStr> = self.status.entries.iter().map(Entry::path).collect();
        paths.dedup();
        paths.len()
    }
}

/// Whether git's diff left out the contents of `f`, because they didn't
/// change. That's a rename or copy without changes, or a file whose mode
/// alone changed. Git prints an `index` line, and says whether the file
/// is binary, only for contents that changed.
fn unchanged_contents(f: &FileDiff) -> bool {
    matches!(
        f.status,
        FileStatus::Modified | FileStatus::Renamed | FileStatus::Copied
    ) && f.old_id.is_none()
}

/// Mark the files whose contents didn't change as binary if git would
/// call them binary. `git diff --numstat` says, with `-` for the counts,
/// and it decides the way the diff does: by the `diff` attribute, which
/// the `binary` attribute unsets, and otherwise by a NUL byte in the
/// first 8000 bytes of either side. `side` picks out the same changes as
/// the diff that listed `files`. If git fails, the files stay as they
/// are.
///
/// Git pairs a renamed or copied file with its source only when both
/// paths are in the pathspec, so we name both.
async fn mark_unchanged_binaries(git: &Git, side: &[&str], files: &mut [Arc<FileDiff>]) {
    let mut paths: Vec<&BString> = files
        .iter()
        .filter(|f| unchanged_contents(f))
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
        if unchanged_contents(f) && binary.contains(f.path()) {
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

/// What a file in the working tree holds, as far as we read it.
enum Contents {
    Text(Vec<u8>),
    /// A binary file, of which we only read the start.
    Binary,
}

/// Read a file in the working tree the way git would store it. For a
/// symlink, that is the path it points to, not the file there. Anything
/// that is neither, such as a directory or a FIFO, and a file we can't
/// read, give `None`. Opening a FIFO would wait for a writer.
///
/// A binary file can be huge, so we only read as much of it as
/// `is_binary` looks at. Text files are read whatever their size.
async fn read_worktree(path: &std::path::Path) -> Option<Contents> {
    use tokio::io::AsyncReadExt as _;
    let meta = tokio::fs::symlink_metadata(path).await.ok()?;
    if meta.is_symlink() {
        let target = tokio::fs::read_link(path).await.ok()?;
        return Some(Contents::Text(target.into_os_string().into_encoded_bytes()));
    }
    if !meta.is_file() {
        return None;
    }
    let mut file = tokio::fs::File::open(path).await.ok()?;
    let mut data = Vec::new();
    (&mut file)
        .take(BINARY_TEST_LEN as u64)
        .read_to_end(&mut data)
        .await
        .ok()?;
    if is_binary(&data) {
        return Some(Contents::Binary);
    }
    file.read_to_end(&mut data).await.ok()?;
    Some(Contents::Text(data))
}

/// The text of a file in the working tree, unless it's binary.
async fn read_text(path: &std::path::Path) -> Option<Arc<str>> {
    match read_worktree(path).await? {
        Contents::Text(data) => Some(String::from_utf8_lossy(&data).into()),
        Contents::Binary => None,
    }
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

/// Works out the mode git would record for a new file.
struct FileModes<'a> {
    git: &'a Git,
    /// Whether git looks at the executable bit, from `core.fileMode`. We
    /// only ask once we find an executable file.
    trust_executable: Option<bool>,
}

impl<'a> FileModes<'a> {
    fn new(git: &'a Git) -> Self {
        FileModes {
            git,
            trust_executable: None,
        }
    }

    async fn regular(&mut self, meta: &std::fs::Metadata) -> &'static str {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o100 == 0 {
            return "100644";
        }
        let trust = match self.trust_executable {
            Some(t) => t,
            None => {
                let t = self
                    .git
                    .read_text(&["config", "--type=bool", "core.fileMode"])
                    .await
                    .map_or(true, |v| v.trim() != "false");
                self.trust_executable = Some(t);
                t
            }
        };
        if trust { "100755" } else { "100644" }
    }
}

/// An untracked file with its mode filled in, and its contents if we
/// could read them.
struct Untracked {
    f: FileDiff,
    data: Option<Contents>,
}

async fn read_untracked(modes: &mut FileModes<'_>, rel: &BStr) -> Untracked {
    let mut f = FileDiff::new(FileStatus::Untracked, None, Some(rel.to_owned()));
    let path = modes.git.workdir().join(fs_path(rel));
    let Ok(meta) = tokio::fs::symlink_metadata(&path).await else {
        return Untracked { f, data: None };
    };
    if meta.is_symlink() {
        // Git stores a symlink as a file that holds the path it points at.
        f.new_mode = Some("120000".into());
    } else if meta.is_file() {
        f.new_mode = Some(modes.regular(&meta).await.into());
    }
    let data = read_worktree(&path).await;
    Untracked { f, data }
}

/// The diff for an untracked file, which adds every line, and its text.
/// Files with more than `line_limit` lines are marked `too_large` instead.
fn diff_untracked(u: Untracked, context: u32, line_limit: usize) -> (FileDiff, FileTexts) {
    let Untracked { mut f, data } = u;
    let mut texts = FileTexts::default();
    match data {
        Some(Contents::Binary) => f.binary = true,
        Some(Contents::Text(data)) => {
            f.hunks = diff_texts(b"", &data, context);
            if f.line_count() > line_limit {
                f.too_large = true;
                f.hunks.clear();
            }
            texts.new = Some(String::from_utf8_lossy(&data).into());
        }
        None => {}
    }
    (f, texts)
}

/// Load an untracked file's diff without the line limit, for "show
/// anyway".
pub async fn load_full_untracked(git: &Git, path: &BStr, context: u32) -> (FileDiff, FileTexts) {
    let u = read_untracked(&mut FileModes::new(git), path).await;
    crate::util::blocking(move || diff_untracked(u, context, usize::MAX)).await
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
