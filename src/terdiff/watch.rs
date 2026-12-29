//! Watching the files and folders that terdiff compares, so that it can
//! show their differences again when they change.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context as _, Result};
use notify::{EventKind, RecursiveMode, Watcher as _};
use tokio::sync::mpsc::unbounded_channel;

use super::{Paths, Side};
use crate::config::QUIET;

/// Whether a folder that is deleted and made again has to be watched
/// again. inotify, in Linux, forgets a folder once it's deleted, while
/// FSEvents, in macOS, follows paths.
const WATCH_AGAIN: bool = cfg!(target_os = "linux");

/// Watch the sides of `paths`. Once changes to them have settled, the
/// future calls `changed`. The future owns the watcher, and the watching
/// goes on until the future is dropped.
///
/// A file is watched through its folder, as `config::watch_file` does,
/// so that a new file renamed over it counts, as editors save. A folder
/// is watched with everything inside it, except for the `.git` folders
/// that the comparison leaves out. Where `WATCH_AGAIN` says so, the
/// folder that it's in is watched too, for its name alone, and once it
/// has been made again, it's watched again. A pipe and standard input
/// were read once and can't change, and nothing has nothing to watch.
pub fn watch(
    paths: &Paths,
    changed: impl Fn() + Send + 'static,
) -> Result<impl Future<Output = ()> + Send + 'static> {
    // The folders to watch, and the names of the files in them that
    // count, or `None` for every file in a folder watched as a whole.
    let mut dirs: Vec<(PathBuf, RecursiveMode)> = Vec::new();
    let mut names: HashSet<OsString> = HashSet::new();
    // The folders watched as a whole, by the path that events name them
    // with and the one they were watched with. Events may name a folder
    // by its real path, as FSEvents does in macOS.
    let mut folders: Vec<(PathBuf, PathBuf)> = Vec::new();
    for side in [&paths.old, &paths.new] {
        match side {
            Side::File(file) => {
                // A link counts by its own name and by its target's,
                // which may be in another folder.
                for p in [Some(file.clone()), std::fs::canonicalize(file).ok()]
                    .into_iter()
                    .flatten()
                {
                    if let (Some(dir), Some(name)) = (parent(&p), p.file_name()) {
                        dirs.push((dir.to_path_buf(), RecursiveMode::NonRecursive));
                        names.insert(name.to_os_string());
                    }
                }
            }
            Side::Folder(dir) => {
                dirs.push((dir.clone(), RecursiveMode::Recursive));
                for p in [Some(dir.clone()), std::fs::canonicalize(dir).ok()]
                    .into_iter()
                    .flatten()
                {
                    folders.push((p, dir.clone()));
                }
            }
            Side::Nothing | Side::Read(_) => {}
        }
    }
    if WATCH_AGAIN {
        for (dir, _) in folders.clone() {
            if let Some(up) = parent(&dir) {
                dirs.push((up.to_path_buf(), RecursiveMode::NonRecursive));
            }
        }
    }
    // A folder watched as a whole may also hold a file, or the folder
    // of a file, that is watched on its own.
    let mut seen = HashSet::new();
    dirs.sort_by_key(|(_, mode)| *mode != RecursiveMode::Recursive);
    dirs.retain(|(d, _)| seen.insert(d.clone()));
    // Each event sends the folder to watch again, if any.
    let (tx, mut rx) = unbounded_channel::<Option<PathBuf>>();
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        let Ok(ev) = res else { return };
        // Reading the files causes access events, our own loads too.
        if matches!(ev.kind, EventKind::Access(_)) {
            return;
        }
        let mut counts = false;
        for p in &ev.paths {
            if let Some((_, dir)) = folders.iter().find(|(f, _)| p == f) {
                // The folder itself, which may be new.
                let _ = tx.send(WATCH_AGAIN.then(|| dir.clone()));
            } else if let Some((f, _)) = folders.iter().find(|(f, _)| p.starts_with(f)) {
                let inside = p.strip_prefix(f).unwrap_or(p);
                counts |= !inside
                    .components()
                    .any(|c| c == Component::Normal(".git".as_ref()));
            } else {
                counts |= p.file_name().is_some_and(|n| names.contains(n));
            }
        }
        if counts {
            let _ = tx.send(None);
        }
    })
    .context("could not start a file watcher")?;
    for (dir, mode) in &dirs {
        watcher
            .watch(dir, *mode)
            .with_context(|| format!("could not watch {}", dir.display()))?;
    }
    let run = async move {
        let mut again: HashSet<PathBuf> = HashSet::new();
        while let Some(dir) = rx.recv().await {
            again.extend(dir);
            loop {
                tokio::select! {
                    more = rx.recv() => match more {
                        Some(dir) => again.extend(dir),
                        None => return,
                    },
                    () = tokio::time::sleep(QUIET) => break,
                }
            }
            // Before the comparison reads the folder, so that no change
            // after it goes unseen.
            for dir in again.drain().filter(|d| d.is_dir()) {
                let _ = watcher.unwatch(&dir);
                let _ = watcher.watch(&dir, RecursiveMode::Recursive);
            }
            changed();
        }
    };
    Ok(run)
}

