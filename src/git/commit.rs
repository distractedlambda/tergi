//! Loading a commit's metadata and its diff against its first parent, or
//! against another commit. Git reads the commits, lists the changed files
//! and diffs them, and hands over the old side of each file, from which
//! its texts come.

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use bstr::{BString, ByteSlice as _};
use tokio::io::{AsyncBufRead, AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _};

use super::ObjectId;
use super::cli::{Git, Process};
use super::diff::{
    FileDiff, FileStatus, FileTexts, Hunk, PLUMBING, Settings, file_texts, old_blob, parse_unified,
};
use super::log::parse_raw_date;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Person {
    pub name: String,
    pub email: String,
    pub time: i64,
    /// Offset from UTC in seconds.
    pub offset: i32,
}

#[derive(Debug, Clone)]
pub struct CommitDetail {
    pub id: ObjectId,
    pub parents: Vec<ObjectId>,
    pub message: String,
    pub author: Person,
    pub committer: Person,
    pub files: Vec<Arc<FileDiff>>,
    pub texts: Vec<FileTexts>,
    /// The commit that `files` start from, when it isn't the first parent.
    /// This is set when the user compares two commits.
    pub base: Option<Base>,
}

#[derive(Debug, Clone)]
pub struct Base {
    pub id: ObjectId,
    pub message: String,
}

pub async fn load(
    git: &Git,
    id: ObjectId,
    context: u32,
    line_limit: usize,
) -> Result<CommitDetail> {
    load_against(git, id, None, context, line_limit).await
}

/// Load `to` with its diff against `from` instead of its parent. The two
/// commits needn't be related.
pub async fn compare(
    git: &Git,
    from: ObjectId,
    to: ObjectId,
    context: u32,
    line_limit: usize,
) -> Result<CommitDetail> {
    load_against(git, to, Some(from), context, line_limit).await
}

/// Load `id` with its diff against `base`, or against its first parent if
/// there is no base.
pub async fn load_against(
    git: &Git,
    id: ObjectId,
    base: Option<ObjectId>,
    context: u32,
    line_limit: usize,
) -> Result<CommitDetail> {
    load_with(git, id, base, context, line_limit, true).await
}

/// Load `id` like `load`, but without looking for renames and copies,
/// whatever `diff.renames` says. Each file then has one path, or a path
/// on one side only, as in the working directory's diffs. Splitting a
/// commit needs that, because it moves the changes to each path on their
/// own.
pub async fn load_plain(
    git: &Git,
    id: ObjectId,
    context: u32,
    line_limit: usize,
) -> Result<CommitDetail> {
    load_with(git, id, None, context, line_limit, false).await
}

