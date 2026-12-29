//! Finding the Markdown files in a folder, for the tree, and watching
//! for new ones.
//!
//! In a git repository, git says which files there are, so that those it
//! ignores, such as the documents of packages in `node_modules`, are left
//! out. Anywhere else, terdown reads the folders itself, and leaves out
//! hidden ones, as `ls` does.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use notify::event::ModifyKind;
use notify::{EventKind, RecursiveMode, Watcher as _};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::link::{has_markdown_name, repository};
use crate::config::QUIET;
use crate::git::cli::Git;
use crate::util::{blocking, fs_path};

/// How long to collect files before passing them on, so that a large
/// folder fills the tree as it's read, without a frame for each file.
const BATCH: Duration = Duration::from_millis(50);

/// Some of what's in a folder, by paths that start from it.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Found {
    /// Markdown files.
    pub files: Vec<PathBuf>,
    /// Folders that are git repositories of their own.
    pub repos: Vec<PathBuf>,
}

/// Find the Markdown files in the folder `root` and the folders in it,
/// and pass them to `found` as they come. A folder that can't be read is
/// left out.
///
/// Links to files count, but links to folders aren't followed, since
/// they can go in circles.
pub async fn find(root: &Path, found: impl Fn(Found) + Clone + Send + 'static) {
    // The folders still to look in, and whether git knows their files.
    let mut left = vec![(PathBuf::new(), known_to_git(root).await)];
    while let Some((dir, git)) = left.pop() {
        let listed = if git {
            list_repository(root, &dir).await.ok()
        } else {
            None
        };
        // Without git, or when it fails, the files are there all the same.
        let repos = match listed {
            Some(f) => {
                let repos = f.repos.clone();
                found(f);
                repos
            }
            None => {
                let (root, found) = (root.to_path_buf(), found.clone());
                blocking(move || read_folders(&root, dir, &found)).await
            }
        };
        left.extend(repos.into_iter().map(|r| (r, true)));
    }
}

/// Whether to ask git for the files in `root`: it's in a repository, and
/// not in a folder that the repository ignores, where git would say that
/// there's nothing.
async fn known_to_git(root: &Path) -> bool {
    if repository(root).is_none() {
        return false;
    }
    let ignored = Git::new(root).read(&["check-ignore", "-q", "."]).await;
    ignored.is_err()
}

/// The Markdown files that git tracks or would add in the folder `dir` of
/// `root`, and the repositories in it, whose files it doesn't list.
async fn list_repository(root: &Path, dir: &Path) -> Result<Found> {
    let git = Git::new(root.join(dir));
    let (tracked, others) = tokio::try_join!(
        git.read(&["ls-files", "-z", "--stage"]),
        git.read(&["ls-files", "-z", "--others", "--exclude-standard"]),
    )?;
    let (root, dir) = (root.to_path_buf(), dir.to_path_buf());
    Ok(blocking(move || {
        let mut out = Found::default();
        // Tracked files may have been deleted, or left out of a sparse
        // checkout.
        let mut add = |path: &[u8]| {
            let path = dir.join(fs_path(path));
            if has_markdown_name(&path) && root.join(&path).is_file() {
                out.files.push(path);
            }
        };
        for entry in tracked.stdout.split(|&b| b == 0) {
            // `<mode> <id> <stage>\t<path>`, where the mode of a submodule
            // is 160000.
            let Some(tab) = entry.iter().position(|&b| b == b'\t') else {
                continue;
            };
            let path = &entry[tab + 1..];
            if entry.starts_with(b"160000 ") {
                out.repos.push(dir.join(fs_path(path)));
            } else {
                add(path);
            }
        }
        for path in others.stdout.split(|&b| b == 0) {
            // Another repository comes as a folder.
            match path.strip_suffix(b"/") {
                Some(repo) => out.repos.push(dir.join(fs_path(repo))),
                None => add(path),
            }
        }
        // A submodule that isn't checked out is an empty folder, in which
        // git would answer for the repository around it.
        out.repos.retain(|r| root.join(r).join(".git").exists());
        out
    })
    .await)
}

