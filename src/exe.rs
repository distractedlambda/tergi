//! Noticing that another executable took the place of the running one, as
//! an update does. `design/terkit.md` explains the choices.

use std::fs::{File, Metadata};
use std::io;
use std::os::unix::fs::{FileExt as _, MetadataExt as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::util::blocking;

/// How often `Running::watch` looks at the file.
const INTERVAL: Duration = Duration::from_secs(2);

/// How much of the two files is compared at a time.
const CHUNK: usize = 64 * 1024;

/// The executable that is running, and the path it was started from.
pub struct Running {
    path: PathBuf,
    /// Kept open, so that it can still be read once another file has
    /// taken its place.
    image: File,
    /// What the file was like at the start.
    started: Stamp,
    /// The file that was at the path the last time, and whether it was
    /// another program than the one that is running.
    last: (Stamp, bool),
}

/// Tells one file from another, and a file from itself after a change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    dev: u64,
    ino: u64,
    len: u64,
    modified: (i64, i64),
}

impl Stamp {
    fn of(m: &Metadata) -> Stamp {
        Stamp {
            dev: m.dev(),
            ino: m.ino(),
            len: m.len(),
            modified: (m.mtime(), m.mtime_nsec()),
        }
    }
}

impl Running {
    /// The executable of this process. Call this early, since it takes
    /// what is at the path now for what is running.
    pub fn current() -> io::Result<Running> {
        Running::open(&std::env::current_exe()?)
    }

    /// Take the file at `path` for the one that is running.
    pub fn open(path: &Path) -> io::Result<Running> {
        let image = File::open(path)?;
        let started = Stamp::of(&image.metadata()?);
        Ok(Running {
            path: path.to_path_buf(),
            image,
            started,
            last: (started, false),
        })
    }

    /// Whether another program is at the path now. `None` means that it
    /// can't be told, such as while there is no file there.
    fn updated(&mut self) -> Option<bool> {
        let now = Stamp::of(&std::fs::metadata(&self.path).ok()?);
        if now != self.last.0 {
            let file = File::open(&self.path).ok()?;
            let now = Stamp::of(&file.metadata().ok()?);
            self.last = (now, self.differs(&file, now).ok()?);
        }
        Some(self.last.1)
    }

    fn differs(&self, file: &File, now: Stamp) -> io::Result<bool> {
        if now == self.started {
            return Ok(false);
        }
        // A file that was written to in place is no longer what was
        // started, and `image` reads the new contents too.
        if (now.dev, now.ino) == (self.started.dev, self.started.ino) || now.len != self.started.len
        {
            return Ok(true);
        }
        Ok(!same_contents(&self.image, file, now.len)?)
    }

    /// Look at the file now and then, and call `report` when another
    /// program takes the place of the running one, or when the running
    /// one comes back.
    pub async fn watch(self, report: impl Fn(bool) + Send + 'static) {
        let mut running = self;
        let mut reported = false;
        loop {
            tokio::time::sleep(INTERVAL).await;
            let (r, updated) = blocking(move || {
                let updated = running.updated();
                (running, updated)
            })
            .await;
            running = r;
            if let Some(updated) = updated
                && updated != reported
            {
                reported = updated;
                report(updated);
            }
        }
    }
}

/// Whether the first `len` bytes of two files are the same.
fn same_contents(a: &File, b: &File, len: u64) -> io::Result<bool> {
    let (mut x, mut y) = (vec![0; CHUNK], vec![0; CHUNK]);
    let mut at = 0;
    while at < len {
        let n = usize::try_from(len - at).map_or(CHUNK, |left| left.min(CHUNK));
        a.read_exact_at(&mut x[..n], at)?;
        b.read_exact_at(&mut y[..n], at)?;
        if x[..n] != y[..n] {
            return Ok(false);
        }
        at += n as u64;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Put a new file with these contents at `path`, as an installer does.
    fn install(path: &Path, contents: &[u8]) {
        let new = path.with_extension("new");
        std::fs::write(&new, contents).unwrap();
        std::fs::rename(&new, path).unwrap();
    }

    #[test]
    fn only_another_program_is_an_update() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("terkit");
        // Longer than a chunk, with the difference in the last one.
        let old = vec![1; CHUNK + 10];
        let mut new = old.clone();
        new[CHUNK + 5] = 2;
        std::fs::write(&path, &old).unwrap();
        let mut r = Running::open(&path).unwrap();
        assert_eq!(r.updated(), Some(false));

        // The same program, installed again.
        install(&path, &old);
        assert_ne!(Stamp::of(&path.metadata().unwrap()), r.started);
        assert_eq!(r.updated(), Some(false));

        install(&path, &new);
        assert_eq!(r.updated(), Some(true));
        assert_eq!(r.updated(), Some(true));

        // Between removing the old file and writing the new one.
        std::fs::remove_file(&path).unwrap();
        assert_eq!(r.updated(), None);
        install(&path, b"another size");
        assert_eq!(r.updated(), Some(true));

        // Back to the program that is running.
        install(&path, &old);
        assert_eq!(r.updated(), Some(false));
    }

    #[test]
    fn the_running_file_can_come_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("terkit");
        let kept = dir.path().join("terkit.old");
        std::fs::write(&path, "old").unwrap();
        let mut r = Running::open(&path).unwrap();
        std::fs::rename(&path, &kept).unwrap();
        install(&path, b"new");
        assert_eq!(r.updated(), Some(true));
        std::fs::rename(&kept, &path).unwrap();
        assert_eq!(r.updated(), Some(false));
    }

    #[test]
    fn follows_links_and_writes_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let (one, two) = (dir.path().join("1"), dir.path().join("2"));
        let link = dir.path().join("terkit");
        std::fs::write(&one, "one").unwrap();
        std::fs::write(&two, "two").unwrap();
        std::os::unix::fs::symlink(&one, &link).unwrap();
        let mut r = Running::open(&link).unwrap();
        assert_eq!(r.updated(), Some(false));
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&two, &link).unwrap();
        assert_eq!(r.updated(), Some(true));

        let mut r = Running::open(&one).unwrap();
        std::fs::write(&one, "longer").unwrap();
        assert_eq!(r.updated(), Some(true));
    }
}