/// Load `id` with its diff against `base`, or against its first parent if
/// there is no base, looking for renames and copies only if `renames` is
/// true.
pub async fn load_with(
    git: &Git,
    id: ObjectId,
    base: Option<ObjectId>,
    context: u32,
    line_limit: usize,
    renames: bool,
) -> Result<CommitDetail> {
    let names = Names::new(renames, context);
    // A request that names only the commit gives its parents as git sees
    // them, which needn't be what the commit object says, such as in a
    // shallow clone. A request that also names a commit to diff against
    // gives that one as the parent instead. So a comparison asks about
    // `id` on its own too, even though git diffs it against its parent
    // for nothing. Diffing the base against itself costs nothing, and
    // gives us its message.
    let (mut commit, base) = match base {
        Some(b) => {
            let (ids, pairs) = ([id], [(id, b), (b, b)]);
            let (alone, against) = tokio::try_join!(
                diff_alone(git, &names, &ids),
                diff_against(git, &names, &pairs)
            )?;
            let mut commit = next(&mut alone.into_iter())?;
            let mut against = against.into_iter();
            commit.diff = next(&mut against)?.diff;
            let base = Base {
                id: b,
                message: next(&mut against)?.message,
            };
            (commit, Some(base))
        }
        None => (
            next(&mut diff_alone(git, &names, &[id]).await?.into_iter())?,
            None,
        ),
    };
    // Git doesn't diff a merge on its own, so we ask again with the first
    // parent.
    let mut untracked_diff = None;
    if let (None, [first, rest @ ..]) = (&base, &commit.parents[..])
        && !rest.is_empty()
    {
        let stash_parts: &[ObjectId] = match rest {
            [_, _] => rest,
            _ => &[],
        };
        let pairs = [(id, *first)];
        let (against, parts) = tokio::try_join!(
            diff_against(git, &names, &pairs),
            diff_alone(git, &names, stash_parts)
        )?;
        commit.diff = next(&mut against.into_iter())?.diff;
        if !stash_parts.is_empty() {
            let mut parts = parts.into_iter();
            let (index, untracked) = (next(&mut parts)?, next(&mut parts)?);
            if is_stash(*first, &index, &untracked) {
                // A stash keeps its untracked files in a root commit,
                // which git diffs against the empty tree.
                untracked_diff = Some(untracked.diff);
            }
        }
    }
    let diff = std::mem::take(&mut commit.diff);
    // Parsing can take a while for big commits, so do it off the async
    // threads.
    let files = crate::util::blocking(move || {
        let mut files = files_of(diff, false, line_limit)?;
        if let Some(d) = untracked_diff {
            files.extend(files_of(d, true, line_limit)?);
        }
        files.sort_by(|a, b| a.path().cmp(b.path()));
        anyhow::Ok(files)
    })
    .await?;
    let ids: Vec<ObjectId> = files.iter().filter_map(old_blob).collect();
    let blobs = read_blobs(git, &ids).await?;
    let texts = crate::util::blocking(move || {
        let texts = files
            .iter()
            .map(|f| {
                file_texts(
                    f,
                    old_blob(f).and_then(|id| blobs.get(&id)).map(Vec::as_slice),
                )
            })
            .collect();
        (files, texts)
    })
    .await;
    let (files, texts) = texts;
    Ok(CommitDetail {
        id,
        parents: commit.parents,
        message: commit.message,
        author: commit.author,
        committer: commit.committer,
        files: files.into_iter().map(Arc::new).collect(),
        texts,
        base,
    })
}

/// A commit and its diff, as `diff_tree` gets them from git.
struct Answer {
    parents: Vec<ObjectId>,
    author: Person,
    committer: Person,
    message: String,
    diff: Diff,
}

/// The diff of a commit, in the three forms git prints it in.
#[derive(Default)]
struct Diff {
    /// The changed files, as `--raw` lists them.
    changes: Vec<Change>,
    /// Whether git calls each of `changes` binary, from `--numstat`,
    /// which lists them in the same order.
    binary: Vec<bool>,
    /// The patch, which `parse_unified` reads.
    patch: Vec<u8>,
}

/// What `diff_tree` asks git to print about each commit, as fields that
/// each end with a NUL. The id comes first, because `read_answer` needs
/// the first byte of an answer to be hex.
const FORMAT: &str = "--format=%H%x00%P%x00%aN%x00%aE%x00%ad%x00%cN%x00%cE%x00%cd%x00%B%x00";
const FIELDS: usize = 9;

/// The line `diff_tree` sends after each request. Git prints lines that
/// don't start with an object id back as they are, so this shows where
/// an answer ends. An id is hex, so it can't start with `t`.
const END: &[u8] = b"tergi\n";

/// The next of the answers, or an error if its commit isn't there.
fn next(answers: &mut impl Iterator<Item = Option<Answer>>) -> Result<Answer> {
    answers.next().flatten().context("commit not found")
}

/// The names of the running `git diff-tree` processes that a load asks.
/// Git takes its options when it starts, so loads that look for renames
/// and loads that don't each have their own, and so does each number of
/// context lines.
#[derive(Debug, Clone)]
struct Names {
    alone: String,
    against: String,
    renames: bool,
    context: u32,
}

impl Names {
    fn new(renames: bool, context: u32) -> Names {
        let kind = if renames { "" } else { "-plain" };
        Names {
            alone: format!("diff-tree{kind} -U{context}"),
            against: format!("diff-tree-against{kind} -U{context}"),
            renames,
            context,
        }
    }
}

