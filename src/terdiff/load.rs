//! Reading the two sides of a comparison and diffing them, the way
//! `commit::load` diffs a commit's blobs.

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context as _, Result};
use bstr::BString;
use sha2::{Digest as _, Sha256};

use super::diff::diff_contents;
use super::{Paths, Side};
use crate::git::ObjectId;
use crate::git::commit::{CommitDetail, Person};
use crate::git::diff::{FileDiff, FileStatus, FileTexts};

/// Compare the two sides of `paths`, with `context` lines around each
/// change, and mark the files whose diffs have more than `line_limit`
/// lines too large to show.
///
/// The pane loads a comparison as it loads a commit, so this gives a
/// `CommitDetail`, which only has files and texts: no commit was
/// involved, so its id is the null id, and its message and people are
/// empty. Only the files that differ are in it, sorted by path, as in a
/// commit. Two files are one file in it, with the names of the sides as
/// its paths. Two folders give the files in either of them, by their
/// paths inside the folders.
pub fn load(paths: &Paths, context: u32, line_limit: usize) -> Result<CommitDetail> {
    let mut files = Vec::new();
    let mut texts = Vec::new();
    let mut add = |pair: Option<(FileDiff, FileTexts)>| {
        if let Some((f, t)) = pair {
            files.push(Arc::new(f));
            texts.push(t);
        }
    };
    match (&paths.old, &paths.new) {
        (Side::Folder(old), Side::Folder(new)) => {
            let (old_files, new_files) = (list(old)?, list(new)?);
            let all: BTreeSet<&BString> = old_files.keys().chain(new_files.keys()).collect();
            for path in all {
                let read = |root: &Path, files: &BTreeMap<BString, Entry>| {
                    files
                        .get(path)
                        .map(|e| e.read(&root.join(crate::util::fs_path(path))))
                        .transpose()
                };
                let (o, n) = (read(old, &old_files)?, read(new, &new_files)?);
                add(compare(
                    o.as_ref(),
                    n.as_ref(),
                    path,
                    path,
                    context,
                    line_limit,
                ));
            }
        }
        (old, new) => {
            let (o, n) = (contents(old)?, contents(new)?);
            add(compare(
                o.as_ref(),
                n.as_ref(),
                &paths.old_name,
                &paths.new_name,
                context,
                line_limit,
            ));
        }
    }
    let nobody = Person {
        name: String::new(),
        email: String::new(),
        time: 0,
        offset: 0,
    };
    Ok(CommitDetail {
        id: ObjectId::null(),
        parents: Vec::new(),
        message: String::new(),
        author: nobody.clone(),
        committer: nobody,
        files,
        texts,
        base: None,
    })
}

/// What one side of a file holds.
struct Contents {
    bytes: Arc<[u8]>,
    /// The mode as git would give it.
    mode: &'static str,
}

impl Contents {
    /// An id for the contents, which tells whether two sides hold the
    /// same. It's the id that git gives a blob in a SHA-256 repository.
    fn id(&self) -> ObjectId {
        let mut hash = Sha256::new();
        hash.update(format!("blob {}\0", self.bytes.len()));
        hash.update(&self.bytes);
        ObjectId::from_bytes_or_panic(&hash.finalize())
    }
}

/// The mode that git would give a file with these permissions.
fn mode_of(meta: &std::fs::Metadata) -> &'static str {
    if meta.permissions().mode() & 0o111 != 0 {
        "100755"
    } else {
        "100644"
    }
}

/// What a side that isn't a folder holds, or `None` if it has no file.
fn contents(side: &Side) -> Result<Option<Contents>> {
    match side {
        Side::Nothing | Side::Folder(_) => Ok(None),
        Side::Read(bytes) => Ok(Some(Contents {
            bytes: bytes.clone(),
            mode: "100644",
        })),
        Side::File(path) => match Entry::File.read(path) {
            // The file was deleted after terdiff started. It shows up as
            // a deleted or an added file until it's back.
            Err(e) if not_found(&e) => Ok(None),
            r => r.map(Some),
        },
    }
}

fn not_found(e: &anyhow::Error) -> bool {
    e.downcast_ref::<std::io::Error>()
        .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

/// A file in a folder that is compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Entry {
    /// A file, or a symbolic link to one, whose contents are compared.
    File,
    /// A symbolic link to something other than a file, or to nothing,
    /// which is compared by what it points to, as git stores it.
    Link,
}

impl Entry {
    fn read(self, path: &Path) -> Result<Contents> {
        let context = || format!("could not read {}", path.display());
        Ok(match self {
            Entry::File => {
                let meta = std::fs::metadata(path).with_context(context)?;
                let bytes = std::fs::read(path).with_context(context)?;
                Contents {
                    bytes: bytes.into(),
                    mode: mode_of(&meta),
                }
            }
            Entry::Link => {
                let target = std::fs::read_link(path).with_context(context)?;
                Contents {
                    bytes: target.as_os_str().as_bytes().into(),
                    mode: "120000",
                }
            }
        })
    }
}

