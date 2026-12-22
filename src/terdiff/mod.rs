//! terdiff: a viewer for the differences between two files or two
//! folders.
//!
//! It is tergi's detail pane on its own. The App runs as terdiff when
//! `App::terdiff` is set: the pane fills the window and shows
//! `Source::Paths`, the comparison that `load` makes of the two paths,
//! and nothing touches a repository. The keys, the mouse, folding, the
//! side-by-side view, word marks and syntax colors are all tergi's.
//! `design/terdiff.md` explains how it works.

pub mod diff;
pub mod load;
pub mod run;
pub mod watch;

use std::io::Read as _;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use bstr::{BString, ByteSlice as _};

use crate::app::Cmd;

pub use load::load;

/// One side of the comparison.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Side {
    /// No file: `/dev/null`, which `git difftool` gives for the side of
    /// a file that was added or deleted.
    Nothing,
    /// A file, which each load reads again. If it's gone by then, the
    /// side has no file.
    File(PathBuf),
    /// A folder, which is compared with the other side's folder file by
    /// file.
    Folder(PathBuf),
    /// What a pipe or standard input held. Those can only be read once,
    /// so terdiff reads them when it starts, and every load uses that.
    Read(Arc<[u8]>),
}

impl Side {
    /// The side that `path` names, as given on the command line. `-`
    /// reads `stdin`.
    fn open(path: &Path, stdin: &mut dyn FnMut() -> Result<Vec<u8>>) -> Result<Side> {
        if path == Path::new("/dev/null") {
            return Ok(Side::Nothing);
        }
        if path == Path::new("-") {
            return Ok(Side::Read(stdin()?.into()));
        }
        let meta = std::fs::metadata(path).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => anyhow::anyhow!("{} doesn't exist", path.display()),
            _ => anyhow::Error::new(e).context(format!("could not read {}", path.display())),
        })?;
        Ok(if meta.is_dir() {
            Side::Folder(path.to_path_buf())
        } else if meta.is_file() {
            Side::File(path.to_path_buf())
        } else {
            // A pipe, such as the `/dev/fd/63` that the shell's `<(...)`
            // gives, or a device.
            let bytes = std::fs::read(path)
                .with_context(|| format!("could not read {}", path.display()))?;
            Side::Read(bytes.into())
        })
    }
}

/// The two files or folders that terdiff compares, and what it calls
/// them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    pub old: Side,
    pub new: Side,
    /// What the sides are called: their labels, or the paths they were
    /// given as. Two files have these as their paths in the pane, which
    /// also picks the language to color them in by them.
    pub old_name: BString,
    pub new_name: BString,
}

impl Paths {
    /// The sides that `old` and `new`, from the command line, name.
    /// `labels` name them in their place, as `diff --label` does: the
    /// first names the old side, and the second the new one. An empty
    /// label leaves the side its path, since `git difftool` gives
    /// `$MERGED` empty when it compares folders.
    ///
    /// When one is a folder and the other a file, the file is compared
    /// with the file of the same name in the folder, as `diff` does.
    /// Every path has to be there, except for `/dev/null`, which stands
    /// for no file. `-` is standard input, which `stdin` reads.
    pub fn new(
        old: &Path,
        new: &Path,
        labels: &[BString],
        mut stdin: impl FnMut() -> Result<Vec<u8>>,
    ) -> Result<Paths> {
        if old == Path::new("-") && new == Path::new("-") {
            bail!("only one side can be standard input");
        }
        let (mut old, mut new) = (old.to_path_buf(), new.to_path_buf());
        let mut old_side = Side::open(&old, &mut stdin)?;
        let mut new_side = Side::open(&new, &mut stdin)?;
        match (&old_side, &new_side) {
            (Side::Folder(dir), Side::File(file)) => {
                old = in_folder(dir, file)?;
                old_side = Side::open(&old, &mut stdin)?;
            }
            (Side::File(file), Side::Folder(dir)) => {
                new = in_folder(dir, file)?;
                new_side = Side::open(&new, &mut stdin)?;
            }
            (Side::Folder(_), Side::Folder(_)) => {}
            (Side::Folder(dir), _) | (_, Side::Folder(dir)) => {
                bail!("can't compare the folder {} with a file", dir.display());
            }
            _ => {}
        }
        // A file named in a folder may be a folder itself.
        if matches!(old_side, Side::Folder(_)) != matches!(new_side, Side::Folder(_)) {
            bail!("can't compare a folder with a file");
        }
        let label = |i: usize| labels.get(i).filter(|l| !l.is_empty());
        let name = |side: &Side, path: &Path, label: Option<&BString>| match (label, side) {
            (Some(l), _) => l.clone(),
            (None, Side::Read(_)) if path == Path::new("-") => "standard input".into(),
            (None, _) => BString::from(path.as_os_str().as_bytes()),
        };
        Ok(Paths {
            old_name: name(&old_side, &old, label(0)),
            new_name: name(&new_side, &new, label(1)),
            old: old_side,
            new: new_side,
        })
    }