/// The folder that `p` is in, which is `.` for a bare name.
fn parent(p: &Path) -> Option<&Path> {
    let dir = p.parent()?;
    Some(if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use super::*;

    /// Watch `p`, and count its changes. `file` is written to first, and
    /// the count starts once that has been seen. FSEvents, in macOS, may
    /// still report what happened shortly before the watching started,
    /// such as the test making its files, and that comes before it.
    async fn counted(p: &Paths, file: &Path) -> Arc<AtomicUsize> {
        let count = Arc::new(AtomicUsize::new(0));
        let c = count.clone();
        let run = watch(p, move || {
            c.fetch_add(1, Ordering::SeqCst);
        })
        .expect("watch");
        tokio::spawn(run);
        std::fs::write(file, "start").expect("write");
        changes(&count, "the first write").await;
        count
    }

    /// Wait for a change, or fail after a while. Then wait until no more
    /// come, since one may be reported in parts, and start counting from
    /// zero again.
    async fn changes(count: &AtomicUsize, what: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while count.load(Ordering::SeqCst) == 0 {
            assert!(Instant::now() < deadline, "no change for {what}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        while count.swap(0, Ordering::SeqCst) > 0 {
            tokio::time::sleep(QUIET * 3).await;
        }
    }

    /// Check that no change comes.
    async fn stays(count: &AtomicUsize, what: &str) {
        tokio::time::sleep(QUIET * 3).await;
        assert_eq!(count.load(Ordering::SeqCst), 0, "a change for {what}");
    }

    #[tokio::test]
    async fn changes_to_the_sides_count_and_others_dont() {
        let dir = tempfile::tempdir().expect("tempdir");
        let d = dir.path();
        std::fs::create_dir_all(d.join("old/.git")).expect("mkdir");
        std::fs::create_dir_all(d.join("new/sub")).expect("mkdir");
        let p = Paths::new(&d.join("old"), &d.join("new"), &[], || unreachable!()).expect("paths");
        let count = counted(&p, &d.join("old/start")).await;

        std::fs::write(d.join("new/sub/file"), "x").expect("write");
        changes(&count, "a file deep in a folder").await;
        // Inside `.git` doesn't count.
        std::fs::write(d.join("old/.git/index"), "x").expect("write");
        stays(&count, "a file in `.git`").await;
        std::fs::write(d.join("old/top"), "x").expect("write");
        changes(&count, "a file in the other folder").await;
        // Nor does something else next to the folders.
        std::fs::write(d.join("other"), "x").expect("write");
        stays(&count, "a file next to the folders").await;
    }

    #[tokio::test]
    async fn a_folder_made_again_is_watched_again() {
        let dir = tempfile::tempdir().expect("tempdir");
        let d = dir.path();
        std::fs::create_dir_all(d.join("old")).expect("mkdir");
        std::fs::create_dir_all(d.join("new")).expect("mkdir");
        let p = Paths::new(&d.join("old"), &d.join("new"), &[], || unreachable!()).expect("paths");
        let count = counted(&p, &d.join("old/start")).await;

        std::fs::remove_dir(d.join("new")).expect("rmdir");
        changes(&count, "the folder going").await;
        std::fs::create_dir(d.join("new")).expect("mkdir");
        changes(&count, "the folder coming back").await;
        std::fs::write(d.join("new/file"), "x").expect("write");
        changes(&count, "a file in the folder that came back").await;
        // Its folders are watched too.
        std::fs::create_dir(d.join("new/sub")).expect("mkdir");
        changes(&count, "a folder in it").await;
        std::fs::write(d.join("new/sub/file"), "x").expect("write");
        changes(&count, "a file deep in it").await;
    }

    #[tokio::test]
    async fn a_file_is_watched_by_its_name() {
        let dir = tempfile::tempdir().expect("tempdir");
        let d = dir.path();
        std::fs::write(d.join("a"), "a").expect("write");
        std::fs::write(d.join("b"), "b").expect("write");
        let p = Paths::new(Path::new("/dev/null"), &d.join("a"), &[], || unreachable!())
            .expect("paths");
        let count = counted(&p, &d.join("a")).await;
        std::fs::write(d.join("b"), "other").expect("write");
        stays(&count, "another file in its folder").await;
        // Saved the way many editors save: written elsewhere and renamed.
        std::fs::write(d.join(".a.tmp"), "new").expect("write");
        std::fs::rename(d.join(".a.tmp"), d.join("a")).expect("rename");
        changes(&count, "the file").await;
    }
}