/// The files in the folder `root` and the folders inside it, by their
/// paths from `root`, with `/` between their parts.
///
/// Symbolic links to files count as the files, since `git difftool
/// --dir-diff` puts links to the working tree's files in its folders.
/// Links to folders aren't followed, so that a link can't lead around in
/// a circle. Folders named `.git` are left out, since they hold a
/// repository rather than its files, and so are pipes, sockets and
/// devices, which can't be compared.
fn list(root: &Path) -> Result<BTreeMap<BString, Entry>> {
    let mut found = BTreeMap::new();
    let mut todo: Vec<(std::path::PathBuf, BString)> =
        vec![(root.to_path_buf(), BString::default())];
    while let Some((dir, prefix)) = todo.pop() {
        let entries =
            std::fs::read_dir(&dir).with_context(|| format!("could not read {}", dir.display()))?;
        for entry in entries {
            let entry = entry.with_context(|| format!("could not read {}", dir.display()))?;
            let name = entry.file_name();
            if name == ".git" {
                continue;
            }
            let mut rel = prefix.clone();
            if !rel.is_empty() {
                rel.push(b'/');
            }
            rel.extend_from_slice(name.as_bytes());
            let path = entry.path();
            let kind = entry
                .file_type()
                .with_context(|| format!("could not read {}", path.display()))?;
            if kind.is_dir() {
                todo.push((path, rel));
            } else if kind.is_file() {
                found.insert(rel, Entry::File);
            } else if kind.is_symlink() {
                let to_file = std::fs::metadata(&path).is_ok_and(|m| m.is_file());
                found.insert(rel, if to_file { Entry::File } else { Entry::Link });
            }
        }
    }
    Ok(found)
}