/// Ask git about each commit on its own, which git diffs against its
/// first parent. The answer is `None` if the commit isn't there.
async fn diff_alone(git: &Git, names: &Names, ids: &[ObjectId]) -> Result<Vec<Option<Answer>>> {
    let requests: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
    diff_tree(git, &names.alone, names, &requests).await
}

/// Ask git about each commit, diffed against the other commit in its
/// pair, which git then gives as its only parent.
///
/// Git keeps that parent for the commit for as long as it runs, even
/// for a later request that names only the commit. So these requests go
/// to a process of their own, where every request names the parent.
async fn diff_against(
    git: &Git,
    names: &Names,
    pairs: &[(ObjectId, ObjectId)],
) -> Result<Vec<Option<Answer>>> {
    let requests: Vec<String> = pairs.iter().map(|(id, b)| format!("{id} {b}")).collect();
    diff_tree(git, &names.against, names, &requests).await
}

/// Ask the running `git diff-tree --stdin` called `name` about each
/// request, starting it if needed. A request is a commit, which git
/// diffs against its first parent, or a commit and then another commit
/// to diff it against. The answer is `None` if the commit isn't there.
///
/// This uses `diff-tree` rather than `git diff`, because it keeps running
/// and answers one request after another. It reads `diff.renameLimit`
/// itself, but not `diff.renames` or the settings that pick the lines of
/// a diff, which `start_diff_tree` reads for it. Renames, copies and
/// hunks then come out as `git show` shows them.
async fn diff_tree(
    git: &Git,
    name: &str,
    names: &Names,
    requests: &[String],
) -> Result<Vec<Option<Answer>>> {
    if requests.is_empty() {
        return Ok(Vec::new());
    }
    let mut process = match git.take_process(name) {
        Some(p) => p,
        None => start_diff_tree(git, name, names).await?,
    };
    let mut input = Vec::new();
    for r in requests {
        input.extend_from_slice(r.as_bytes());
        input.push(b'\n');
        input.extend_from_slice(END);
    }
    let (stdin, stdout) = process.io();
    // There are only a few short requests. They fit in the pipe, so git
    // takes them all before we read anything.
    if stdin.write_all(&input).await.is_err() {
        return Err(process.error("stopped").await);
    }
    let mut answers = Vec::new();
    for _ in requests {
        match read_answer(stdout).await {
            Ok(a) => answers.push(a),
            Err(e) => return Err(process.error(&format!("{e:#}")).await),
        }
    }
    git.put_process(process);
    Ok(answers)
}

/// Read one answer from `git diff-tree --stdin -z`, up to the `END` line
/// after it. The answer is the fields of `FORMAT`, then a NUL. If there
/// are changed files, they follow in three forms, with NULs and newlines
/// between them: the list of `--raw -z`, each starting with `:`, the
/// counts of `--numstat -z`, each starting with a digit or `-`, and the
/// patch, which starts with `diff --git` and goes on to the `END` line.
/// No line of a patch can be that line, because each line inside a hunk
/// starts with a space, `+`, `-` or `\`, and the headers start with
/// other words.
async fn read_answer(out: &mut (impl AsyncBufRead + Unpin)) -> Result<Option<Answer>> {
    // Git prints nothing for a commit that isn't there.
    if peek(out).await? == END[0] {
        read_end(out).await?;
        return Ok(None);
    }
    let mut fields: [Vec<u8>; FIELDS] = Default::default();
    for f in &mut fields {
        *f = read_field(out).await?;
    }
    let mut raw = Vec::new();
    let mut diff = Diff::default();
    loop {
        match peek(out).await? {
            0 | b'\n' => out.consume(1),
            b'0'..=b'9' | b'-' => {
                // "<added>\t<removed>\t<path>", where a binary file has
                // `-` for its counts. For a rename or copy, the path is
                // empty, and the old and new paths follow.
                let counts = read_field(out).await?;
                let path = counts.splitn(3, |&b| b == b'\t').nth(2);
                if path.is_none_or(<[u8]>::is_empty) {
                    read_fields(out, 2).await?;
                }
                diff.binary.push(counts.starts_with(b"-"));
            }
            b'd' => loop {
                let mut line = Vec::new();
                out.read_until(b'\n', &mut line).await?;
                if line.is_empty() {
                    bail!("stopped");
                }
                if line == END {
                    break;
                }
                diff.patch.extend_from_slice(&line);
            },
            b':' => {
                let info = read_field(out).await?;
                // Renames and copies have two paths.
                let status = info.rsplit(|&b| b == b' ').next().unwrap_or_default();
                let paths = if matches!(status.first(), Some(b'R' | b'C')) {
                    2
                } else {
                    1
                };
                for piece in [info].into_iter().chain(read_fields(out, paths).await?) {
                    raw.extend_from_slice(&piece);
                    raw.push(0);
                }
            }
            b if b == END[0] => {
                read_end(out).await?;
                break;
            }
            b => bail!("unexpected byte {b:#x} after a commit"),
        }
        if !diff.patch.is_empty() {
            break;
        }
    }
    diff.changes = parse_raw(&raw)?;
    let [_id, parents, an, ae, ad, cn, ce, cd, message] = &fields;
    let person = |name: &[u8], email: &[u8], date: &[u8]| {
        let (time, offset) = parse_raw_date(date);
        Person {
            name: String::from_utf8_lossy(name).trim().to_string(),
            email: String::from_utf8_lossy(email).trim().to_string(),
            time,
            offset,
        }
    };
    Ok(Some(Answer {
        parents: parents
            .split(|&b| b == b' ')
            .filter(|p| !p.is_empty())
            .map(ObjectId::from_hex)
            .collect::<Result<_>>()?,
        author: person(an, ae, ad),
        committer: person(cn, ce, cd),
        message: String::from_utf8_lossy(message).into_owned(),
        diff,
    }))
}