    /// The terminal's title: `terdiff:` and the last parts of the names,
    /// or one of them, if there's only one or both are the same.
    pub fn title(&self) -> String {
        let last = |name: &BString| {
            let name = name.to_str_lossy();
            let name = name.trim_end_matches('/');
            name.rsplit('/').next().unwrap_or(name).to_owned()
        };
        let (old, new) = (last(&self.old_name), last(&self.new_name));
        match (&self.old, &self.new) {
            (Side::Nothing, _) => format!("terdiff: {new}"),
            (_, Side::Nothing) => format!("terdiff: {old}"),
            _ if old == new => format!("terdiff: {new}"),
            _ => format!("terdiff: {old} → {new}"),
        }
    }

    /// Whether two folders are compared, rather than two files.
    pub fn folders(&self) -> bool {
        matches!(self.old, Side::Folder(_))
    }

    /// The file on the new side that the pane names `path`, if there is
    /// one on disk, for the editor.
    pub fn new_file(&self, path: &[u8]) -> Option<PathBuf> {
        match &self.new {
            Side::Folder(dir) => Some(dir.join(crate::util::fs_path(path))),
            Side::File(file) => Some(file.clone()),
            Side::Nothing | Side::Read(_) => None,
        }
    }

    /// The paths that start terdiff again on the same files, made
    /// absolute, or `None` if a side was a pipe or standard input, which
    /// are gone.
    pub fn command(&self) -> Option<Vec<PathBuf>> {
        let arg = |side: &Side| match side {
            Side::Nothing => Some(PathBuf::from("/dev/null")),
            Side::File(p) | Side::Folder(p) => {
                Some(std::path::absolute(p).unwrap_or_else(|_| p.clone()))
            }
            Side::Read(_) => None,
        };
        Some(vec![arg(&self.old)?, arg(&self.new)?])
    }
}

/// The file in `dir` with the name of `file`.
fn in_folder(dir: &Path, file: &Path) -> Result<PathBuf> {
    match file.file_name() {
        Some(name) => Ok(dir.join(name)),
        None => bail!(
            "{} has no file name to look for in {}",
            file.display(),
            dir.display()
        ),
    }
}

/// Read all of standard input.
pub fn read_stdin() -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    std::io::stdin()
        .read_to_end(&mut bytes)
        .context("could not read standard input")?;
    Ok(bytes)
}