/// The diff of one file, with its texts, or `None` if its sides are the
/// same. A side is `None` where there's no file.
fn compare(
    old: Option<&Contents>,
    new: Option<&Contents>,
    old_path: &BString,
    new_path: &BString,
    context: u32,
    line_limit: usize,
) -> Option<(FileDiff, FileTexts)> {
    let status = match (old, new) {
        (None, None) => return None,
        (Some(o), Some(n)) if o.bytes == n.bytes && o.mode == n.mode => return None,
        (None, Some(_)) => FileStatus::Added,
        (Some(_), None) => FileStatus::Deleted,
        (Some(_), Some(_)) => FileStatus::Modified,
    };
    let mut f = FileDiff::new(
        status,
        old.map(|_| old_path.clone()),
        new.map(|_| new_path.clone()),
    );
    f.old_id = old.map(Contents::id);
    f.new_id = new.map(Contents::id);
    f.old_mode = old.map(|c| c.mode.to_owned());
    f.new_mode = new.map(|c| c.mode.to_owned());
    let texts = diff_contents(
        &mut f,
        old.map(|c| &c.bytes[..]),
        new.map(|c| &c.bytes[..]),
        context,
        line_limit,
    );
    Some((f, texts))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::diff::{DEFAULT_LINE_LIMIT, LineKind};

    fn paths(old: &Path, new: &Path) -> Paths {
        Paths::new(old, new, &[], || panic!("read standard input")).expect("paths")
    }

    fn load_all(p: &Paths) -> CommitDetail {
        load(p, 3, DEFAULT_LINE_LIMIT).expect("load")
    }

    /// Each file as its status letter and path.
    fn summary(c: &CommitDetail) -> Vec<String> {
        c.files
            .iter()
            .map(|f| format!("{} {}", f.status.letter(), f.display_path()))
            .collect()
    }

    fn write(path: &Path, text: &str) {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).expect("mkdir");
        }
        std::fs::write(path, text).expect("write");
    }

    #[test]
    fn two_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (a, b) = (dir.path().join("a.rs"), dir.path().join("b.rs"));
        write(&a, "one\ntwo\nthree\n");
        write(&b, "one\n2\nthree\n");
        let c = load_all(&paths(&a, &b));
        let (o, n) = (a.display(), b.display());
        assert_eq!(summary(&c), [format!("M {o} → {n}")]);
        let f = &c.files[0];
        let kinds: Vec<LineKind> = f.hunks[0].lines.iter().map(|l| l.kind).collect();
        use LineKind::{Add, Context, Del};
        assert_eq!(kinds, [Context, Del, Add, Context]);
        assert_eq!(c.texts[0].old.as_deref(), Some("one\ntwo\nthree\n"));
        assert_eq!(c.texts[0].new.as_deref(), Some("one\n2\nthree\n"));
        assert_eq!(c.id, ObjectId::null());

        // Labels name the file, so that its language comes from them.
        let labels = ["x/lib.rs".into(), "x/lib.rs".into()];
        let p = Paths::new(&a, &b, &labels, || panic!("stdin")).expect("paths");
        assert_eq!(summary(&load_all(&p)), ["M x/lib.rs"]);

        // The same file twice has no differences.
        assert!(load_all(&paths(&a, &a)).files.is_empty());
    }

    #[test]
    fn a_file_against_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let a = dir.path().join("a");
        write(&a, "text\n");
        let null = Path::new("/dev/null");
        let c = load_all(&paths(null, &a));
        assert_eq!(summary(&c), [format!("A {}", a.display())]);
        assert_eq!(c.texts[0].old, None);
        let c = load_all(&paths(&a, null));
        assert_eq!(summary(&c), [format!("D {}", a.display())]);

        // A file that goes away while terdiff shows it has no side.
        let b = dir.path().join("b");
        write(&b, "other\n");
        let p = paths(&a, &b);
        std::fs::remove_file(&b).expect("remove");
        assert_eq!(summary(&load_all(&p)), [format!("D {}", a.display())]);
    }

    #[test]
    fn two_folders() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (old, new) = (dir.path().join("old"), dir.path().join("new"));
        write(&old.join("same.txt"), "same\n");
        write(&new.join("same.txt"), "same\n");
        write(&old.join("src/changed.rs"), "fn a() {}\n");
        write(&new.join("src/changed.rs"), "fn b() {}\n");
        write(&old.join("gone.txt"), "gone\n");
        write(&new.join("deep/er/added.txt"), "added\n");
        // A repository's own folder isn't compared.
        write(&old.join(".git/HEAD"), "ref: refs/heads/main\n");
        write(&new.join(".git/HEAD"), "ref: refs/heads/other\n");
        let c = load_all(&paths(&old, &new));
        assert_eq!(
            summary(&c),
            ["A deep/er/added.txt", "D gone.txt", "M src/changed.rs"]
        );
        assert_eq!(c.texts[2].new.as_deref(), Some("fn b() {}\n"));
    }

    #[test]
    fn modes_links_and_binary_files() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().expect("tempdir");
        let (old, new) = (dir.path().join("old"), dir.path().join("new"));
        write(&old.join("run.sh"), "echo hi\n");
        write(&new.join("run.sh"), "echo hi\n");
        let exec = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(new.join("run.sh"), exec).expect("chmod");
        // A link to a file is the file, as `git difftool --dir-diff`
        // makes them.
        write(&dir.path().join("work/linked.txt"), "new text\n");
        write(&old.join("linked.txt"), "old text\n");
        symlink(dir.path().join("work/linked.txt"), new.join("linked.txt")).expect("symlink");
        // A link to nothing, or to a folder, is what it points to.
        symlink("nowhere", old.join("dangling")).expect("symlink");
        symlink("elsewhere", new.join("dangling")).expect("symlink");
        symlink(dir.path(), new.join("up")).expect("symlink");
        std::fs::write(old.join("data.bin"), b"a\0b").expect("write");
        std::fs::write(new.join("data.bin"), b"a\0c").expect("write");
        let c = load_all(&paths(&old, &new));
        assert_eq!(
            summary(&c),
            [
                "M dangling",
                "M data.bin",
                "M linked.txt",
                "M run.sh",
                "A up"
            ]
        );
        let file = |p: &str| {
            let i = c.files.iter().position(|f| f.path() == p).expect("file");
            (&c.files[i], &c.texts[i])
        };
        let (dangling, text) = file("dangling");
        assert_eq!(dangling.new_mode.as_deref(), Some("120000"));
        assert_eq!(text.new.as_deref(), Some("elsewhere"));
        let (data, _) = file("data.bin");
        assert!(data.binary && !data.same_contents());
        assert_ne!(data.old_id, data.new_id);
        let (run, _) = file("run.sh");
        assert!(run.same_contents() && run.hunks.is_empty());
        assert_eq!(
            (run.old_mode.as_deref(), run.new_mode.as_deref()),
            (Some("100644"), Some("100755"))
        );
        assert_eq!(file("up").0.new_mode.as_deref(), Some("120000"));
    }

    #[test]
    fn large_diffs_and_what_was_read_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let a = dir.path().join("a");
        write(&a, &"line\n".repeat(30));
        let p = Paths::new(Path::new("-"), &a, &[], || Ok(Vec::new())).expect("paths");
        let c = load(&p, 3, 20).expect("load");
        assert!(c.files[0].too_large && c.files[0].hunks.is_empty());
        let c = load(&p, 3, usize::MAX).expect("load");
        assert_eq!(c.files[0].line_count(), 30);
        // Empty standard input is an empty file, not no file.
        assert_eq!(summary(&c), [format!("M standard input → {}", a.display())]);
    }
}