async fn peek(out: &mut (impl AsyncBufRead + Unpin)) -> Result<u8> {
    let buf = out.fill_buf().await?;
    buf.first().copied().context("stopped")
}

/// Read up to the next NUL, and leave it out.
async fn read_field(out: &mut (impl AsyncBufRead + Unpin)) -> Result<Vec<u8>> {
    let mut field = Vec::new();
    out.read_until(0, &mut field).await?;
    if field.pop() != Some(0) {
        bail!("stopped");
    }
    Ok(field)
}

async fn read_fields(out: &mut (impl AsyncBufRead + Unpin), n: usize) -> Result<Vec<Vec<u8>>> {
    let mut fields = Vec::with_capacity(n);
    for _ in 0..n {
        fields.push(read_field(out).await?);
    }
    Ok(fields)
}

async fn read_end(out: &mut (impl AsyncBufRead + Unpin)) -> Result<()> {
    let mut line = Vec::new();
    out.read_until(b'\n', &mut line).await?;
    if line != END {
        bail!("expected the end of an answer, got {:?}", line.as_bstr());
    }
    Ok(())
}

/// Start `git diff-tree --stdin` with the settings that `git show` would
/// use (`diff::Settings`), or without renames for `load_plain`.
async fn start_diff_tree(git: &Git, name: &str, names: &Names) -> Result<Process> {
    let generation = git.process_generation();
    let settings = Settings::load(git).await?;
    let mut args: Vec<String> = [
        "diff-tree",
        "--stdin",
        "-r",
        "-z",
        // A root commit is diffed against the empty tree. Without
        // `--always`, a commit with no changes would print nothing.
        "--root",
        "--always",
        "--no-abbrev",
        "--ignore-submodules=none",
        // We sort the files ourselves.
        "-O/dev/null",
        "--date=raw",
        FORMAT,
        "--raw",
        "--numstat",
        "-p",
        "--full-index",
    ]
    .into_iter()
    .chain(PLUMBING.iter().copied())
    .map(String::from)
    .collect();
    args.push(format!("-U{}", names.context));
    if !names.renames {
        args.push("--no-renames".into());
    }
    args.extend(settings.args(names.renames));
    git.start_process(name.to_string(), &args, generation)
}

/// One side of a changed file in `git diff --raw`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Side {
    path: BString,
    mode: String,
    id: ObjectId,
}

/// A changed file in `git diff --raw`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Change {
    status: FileStatus,
    similarity: Option<u8>,
    old: Option<Side>,
    new: Option<Side>,
}