/// Whether `cmd` does something in terdiff. These move around the pane,
/// change how it shows things, compare again or open a file in the
/// editor. Nothing else has anything to act on, since there is no
/// repository and only the one pane.
pub fn allows(cmd: &Cmd) -> bool {
    match cmd {
        Cmd::Confirmed(inner) => allows(inner),
        Cmd::Quit
        | Cmd::Suspend
        | Cmd::Refresh
        | Cmd::Help
        | Cmd::Palette
        | Cmd::ContextMenu
        | Cmd::Submenu { .. }
        | Cmd::ToggleSplit
        | Cmd::ChooseTheme
        | Cmd::SetTheme(_)
        | Cmd::PreviewTheme(_)
        | Cmd::RevertTheme
        | Cmd::ChooseContextLines
        | Cmd::ChooseTabWidth
        | Cmd::ToggleRainbowIdentifiers
        | Cmd::ToggleVimKeys
        | Cmd::ToggleTerminalTitle
        | Cmd::CloseOverlay
        | Cmd::SubmitInput
        | Cmd::ToggleFold
        | Cmd::FoldAll
        | Cmd::LoadFull
        | Cmd::OpenInEditor(_)
        | Cmd::Descend
        | Cmd::Ascend
        | Cmd::NextHunk(_)
        | Cmd::NextFile(_)
        | Cmd::MoveHunkEdge { .. }
        | Cmd::ResetHunkEdges => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_stdin() -> Result<Vec<u8>> {
        panic!("read standard input")
    }

    fn paths(old: &Path, new: &Path) -> Result<Paths> {
        Paths::new(old, new, &[], no_stdin)
    }

    #[test]
    fn sides_and_names() {
        let dir = tempfile::tempdir().expect("tempdir");
        let d = dir.path();
        std::fs::write(d.join("a.rs"), "a").expect("write");
        std::fs::create_dir(d.join("sub")).expect("mkdir");
        std::fs::write(d.join("sub/a.rs"), "b").expect("write");

        let p = paths(&d.join("a.rs"), &d.join("sub/a.rs")).expect("files");
        assert_eq!(p.old, Side::File(d.join("a.rs")));
        assert_eq!(p.new_name, d.join("sub/a.rs").as_os_str().as_bytes());
        assert!(!p.folders());

        // A folder and a file compare the file with the one of its name
        // in the folder, on either side.
        let p = paths(&d.join("a.rs"), &d.join("sub")).expect("file and folder");
        assert_eq!(p.new, Side::File(d.join("sub/a.rs")));
        assert_eq!(p.new_name, d.join("sub/a.rs").as_os_str().as_bytes());
        let p = paths(&d.join("sub"), &d.join("a.rs")).expect("folder and file");
        assert_eq!(p.old, Side::File(d.join("sub/a.rs")));

        let p = paths(d, &d.join("sub")).expect("folders");
        assert!(p.folders());

        let p = Paths::new(
            Path::new("/dev/null"),
            &d.join("a.rs"),
            &["a/x.rs".into(), "b/x.rs".into()],
            no_stdin,
        )
        .expect("nothing and a file");
        assert_eq!(p.old, Side::Nothing);
        assert_eq!(
            (&p.old_name[..], &p.new_name[..]),
            (&b"a/x.rs"[..], &b"b/x.rs"[..])
        );
        let p =
            Paths::new(&d.join("sub"), d, &["".into(), "".into()], no_stdin).expect("empty labels");
        assert_eq!(p.old_name, d.join("sub").as_os_str().as_bytes());

        let p = Paths::new(Path::new("-"), &d.join("a.rs"), &[], || Ok(b"in".to_vec()))
            .expect("standard input");
        assert_eq!(p.old, Side::Read(Arc::from(&b"in"[..])));
        assert_eq!(p.old_name, "standard input");
        assert_eq!(p.command(), None, "standard input can't be read again");
    }

    #[test]
    fn sides_that_cant_be_compared() {
        let dir = tempfile::tempdir().expect("tempdir");
        let d = dir.path();
        std::fs::write(d.join("a"), "a").expect("write");
        let err = |old: &Path, new: &Path| format!("{:#}", paths(old, new).expect_err("error"));
        assert!(err(&d.join("a"), &d.join("missing")).ends_with("missing doesn't exist"));
        // The folder has no file of that name.
        assert!(err(&d.join("a"), Path::new("/")).contains("doesn't exist"));
        assert!(err(d, Path::new("/dev/null")).contains("can't compare"));
        let two = Paths::new(Path::new("-"), Path::new("-"), &[], no_stdin);
        assert!(format!("{:#}", two.expect_err("error")).contains("only one"));
    }

    #[test]
    fn titles() {
        let dir = tempfile::tempdir().expect("tempdir");
        let d = dir.path();
        for f in ["a.rs", "b.rs"] {
            std::fs::write(d.join(f), f).expect("write");
        }
        std::fs::create_dir_all(d.join("x/b.rs")).expect("mkdir");
        let title = |old: &Path, new: &Path, labels: &[BString]| {
            Paths::new(old, new, labels, no_stdin)
                .expect("paths")
                .title()
        };
        assert_eq!(
            title(&d.join("a.rs"), &d.join("b.rs"), &[]),
            "terdiff: a.rs → b.rs"
        );
        assert_eq!(
            title(Path::new("/dev/null"), &d.join("b.rs"), &[]),
            "terdiff: b.rs"
        );
        assert_eq!(
            title(&d.join("a.rs"), Path::new("/dev/null"), &[]),
            "terdiff: a.rs"
        );
        let labels = ["a/src/lib.rs".into(), "b/src/lib.rs".into()];
        assert_eq!(
            title(&d.join("a.rs"), &d.join("b.rs"), &labels),
            "terdiff: lib.rs"
        );
        assert_eq!(title(&d.join("x/"), &d.join("x"), &[]), "terdiff: x");
    }

    #[test]
    fn commands_and_files_for_the_editor() {
        let dir = tempfile::tempdir().expect("tempdir");
        let d = dir.path();
        std::fs::create_dir(d.join("old")).expect("mkdir");
        std::fs::create_dir(d.join("new")).expect("mkdir");
        let p = paths(&d.join("old"), &d.join("new")).expect("folders");
        assert_eq!(p.new_file(b"x/y.rs"), Some(d.join("new/x/y.rs")));
        assert_eq!(p.command(), Some(vec![d.join("old"), d.join("new")]));
        std::fs::write(d.join("f"), "f").expect("write");
        let p = paths(Path::new("/dev/null"), &d.join("f")).expect("added file");
        assert_eq!(p.new_file(b"anything"), Some(d.join("f")));
        assert_eq!(p.command(), Some(vec!["/dev/null".into(), d.join("f")]));
        let p = paths(&d.join("f"), Path::new("/dev/null")).expect("deleted file");
        assert_eq!(p.new_file(b"f"), None);
    }
}
