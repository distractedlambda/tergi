//! Property tests for odd file names, run against the real git.
//!
//! Each case makes a scratch repository with a few files whose names hold
//! spaces, quotes, backslashes, tabs, newlines, ` b/`, `->`, a leading `-`,
//! trailing spaces, non-ASCII text and bytes that aren't UTF-8. Each file
//! gets random versions in
//! HEAD, the index and the working tree. A version can be text, binary or a
//! symlink, and text can be executable. So the files get added, edited,
//! deleted, change their mode and change their type.
//!
//! Then the test checks what tergi reads against what git reports in its
//! `-z` formats, which never quote names:
//!
//! - the paths in `Workdir`'s status and diff lists, with their modes,
//! - the full texts kept for syntax highlighting,
//! - staging or unstaging one line, or all lines, of each file,
//! - the paths, modes and ids that `commit::load` gives for a commit.

use crate::common;

use std::collections::{BTreeMap, HashSet};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;

use bstr::{BStr, BString, ByteSlice as _};
use common::Scratch;
use common::settings::{Settings, settings};
use proptest::prelude::*;
use proptest::test_runner::TestCaseError;
use tergi::git::ObjectId;
use tergi::git::commit;
use tergi::git::diff::FileTexts;
use tergi::git::diff::{FileDiff, FileStatus};
use tergi::git::ops::{ApplyMode, apply_lines};
use tergi::git::patch::build_patch;
use tergi::git::workdir::Workdir;
use tergi::util::fs_path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Content {
    Text {
        text: String,
        exec: bool,
    },
    Binary(Vec<u8>),
    /// A symlink to the given target.
    Link(BString),
}

impl Content {
    /// What git stores for this content.
    fn bytes(&self) -> &[u8] {
        match self {
            Content::Text { text, .. } => text.as_bytes(),
            Content::Binary(data) => data,
            Content::Link(target) => target,
        }
    }

    fn mode(&self) -> &'static str {
        match self {
            Content::Text { exec: true, .. } => "100755",
            Content::Text { exec: false, .. } | Content::Binary(_) => "100644",
            Content::Link(_) => "120000",
        }
    }
}

/// How one version of a file comes from the version below it.
#[derive(Debug, Clone)]
enum Layer {
    Same,
    Set(Option<Content>),
}