/// Read the output of `git diff --raw -z`. Each file is a line such as
/// `:100644 100644 <old id> <new id> M` followed by its path. Renames and
/// copies have a score after their letter, and two paths.
fn parse_raw(out: &[u8]) -> Result<Vec<Change>> {
    let mut fields = out.split(|&b| b == 0);
    let mut changes = Vec::new();
    while let Some(info) = fields.next() {
        if info.is_empty() {
            continue;
        }
        let bad = || format!("can't read git's file list at {:?}", info.as_bstr());
        let info = info.strip_prefix(b":").with_context(bad)?;
        let parts: Vec<&[u8]> = info.split(|&b| b == b' ').collect();
        let [old_mode, new_mode, old_id, new_id, status] = parts[..] else {
            bail!(bad());
        };
        let (letter, score) = status.split_first().with_context(bad)?;
        let status = match letter {
            b'A' => FileStatus::Added,
            b'D' => FileStatus::Deleted,
            b'M' => FileStatus::Modified,
            b'T' => FileStatus::TypeChange,
            b'R' => FileStatus::Renamed,
            b'C' => FileStatus::Copied,
            _ => bail!(bad()),
        };
        let similarity = score.to_str().ok().and_then(|s| s.parse().ok());
        let mut path = || fields.next().map(BString::from).with_context(bad);
        let old_path = path()?;
        let new_path = match status {
            FileStatus::Renamed | FileStatus::Copied => path()?,
            _ => old_path.clone(),
        };
        let side = |path: BString, mode: &[u8], id: &[u8]| -> Result<Option<Side>> {
            if mode.iter().all(|&b| b == b'0') {
                return Ok(None);
            }
            Ok(Some(Side {
                path,
                mode: String::from_utf8_lossy(mode).into_owned(),
                id: ObjectId::from_hex(id)?,
            }))
        };
        changes.push(Change {
            status,
            similarity,
            old: side(old_path, old_mode, old_id)?,
            new: side(new_path, new_mode, new_id)?,
        });
    }
    Ok(changes)
}

/// Whether a commit whose parents are `base`, `index` and `untracked` is
/// a stash made with `--include-untracked`.
///
/// Such a stash has three parents: the commit it was made on, a commit
/// with the staged changes on top of that, and a root commit with the
/// untracked files. Git always gives the last one a message that starts
/// with "untracked files on ". We check all of that, so an ordinary merge
/// with three parents isn't mistaken for a stash.
fn is_stash(base: ObjectId, index: &Answer, untracked: &Answer) -> bool {
    index.parents == [base]
        && untracked.parents.is_empty()
        && untracked.message.starts_with("untracked files on ")
}

/// Read these blobs from the running `git cat-file --batch`, starting it
/// if needed.
async fn read_blobs(git: &Git, ids: &[ObjectId]) -> Result<HashMap<ObjectId, Vec<u8>>> {
    let mut input = Vec::new();
    let mut wanted = std::collections::HashSet::new();
    for id in ids {
        if wanted.insert(id) {
            input.extend_from_slice(format!("{id}\n").as_bytes());
        }
    }
    if wanted.is_empty() {
        return Ok(HashMap::new());
    }
    let mut process = match git.take_process("cat-file") {
        Some(p) => p,
        None => git.start_process(
            "cat-file".to_string(),
            &["cat-file", "--batch"],
            git.process_generation(),
        )?,
    };
    let (stdin, stdout) = process.io();
    // Git starts answering before it has read every id. Writing them all
    // first could fill both pipes, and then we and git would wait for
    // each other forever.
    let write = stdin.write_all(&input);
    let read = async {
        let mut blobs = HashMap::new();
        for _ in 0..wanted.len() {
            let (id, data) = read_object(stdout).await?;
            blobs.insert(id, data);
        }
        anyhow::Ok(blobs)
    };
    match tokio::join!(write, read) {
        (Ok(()), Ok(blobs)) => {
            git.put_process(process);
            Ok(blobs)
        }
        (_, Err(e)) => Err(process.error(&format!("{e:#}")).await),
        (Err(_), Ok(_)) => Err(process.error("stopped").await),
    }
}