/// Read the folder `dir` of `root` and the folders in it, except for
/// hidden ones, and pass on the Markdown files. This gives the git
/// repositories found on the way, without looking into them.
fn read_folders(root: &Path, dir: PathBuf, found: &impl Fn(Found)) -> Vec<PathBuf> {
    let mut repos = Vec::new();
    let mut left = vec![dir];
    let mut batch = Found::default();
    let mut sent = Instant::now();
    while let Some(dir) = left.pop() {
        let Ok(entries) = std::fs::read_dir(root.join(&dir)) else {
            continue;
        };
        for e in entries.filter_map(Result::ok) {
            let name = e.file_name();
            if name.as_encoded_bytes().starts_with(b".") {
                continue;
            }
            let path = dir.join(name);
            let Ok(kind) = e.file_type() else {
                continue;
            };
            if kind.is_dir() {
                if e.path().join(".git").exists() {
                    batch.repos.push(path.clone());
                    repos.push(path);
                } else {
                    left.push(path);
                }
            } else if has_markdown_name(&path) && (kind.is_file() || e.path().is_file()) {
                batch.files.push(path);
            }
        }
        if sent.elapsed() >= BATCH && batch != Found::default() {
            found(std::mem::take(&mut batch));
            sent = Instant::now();
        }
    }
    found(batch);
    repos
}