impl Layer {
    fn apply(&self, below: &Option<Content>) -> Option<Content> {
        match self {
            Layer::Same => below.clone(),
            Layer::Set(c) => c.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Versions {
    pub head: Option<Content>,
    pub index: Option<Content>,
    pub work: Option<Content>,
}

#[derive(Debug, Clone)]
struct Case {
    names: Vec<BString>,
    files: Vec<Versions>,
    context: u32,
    /// Stage the unstaged and untracked files, or unstage the staged ones.
    stage: bool,
    /// For each file, whether to apply all of its lines or only the first
    /// changed line. Repeated as needed.
    whole: Vec<bool>,
    settings: Settings,
}

/// One component of a path, which can't contain a slash. Git and Unix
/// store names as bytes, so some pieces aren't UTF-8: "caf\xe9" is "café"
/// in Latin-1, and the others are bytes that can't start a character.
/// File systems such as APFS reject those names, so there we leave them
/// out.
fn component() -> impl Strategy<Value = BString> {
    let pieces: Vec<&[u8]> = vec![
        &b"a"[..],
        b"b",
        b"x",
        b" ",
        b"  ",
        b"\"",
        b"\\",
        b"\t",
        b"\n",
        b"\r",
        b" b",
        b"->",
        b"-",
        "é".as_bytes(),
        "日本".as_bytes(),
        b":",
        b"1:",
        b"*",
        b"?",
        b"[a]",
        b"#",
        b"'",
        b"~",
        b"caf\xe9",
        b"\xff",
        b"\x80",
    ];
    let pieces = pieces
        .into_iter()
        .filter(|p| p.is_utf8() || common::non_utf8_file_names())
        .collect::<Vec<_>>();
    prop::collection::vec(prop::sample::select(pieces), 1..4)
        .prop_map(|pieces| BString::from(pieces.concat()))
        .prop_filter("reserved name", |c| {
            !matches!(c.as_slice(), b"." | b".." | b".git")
        })
}

fn name() -> impl Strategy<Value = BString> {
    prop::collection::vec(component(), 1..3).prop_map(|cs| cs.join(&b'/').into())
}

/// Keep only the files whose names can all exist at once: no repeats, and
/// no name that is a folder of another.
fn usable(files: Vec<(BString, Versions)>) -> Vec<(BString, Versions)> {
    let clash = |a: &[u8], b: &[u8]| a == b || b.starts_with(&[a, b"/"].concat());
    let mut out: Vec<(BString, Versions)> = Vec::new();
    for (n, v) in files {
        if n != "keep.txt" && !out.iter().any(|(o, _)| clash(o, &n) || clash(&n, o)) {
            out.push((n, v));
        }
    }
    out
}

fn content() -> impl Strategy<Value = Content> {
    let line = prop::sample::select(vec!["a", "b", "c", ""]);
    prop_oneof![
        6 => (
            prop::collection::vec(line, 0..6),
            prop::bool::weighted(0.8),
            prop::bool::weighted(0.2),
        )
            .prop_map(|(lines, eol, exec)| {
                let mut text = lines.join("\n");
                if eol && !lines.is_empty() {
                    text.push('\n');
                }
                Content::Text { text, exec }
            }),
        1 => prop::collection::vec(any::<u8>(), 0..8).prop_map(|mut data| {
            data.insert(0, 0);
            Content::Binary(data)
        }),
        // Targets that exist, one that doesn't, and other odd names.
        2 => prop_oneof![
            Just(BString::from("keep.txt")),
            Just(BString::from("nowhere")),
            name(),
        ]
        .prop_map(Content::Link),
    ]
}

fn layer() -> impl Strategy<Value = Layer> {
    prop_oneof![
        2 => Just(Layer::Same),
        1 => Just(Layer::Set(None)),
        4 => content().prop_map(|c| Layer::Set(Some(c))),
    ]
}

/// A few files with odd names, each with its versions.
pub(crate) fn files() -> impl Strategy<Value = (Vec<BString>, Vec<Versions>)> {
    let versions = (prop::option::weighted(0.7, content()), layer(), layer()).prop_map(
        |(head, index, work)| {
            let index = index.apply(&head);
            let work = work.apply(&index);
            Versions { head, index, work }
        },
    );
    prop::collection::vec((name(), versions), 1..6).prop_map(|f| usable(f).into_iter().unzip())
}

fn case() -> impl Strategy<Value = Case> {
    (
        files(),
        0u32..4,
        any::<bool>(),
        prop::collection::vec(any::<bool>(), 1..6),
        settings(),
    )
        .prop_map(|((names, files), context, stage, whole, settings)| Case {
            names,
            files,
            context,
            stage,
            whole,
            settings,
        })
}

/// A path in the working tree.
pub(crate) fn file(s: &Scratch, rel: &[u8]) -> std::path::PathBuf {
    s.path().join(fs_path(rel))
}

/// Put `content` at `rel` in the working tree, or remove what is there.
fn put(s: &Scratch, rel: &[u8], content: Option<&Content>) {
    let path = file(s, rel);
    if std::fs::symlink_metadata(&path).is_ok() {
        std::fs::remove_file(&path).expect("remove");
    }
    let Some(content) = content else { return };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("mkdir");
    }
    match content {
        Content::Link(target) => {
            std::os::unix::fs::symlink(fs_path(target), &path).expect("symlink");
        }
        _ => {
            std::fs::write(&path, content.bytes()).expect("write");
            let mode = if content.mode() == "100755" {
                0o755
            } else {
                0o644
            };
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("chmod");
        }
    }
}

pub(crate) fn git(s: &Scratch, args: &[&str]) -> Vec<u8> {
    git_in(s.path(), args, None)
}

fn git_in(dir: &Path, args: &[&str], stdin: Option<&[u8]>) -> Vec<u8> {
    let mut child = Command::new("git")
        .current_dir(dir)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run git");
    let mut input = child.stdin.take().expect("stdin");
    input.write_all(stdin.unwrap_or_default()).expect("write");
    drop(input);
    let out = child.wait_with_output().expect("wait for git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

/// The fields of a `-z` listing. They are bytes, because paths needn't be
/// UTF-8.
fn fields(out: &[u8]) -> Vec<BString> {
    let mut v: Vec<BString> = out.split(|&b| b == 0).map(BString::from).collect();
    if v.last().is_some_and(|f| f.is_empty()) {
        v.pop();
    }
    v
}

/// One side of a changed file: its path, mode and blob id. The id is
/// `None` for the working tree side, where git has no blob yet.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Side {
    path: BString,
    mode: String,
    id: Option<String>,
}

/// A changed file the way we expect tergi to list it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Change {
    status: char,
    old: Option<Side>,
    new: Option<Side>,
}

/// Parse the output of `git diff --raw -z --no-abbrev`.
///
/// If `split_types` is true, a file that changed type becomes a deleted
/// file and an added file, the way `git diff -p` shows it.
fn raw(out: &[u8], split_types: bool) -> Vec<Change> {
    let f = fields(out);
    let zero = |id: &str| (!id.bytes().all(|b| b == b'0')).then(|| id.to_string());
    let mut changes = Vec::new();
    let mut f = f.into_iter();
    while let Some(meta) = f.next() {
        let meta = meta.to_str().expect("ASCII");
        let parts: Vec<&str> = meta.trim_start_matches(':').split(' ').collect();
        let [old_mode, new_mode, old_id, new_id, status] = parts[..] else {
            panic!("odd raw line: {meta}")
        };
        // A rename or copy has a score after its letter, and both paths.
        let status = &status[..1];
        let old_path = f.next().expect("a path");
        let new_path = match status {
            "R" | "C" => f.next().expect("a second path"),
            _ => old_path.clone(),
        };
        let side = |path: &BString, mode: &str, id: &str| Side {
            path: path.clone(),
            mode: mode.to_string(),
            id: zero(id),
        };
        let old = side(&old_path, old_mode, old_id);
        let new = side(&new_path, new_mode, new_id);
        match status {
            "A" => changes.push(Change {
                status: 'A',
                old: None,
                new: Some(new),
            }),
            "D" => changes.push(Change {
                status: 'D',
                old: Some(old),
                new: None,
            }),
            "T" if split_types => {
                changes.push(Change {
                    status: 'D',
                    old: Some(old),
                    new: None,
                });
                changes.push(Change {
                    status: 'A',
                    old: None,
                    new: Some(new),
                });
            }
            "M" | "T" | "R" | "C" => changes.push(Change {
                status: status.chars().next().unwrap_or('?'),
                old: Some(old),
                new: Some(new),
            }),
            _ => panic!("unexpected status in {meta}"),
        }
    }
    changes
}

/// What tergi says about a file, in the same form as `Change`. Ids are
/// left out of working tree diffs, which only have abbreviated ones.
fn change_of(f: &FileDiff, with_ids: bool) -> Change {
    let id = |id: Option<ObjectId>| id.filter(|_| with_ids).map(|i| i.to_string());
    let side = |path: &Option<BString>, mode: &Option<String>, i| {
        path.as_ref().map(|p| Side {
            path: p.clone(),
            mode: mode.clone().unwrap_or_default(),
            id: id(i),
        })
    };
    Change {
        status: f.status.letter(),
        old: side(&f.old_path, &f.old_mode, f.old_id),
        new: side(&f.new_path, &f.new_mode, f.new_id),
    }
}

/// `git diff -p` gives no modes for a file that it renamed or copied
/// without changing its contents or its mode, so tergi has none either.
fn unknown_modes(mut c: Change) -> Change {
    if let (Some(old), Some(new)) = (&mut c.old, &mut c.new)
        && matches!(c.status, 'R' | 'C')
        && (&old.mode, &old.id) == (&new.mode, &new.id)
    {
        old.mode.clear();
        new.mode.clear();
    }
    c
}

fn strip_ids(mut c: Change) -> Change {
    for side in [&mut c.old, &mut c.new].into_iter().flatten() {
        side.id = None;
    }
    c
}

fn blob(s: &Scratch, id: &str) -> Vec<u8> {
    git(s, &["cat-file", "blob", id])
}

/// The text tergi should keep for highlighting, given what is stored.
fn text_of(data: &[u8]) -> Option<String> {
    (!data.contains(&0)).then(|| String::from_utf8_lossy(data).into_owned())
}

/// What git would store for a file in the working tree.
pub(crate) fn disk(s: &Scratch, rel: &[u8]) -> Vec<u8> {
    let path = file(s, rel);
    let meta = std::fs::symlink_metadata(&path).expect("stat");
    if meta.is_symlink() {
        std::fs::read_link(&path)
            .expect("readlink")
            .into_os_string()
            .into_encoded_bytes()
    } else {
        std::fs::read(&path).expect("read")
    }
}

fn texts_eq(got: &FileTexts) -> (Option<String>, Option<String>) {
    (
        got.old.as_deref().map(str::to_string),
        got.new.as_deref().map(str::to_string),
    )
}

/// Check one of `Workdir`'s lists, with its texts, against what git says.
/// `old` and `new` read what is stored on each side of a change.
fn check_list(
    what: &str,
    files: &[Arc<FileDiff>],
    texts: &[FileTexts],
    want: Vec<Change>,
    old: &dyn Fn(&Side) -> Vec<u8>,
    new: &dyn Fn(&Side) -> Vec<u8>,
) -> Result<(), TestCaseError> {
    let mut got: Vec<(Change, &FileDiff, &FileTexts)> = files
        .iter()
        .zip(texts)
        .map(|(f, t)| (change_of(f, false), &**f, t))
        .collect();
    got.sort_by(|a, b| a.0.cmp(&b.0));
    let mut want: Vec<Change> = want.into_iter().map(unknown_modes).collect();
    want.sort_by_key(|c| strip_ids(c.clone()));
    let got_changes: Vec<&Change> = got.iter().map(|g| &g.0).collect();
    let want_changes: Vec<Change> = want.iter().cloned().map(strip_ids).collect();
    prop_assert_eq!(
        got_changes,
        want_changes.iter().collect::<Vec<_>>(),
        "{} files",
        what
    );
    for ((_, f, t), w) in got.iter().zip(&want) {
        let old_data = w.old.as_ref().map(old);
        let new_data = w.new.as_ref().map(new);
        let binary = [&old_data, &new_data]
            .into_iter()
            .flatten()
            .any(|d| d.contains(&0));
        prop_assert_eq!(f.binary, binary, "{} binary flag of {:?}", what, f.path());
        // A diff that only changes the mode has no lines to highlight, and
        // git doesn't give the blob ids that tergi reads the texts by.
        if !binary && f.hunks.is_empty() && !f.is_new() && !f.is_deleted() {
            continue;
        }
        let want_texts = if binary {
            (None, None)
        } else {
            (
                old_data.as_deref().and_then(text_of),
                new_data.as_deref().and_then(text_of),
            )
        };
        prop_assert_eq!(texts_eq(t), want_texts, "{} texts of {:?}", what, f.path());
    }
    Ok(())
}

/// Paths and original paths from `git status --porcelain=v1 -z`.
fn status_paths(s: &Scratch) -> Vec<(BString, Option<BString>)> {
    let f = fields(&git(
        s,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    ));
    let mut out = Vec::new();
    let mut it = f.into_iter();
    while let Some(rec) = it.next() {
        let renamed = matches!(rec[0], b'R' | b'C');
        let orig = if renamed { it.next() } else { None };
        out.push((rec[3..].into(), orig));
    }
    out.sort();
    out
}

fn check_workdir(s: &Scratch, case: &Case, wd: &Workdir) -> Result<(), TestCaseError> {
    let mut got: Vec<(BString, Option<BString>)> = wd
        .status
        .entries
        .iter()
        .map(|e| match e {
            tergi::git::status::Entry::Changed {
                path, orig_path, ..
            } => (path.clone(), orig_path.clone()),
            e => (e.path().to_owned(), None),
        })
        .collect();
    got.sort();
    prop_assert_eq!(got, status_paths(s), "status");

    // The staged diff finds renames as `diff.renames` says, and the
    // unstaged one never does.
    let diff = |cached: bool| {
        let mut args = vec!["diff", "--raw", "-z", "--no-abbrev"];
        args.push(if cached { "--cached" } else { "--no-renames" });
        raw(&git(s, &args), true)
    };
    let stored = |side: &Side| blob(s, side.id.as_deref().expect("blob id"));
    let on_disk = |side: &Side| disk(s, &side.path);

    check_list(
        "staged",
        &wd.staged,
        &wd.staged_texts,
        diff(true),
        &stored,
        &stored,
    )?;
    check_list(
        "unstaged",
        &wd.unstaged,
        &wd.unstaged_texts,
        diff(false),
        &stored,
        &on_disk,
    )?;

    // Untracked files have no mode in git yet, so the model says which
    // mode git would record.
    let mode_of = |path: &BStr| {
        let i = case.names.iter().position(|n| n == path)?;
        Some(case.files[i].work.as_ref()?.mode().to_string())
    };
    let untracked = fields(&git(s, &["ls-files", "-o", "-z", "--exclude-standard"]))
        .into_iter()
        .map(|path| Change {
            status: '?',
            old: None,
            new: Some(Side {
                mode: mode_of(path.as_bstr()).unwrap_or_default(),
                path,
                id: None,
            }),
        })
        .collect();
    check_list(
        "untracked",
        &wd.untracked,
        &wd.untracked_texts,
        untracked,
        &stored,
        &on_disk,
    )?;
    Ok(())
}

/// The entries of the index, or of a tree, by path, as (mode, id).
pub(crate) fn entries(s: &Scratch, tree: Option<&str>) -> BTreeMap<BString, (String, String)> {
    let out = match tree {
        None => git(s, &["ls-files", "-s", "-z"]),
        Some(t) => git(s, &["ls-tree", "-r", "-z", t]),
    };
    fields(&out)
        .into_iter()
        .map(|rec| {
            let (meta, path) = rec.split_once_str("\t").expect("tab");
            let parts: Vec<&str> = meta.to_str().expect("ASCII").split(' ').collect();
            let (mode, id) = match tree {
                None => (parts[0], parts[1]),
                Some(_) => (parts[0], parts[2]),
            };
            (path.into(), (mode.to_string(), id.to_string()))
        })
        .collect()
}

pub(crate) fn hash(s: &Scratch, data: &[u8]) -> String {
    let out = git_in(s.path(), &["hash-object", "--stdin"], Some(data));
    String::from_utf8_lossy(&out).trim().to_string()
}

/// Stage the unstaged and untracked files, or unstage the staged ones. Each
/// file gets either all of its lines or only its first changed line.
fn check_staging(
    rt: &tokio::runtime::Runtime,
    s: &Scratch,
    case: &Case,
    wd: &Workdir,
) -> Result<(), TestCaseError> {
    let (mode, files): (_, Vec<&Arc<FileDiff>>) = if case.stage {
        (
            ApplyMode::Stage,
            wd.unstaged.iter().chain(&wd.untracked).collect(),
        )
    } else {
        (ApplyMode::Unstage, wd.staged.iter().collect())
    };
    // A file that changed type is listed twice. Applying one half changes
    // what the other half applies to, so leave those alone.
    let mut seen = HashSet::new();
    let twice: HashSet<&BStr> = files
        .iter()
        .map(|f| f.path())
        .filter(|p| !seen.insert(*p))
        .collect();

    let before = entries(s, None);
    let head = entries(s, Some("HEAD"));
    let mut touched = BTreeMap::new();
    for (i, f) in files.iter().enumerate() {
        if twice.contains(f.path()) || f.hunks.is_empty() {
            continue;
        }
        let whole = case.whole[i % case.whole.len()];
        let first = f
            .hunks
            .iter()
            .enumerate()
            .find_map(|(hi, h)| Some((hi, h.changed_lines().next()?)));
        let total: usize = f.hunks.iter().map(|h| h.changed_lines().count()).sum();
        let selected = |h, l| whole || Some((h, l)) == first;
        // Some selections can't be applied, and `build_patch` refuses them.
        // `patch_props.rs` checks those, so skip them here.
        if build_patch(f, &selected, mode != ApplyMode::Stage).is_err() {
            continue;
        }
        let result = rt.block_on(apply_lines(&s.git, f, mode, &selected));
        prop_assert!(
            result.is_ok(),
            "{:?} of {:?} failed: {:?}",
            mode,
            f.path(),
            result
        );
        touched.insert(f.path().to_owned(), (Arc::clone(f), whole || total == 1));
    }

    let after = entries(s, None);
    for (path, (f, whole)) in &touched {
        let got = after.get(path);
        if !whole {
            prop_assert_ne!(got, before.get(path), "{:?} of a line in {:?}", mode, path);
            continue;
        }
        // A renamed or copied file goes back to what it was copied from,
        // and stays where it is now.
        let want = match mode {
            ApplyMode::Stage => f.new_path.as_ref().map(|p| {
                let mode = f.new_mode.clone().unwrap_or_default();
                (mode, hash(s, &disk(s, p)))
            }),
            _ => f.old_path.as_ref().and_then(|p| head.get(p)).cloned(),
        };
        prop_assert_eq!(got, want.as_ref(), "{:?} of all of {:?}", mode, path);
    }
    for (path, entry) in &before {
        if !touched.contains_key(path) {
            prop_assert_eq!(after.get(path), Some(entry), "{:?} is untouched", path);
        }
    }
    Ok(())
}

/// Commit the index and check what `commit::load` gives for that commit.
fn check_commit(s: &Scratch) -> Result<(), TestCaseError> {
    s.sh(&["commit", "-q", "--allow-empty", "-m", "next"]);
    let id = s.sh(&["rev-parse", "HEAD"]);
    let id = ObjectId::from_hex(id.trim().as_bytes()).expect("id");
    let detail = common::block_on(commit::load(&s.git, id, 3, usize::MAX)).expect("load");

    // Renames show up as a deleted and an added file in the listing, and
    // copies as an added file.
    let mut got = Vec::new();
    for (f, t) in detail.files.iter().zip(&detail.texts) {
        let c = change_of(f, true);
        if f.status == FileStatus::Copied {
            let added = Change {
                status: 'A',
                old: None,
                new: c.new,
            };
            got.push((added, f, t));
        } else if f.status == FileStatus::Renamed {
            got.push((
                Change {
                    status: 'D',
                    old: c.old,
                    new: None,
                },
                f,
                t,
            ));
            got.push((
                Change {
                    status: 'A',
                    old: None,
                    new: c.new,
                },
                f,
                t,
            ));
        } else {
            got.push((c, f, t));
        }
    }
    got.sort_by(|a, b| a.0.cmp(&b.0));
    let mut want = raw(
        &git(
            s,
            &[
                "diff-tree",
                "-r",
                "-z",
                "--no-renames",
                "--no-abbrev",
                "HEAD~",
                "HEAD",
            ],
        ),
        false,
    );
    want.sort();
    let got_changes: Vec<&Change> = got.iter().map(|g| &g.0).collect();
    prop_assert_eq!(got_changes, want.iter().collect::<Vec<_>>(), "commit files");

    for (_, f, t) in got {
        let data = |id: Option<ObjectId>| id.map(|i| blob(s, &i.to_string()));
        let (old, new) = (data(f.old_id), data(f.new_id));
        let binary = [&old, &new].into_iter().flatten().any(|d| d.contains(&0));
        prop_assert_eq!(f.binary, binary, "commit binary flag of {:?}", f.path());
        let want_texts = if binary {
            (None, None)
        } else {
            (
                old.as_deref().and_then(text_of),
                new.as_deref().and_then(text_of),
            )
        };
        prop_assert_eq!(texts_eq(t), want_texts, "commit texts of {:?}", f.path());
    }
    Ok(())
}

/// Make a repository with `files` in HEAD, the index and the working
/// tree. It also has a `keep.txt` that never changes, which some symlinks
/// point to.
pub(crate) fn make_repo(settings: &Settings, names: &[BString], files: &[Versions]) -> Scratch {
    let s = Scratch::with(settings);
    s.write("keep.txt", "keep\n");
    let layers: [fn(&Versions) -> Option<&Content>; 3] = [
        |v| v.head.as_ref(),
        |v| v.index.as_ref(),
        |v| v.work.as_ref(),
    ];
    for (k, layer) in layers.iter().enumerate() {
        for (name, v) in names.iter().zip(files) {
            put(&s, name, layer(v));
        }
        match k {
            0 => {
                s.commit_all("init");
            }
            1 => {
                s.sh(&["add", "-A"]);
            }
            _ => {}
        }
    }
    s
}

fn check(case: &Case) -> Result<(), TestCaseError> {
    let rt = common::runtime();
    let s = make_repo(&case.settings, &case.names, &case.files);
    let wd = rt
        .block_on(Workdir::load(&s.git, case.context, 100_000))
        .expect("load");
    check_workdir(&s, case, &wd)?;
    check_staging(rt, &s, case, &wd)?;
    check_commit(&s)
}

/// Run `cases` cases, unless `PROPTEST_CASES` asks for some other number.
/// `ProptestConfig::with_cases` would ignore the variable.
pub(crate) fn config(cases: u32) -> ProptestConfig {
    let mut config = ProptestConfig::default();
    if std::env::var_os("PROPTEST_CASES").is_none() {
        config.cases = cases;
    }
    config
}

common::split_proptest! {
    config = config(100);
    parts = [part_1 part_2 part_3 part_4];

    fn odd_file_names(case in case()) {
        check(&case)?;
    }
}