/// Read one object from `git cat-file --batch`: a line with its id, type
/// and size, then that many bytes and a newline.
async fn read_object(out: &mut (impl AsyncBufRead + Unpin)) -> Result<(ObjectId, Vec<u8>)> {
    let mut line = Vec::new();
    out.read_until(b'\n', &mut line).await?;
    if line.pop() != Some(b'\n') {
        bail!("stopped");
    }
    let parts: Vec<&[u8]> = line.split(|&b| b == b' ').collect();
    // A missing object gives "<id> missing" instead.
    let [id, _kind, size] = parts[..] else {
        bail!("{}", line.as_bstr());
    };
    let size: usize = size
        .to_str()
        .ok()
        .and_then(|s| s.parse().ok())
        .with_context(|| format!("{}", line.as_bstr()))?;
    let mut data = vec![0; size + 1];
    out.read_exact(&mut data).await?;
    if data.pop() != Some(b'\n') {
        bail!("no newline after object {}", id.as_bstr());
    }
    Ok((ObjectId::from_hex(id)?, data))
}

/// Turn a diff from `read_answer` into `FileDiff`s, in git's order. The
/// files, with their ids and modes, come from `--raw`, whether each one
/// is binary from `--numstat`, and their hunks from the patch. The files
/// of a stash's untracked commit are `untracked`.
fn files_of(diff: Diff, untracked: bool, line_limit: usize) -> Result<Vec<FileDiff>> {
    let Diff {
        changes,
        binary,
        patch,
    } = diff;
    if binary.len() != changes.len() {
        bail!(
            "git listed {} changed files but counted {}",
            changes.len(),
            binary.len()
        );
    }
    let key = |old: Option<&Side>, new: Option<&Side>| {
        (old.map(|s| s.path.clone()), new.map(|s| s.path.clone()))
    };
    let mut pieces: HashMap<_, FileDiff> = parse_unified(&patch, line_limit)
        .into_iter()
        .map(|f| ((f.old_path.clone(), f.new_path.clone()), f))
        .collect();
    let mut files = Vec::with_capacity(changes.len());
    for (c, binary) in changes.into_iter().zip(binary) {
        let (old, new) = (c.old.as_ref(), c.new.as_ref());
        let status = if untracked {
            FileStatus::Untracked
        } else {
            c.status
        };
        let mut f = FileDiff::new(
            status,
            old.map(|s| s.path.clone()),
            new.map(|s| s.path.clone()),
        );
        f.similarity = c.similarity;
        f.old_id = old.map(|s| s.id);
        f.new_id = new.map(|s| s.id);
        f.old_mode = old.map(|s| s.mode.clone());
        f.new_mode = new.map(|s| s.mode.clone());
        // Git's patch shows a type change as the old file's deletion and
        // then the new one's creation, which we join into one hunk.
        let found = match pieces.remove(&key(old, new)) {
            Some(p) => vec![p],
            None => [key(old, None), key(None, new)]
                .iter()
                .filter_map(|k| pieces.remove(k))
                .collect(),
        };
        f.binary = binary || found.iter().any(|p| p.binary);
        f.too_large = found.iter().any(|p| p.too_large);
        if !f.binary && !f.too_large {
            f.hunks = match <[FileDiff; 2]>::try_from(found) {
                Ok([gone, made]) => join(gone.hunks, made.hunks),
                Err(found) => found.into_iter().flat_map(|p| p.hunks).collect(),
            };
        }
        files.push(f);
    }
    Ok(files)
}

/// The hunks of a type change's deletion and creation, as one hunk that
/// replaces every old line with every new one. A whole file's deletion,
/// or creation, is one hunk, or none if the file is empty.
fn join(mut gone: Vec<Hunk>, mut made: Vec<Hunk>) -> Vec<Hunk> {
    match (&mut gone[..], &mut made[..]) {
        ([g], [m]) => {
            g.lines.append(&mut m.lines);
            g.new_start = m.new_start;
            g.new_len = m.new_len;
            g.section.clear();
            super::align::realign(g);
        }
        _ => gone.append(&mut made),
    }
    gone
}