/// Watch folders for changes that may bring or take away Markdown files.
/// Once such changes have settled, the future calls `changed`. The
/// folders to watch come from the channel `dirs`, as each listing finds
/// them. The future owns the watcher, and the watching goes on until the
/// future is dropped or the other end of `dirs` is.
///
/// Folders are watched one by one, without the folders in them, since
/// those may be many and hold no Markdown. But a folder made in one of
/// them is watched too, since a new file often comes in a new folder, and
/// may come a while after it.
pub fn watch(
    mut dirs: UnboundedReceiver<Vec<PathBuf>>,
    changed: impl Fn() + Send + 'static,
) -> Result<impl Future<Output = ()> + Send + 'static> {
    let (tx, mut rx) = unbounded_channel::<PathBuf>();
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        let Ok(ev) = res else { return };
        // Writing to a file doesn't change which files there are.
        if matches!(
            ev.kind,
            EventKind::Access(_) | EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Metadata(_))
        ) {
            return;
        }
        for p in ev.paths {
            let _ = tx.send(p);
        }
    })
    .context("could not start a file watcher")?;
    Ok(async move {
        let mut watched: HashSet<PathBuf> = HashSet::new();
        // What the watched folders are called, to know when one is gone.
        let mut names: HashSet<OsString> = HashSet::new();
        loop {
            let first = tokio::select! {
                Some(p) = rx.recv() => p,
                listed = dirs.recv() => {
                    let Some(listed) = listed else { return };
                    let start = watched.is_empty();
                    let new: Vec<PathBuf> =
                        listed.into_iter().filter(|d| !watched.contains(d)).collect();
                    // Adding them together saves macOS from starting over
                    // with each one. A folder that can't be watched, such
                    // as one that is gone again, is left out.
                    let mut paths = watcher.paths_mut();
                    for d in &new {
                        let _ = paths.add(d, RecursiveMode::NonRecursive);
                    }
                    let _ = paths.commit();
                    names.extend(new.iter().filter_map(|d| Some(d.file_name()?.to_owned())));
                    // A file may have come after the folder was listed and
                    // before it was watched. At the start, that would list
                    // everything twice, for very little time.
                    if !new.is_empty() && !start {
                        changed();
                    }
                    watched.extend(new);
                    continue;
                }
            };
            let mut paths = HashSet::from([first]);
            loop {
                tokio::select! {
                    more = rx.recv() => match more {
                        Some(p) => { paths.insert(p); }
                        None => return,
                    },
                    () = tokio::time::sleep(QUIET) => break,
                }
            }
            let mut counts = false;
            for p in paths {
                if p.is_dir() {
                    // It's new, or it was made again, and inotify forgets
                    // a folder once it's deleted. It has to be watched
                    // before it's listed, so that no file goes unseen.
                    let _ = watcher.watch(&p, RecursiveMode::NonRecursive);
                    names.extend(p.file_name().map(ToOwned::to_owned));
                    counts = true;
                } else {
                    counts |=
                        has_markdown_name(&p) || p.file_name().is_some_and(|n| names.contains(n));
                }
            }
            if counts {
                changed();
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    fn write(root: &Path, files: &[&str]) {
        for f in files {
            let path = root.join(f);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        }
    }

    fn git(dir: &Path, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git {args:?}");
    }

    /// Everything `find` finds, sorted.
    async fn all(root: &Path) -> (Vec<String>, Vec<String>) {
        let found = Arc::new(Mutex::new(Found::default()));
        let to = found.clone();
        find(root, move |f| {
            let mut all = to.lock().unwrap();
            all.files.extend(f.files);
            all.repos.extend(f.repos);
        })
        .await;
        let found = found.lock().unwrap();
        let sorted = |paths: &[PathBuf]| {
            let mut v: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
            v.sort();
            v
        };
        (sorted(&found.files), sorted(&found.repos))
    }

    #[tokio::test]
    async fn reads_folders_outside_a_repository() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        write(
            d,
            &["a.md", "LICENSE", "x.rs", "b/c/d.markdown", ".cache/e.md"],
        );
        // A link to a file counts. One to a folder isn't followed.
        std::os::unix::fs::symlink("a.md", d.join("link.md")).unwrap();
        std::os::unix::fs::symlink("..", d.join("b/up")).unwrap();
        std::os::unix::fs::symlink("gone", d.join("broken.md")).unwrap();
        let (files, repos) = all(d).await;
        assert_eq!(files, ["a.md", "b/c/d.markdown", "link.md"]);
        assert!(repos.is_empty());
    }

    #[tokio::test]
    async fn asks_git_in_a_repository() {
        let dir = tempfile::tempdir().unwrap();
        // Two repositories in a plain folder, and one inside of one.
        let d = dir.path();
        write(
            d,
            &[
                "top.md",
                "one/tracked.md",
                "one/gone.md",
                "one/.github/hidden.md",
                "one/out/built.md",
                "one/docs/new.md",
                "one/inner/in.md",
                "two/README.md",
            ],
        );
        std::fs::write(d.join("one/.gitignore"), "out\n").unwrap();
        for repo in ["one", "one/inner", "two"] {
            git(&d.join(repo), &["init", "-q"]);
        }
        git(&d.join("one"), &["add", "tracked.md", "gone.md"]);
        std::fs::remove_file(d.join("one/gone.md")).unwrap();
        let (files, repos) = all(d).await;
        assert_eq!(
            files,
            [
                "one/.github/hidden.md",
                "one/docs/new.md",
                "one/inner/in.md",
                "one/tracked.md",
                "top.md",
                "two/README.md",
            ]
        );
        assert_eq!(repos, ["one", "one/inner", "two"]);
        // A folder inside a repository has only its own files.
        assert_eq!(all(&d.join("one/docs")).await.0, ["new.md"]);
        // One that git ignores shows its files if it's asked for.
        assert_eq!(all(&d.join("one/out")).await.0, ["built.md"]);
    }

    #[tokio::test]
    async fn looks_into_submodules() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        write(d, &["lib/README.md", "top/a.md"]);
        git(&d.join("lib"), &["init", "-q"]);
        git(&d.join("lib"), &["add", "."]);
        git(&d.join("lib"), &["commit", "-q", "-m", "x"]);
        let top = d.join("top");
        git(&top, &["init", "-q"]);
        let url = d.join("lib");
        let allow = "protocol.file.allow=always";
        let url = url.to_str().unwrap();
        git(&top, &["-c", allow, "submodule", "add", "-q", url, "sub"]);
        let (files, repos) = all(&top).await;
        assert_eq!(files, ["a.md", "sub/README.md"]);
        assert_eq!(repos, ["sub"]);
        // Not checked out, it's empty.
        git(&top, &["submodule", "deinit", "-q", "-f", "sub"]);
        assert_eq!(all(&top).await, (vec!["a.md".into()], vec![]));
    }

    #[tokio::test]
    async fn notices_files_that_come_and_go() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        write(d, &["a.md", "docs/b.md"]);
        let (tx, mut rx) = unbounded_channel();
        let (listed, dirs) = unbounded_channel();
        let run = watch(dirs, move || {
            let _ = tx.send(());
        })
        .unwrap();
        tokio::spawn(run);
        listed.send(vec![d.to_path_buf(), d.join("docs")]).unwrap();
        // Let it start watching.
        tokio::time::sleep(QUIET).await;
        let wait = Duration::from_secs(10);
        let mut change = async |what: &str| {
            let r = tokio::time::timeout(wait, rx.recv()).await;
            assert!(r.is_ok(), "no change for {what}");
            // It may be reported in parts.
            while tokio::time::timeout(QUIET * 3, rx.recv()).await.is_ok() {}
        };
        // FSEvents, in macOS, may still report the files made before it
        // started watching. That comes before this one, so it's over
        // once this one has been seen.
        write(d, &["docs/start.md"]);
        change("the first file").await;
        write(d, &["docs/c.md"]);
        change("a new file").await;
        std::fs::remove_file(d.join("a.md")).unwrap();
        change("a deleted file").await;
        std::fs::create_dir(d.join("new")).unwrap();
        change("a new folder").await;
        write(d, &["new/d.md"]);
        change("a file in the new folder").await;
        std::fs::remove_dir_all(d.join("new")).unwrap();
        change("a deleted folder").await;
        write(d, &["new/e.md"]);
        change("a folder made again").await;
        write(d, &["new/f.md"]);
        change("a file in the folder made again").await;
        // Other files don't count.
        write(d, &["docs/x.rs"]);
        tokio::time::sleep(QUIET * 3).await;
        assert!(rx.try_recv().is_err());
    }
}
