//! Where a document's links go, and the files they open.
//!
//! A link's destination is read as GitHub reads it in a repository: a
//! path is relative to the document's folder, one that starts with `/`
//! starts at the top of the repository, a folder opens its README, and
//! the part after `#` names a heading by its anchor. Anything with a
//! scheme other than `file:` is an address for something else to open.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt as _;
use std::path::{Component, Path, PathBuf};

use crate::util;

/// Where a link goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A heading in the same document, by its anchor. An empty anchor is
    /// the top of the document.
    Anchor(String),
    /// A file, and a heading in it.
    File {
        /// The file, from the document's folder, with the `.` and `..`
        /// in it taken out.
        path: PathBuf,
        /// Whether the link's path starts with `/`, which may mean the
        /// top of the repository (`locate`).
        rooted: bool,
        anchor: Option<String>,
    },
    /// Anything else, such as a web page, by its address.
    Url(String),
}

/// Where a link to `dest` goes from a document in the folder `base`, or
/// `None` if it goes nowhere.
pub fn target(dest: &str, base: &Path) -> Option<Target> {
    let dest = dest.trim();
    if dest.is_empty() {
        return None;
    }
    let (rest, anchor) = match dest.split_once('#') {
        Some((rest, anchor)) => (rest, Some(decode(anchor))),
        None => (dest, None),
    };
    let rest = rest.split_once('?').map_or(rest, |(path, _)| path);
    if let Some(colon) = scheme(rest) {
        if !rest[..colon].eq_ignore_ascii_case("file") {
            return Some(Target::Url(dest.to_string()));
        }
        // `file:///path`, `file://localhost/path` or `file:/path`.
        let mut path = &rest[colon + 1..];
        if let Some(after) = path.strip_prefix("//") {
            let host_end = after.find('/').unwrap_or(after.len());
            let host = &after[..host_end];
            if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
                return Some(Target::Url(dest.to_string()));
            }
            path = &after[host_end..];
        }
        if path.is_empty() {
            return None;
        }
        return Some(Target::File {
            path: normalize(&decode_path(path)),
            rooted: false,
            anchor,
        });
    }
    if rest.is_empty() {
        return Some(Target::Anchor(anchor.unwrap_or_default()));
    }
    let path = decode_path(rest);
    Some(Target::File {
        rooted: path.is_absolute(),
        path: normalize(&base.join(path)),
        anchor,
    })
}

/// Where the scheme of an address ends, at its `:`, if it has one: a
/// letter, and then letters, digits, `+`, `-` or `.`.
fn scheme(s: &str) -> Option<usize> {
    let colon = s.find(':')?;
    let name = &s[..colon];
    let mut chars = name.chars();
    let first = chars.next()?;
    (first.is_ascii_alphabetic()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')))
    .then_some(colon)
}

/// `s` with each `%` and two hex digits made into the byte they stand for.
fn decode_bytes(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = b
            .get(i + 1..i + 3)
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(util::hex)
            .and_then(|n| u8::try_from(n).ok());
        match hex {
            Some(byte) if b[i] == b'%' => {
                out.push(byte);
                i += 3;
            }
            _ => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    out
}

fn decode(s: &str) -> String {
    String::from_utf8_lossy(&decode_bytes(s)).into_owned()
}

/// A path in a link, which may name a file whose name isn't UTF-8.
fn decode_path(s: &str) -> PathBuf {
    PathBuf::from(OsString::from_vec(decode_bytes(s)))
}

/// `path` without its `.` parts, and with each `..` taking away the part
/// before it, as a browser reads the path of a link. That's not always
/// the file that the path names, past a link to a folder, but it's the
/// one the writer meant. A path with nothing left is `.`.
pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                // Above the root is still the root.
                Some(Component::RootDir) => {}
                _ => out.push(".."),
            },
            c => out.push(c),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

/// The extensions of Markdown files, as GitHub knows them.
const EXTENSIONS: [&str; 8] = [
    "md", "markdown", "mdown", "mkdn", "mkd", "mdwn", "mdtxt", "mdtext",
];

/// Whether terdown shows the file at `path`: a Markdown file, or one
/// without an extension, such as `LICENSE`, which is most likely text.
pub fn is_markdown(path: &Path) -> bool {
    path.extension().is_none() || has_markdown_name(path)
}

/// Whether the file at `path` has one of the extensions of Markdown files.
pub fn has_markdown_name(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTENSIONS.iter().any(|m| e.eq_ignore_ascii_case(m)))
}

/// Whether the file at `path` is a README, which stands for its folder.
pub fn is_readme(path: &Path) -> bool {
    path.file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("readme"))
        && is_markdown(path)
}

/// The file that a link to `path` opens, from a document in the folder
/// `base`: the file itself, or a folder's README. A `rooted` path that
/// isn't there is looked for from the top of the repository that `base`
/// is in, as GitHub reads such links. The error says why there's none.
pub fn locate(path: &Path, rooted: bool, base: &Path) -> Result<PathBuf, String> {
    let mut path = path.to_path_buf();
    if rooted
        && !path.exists()
        && let Some(top) = repository(base)
    {
        let inside = top.join(path.strip_prefix("/").unwrap_or(&path));
        if inside.exists() {
            path = inside;
        }
    }
    let meta = std::fs::metadata(&path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => format!("No such file: {}", path.display()),
        _ => format!("Couldn't open {}: {e}", path.display()),
    })?;
    if meta.is_dir() {
        return readme(&path).ok_or_else(|| format!("No README in {}", path.display()));
    }
    if !is_markdown(&path) {
        return Err(format!("Not a Markdown file: {}", path.display()));
    }
    Ok(path)
}

/// The top of the git repository that the folder `dir` is in.
pub fn repository(dir: &Path) -> Option<PathBuf> {
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    let dir = std::path::absolute(dir).ok()?;
    dir.ancestors()
        .find(|d| d.join(".git").exists())
        .map(Path::to_path_buf)
}

/// The README in the folder `dir`, as GitHub shows one under the files:
/// `README.md`, or another name like it, such as `readme.markdown`.
fn readme(dir: &Path) -> Option<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| is_readme(p) && p.is_file())
        .collect();
    found.sort_unstable();
    let best = found
        .iter()
        .position(|p| p.file_name().is_some_and(|n| n == "README.md"))
        .unwrap_or(0);
    (!found.is_empty()).then(|| found.swap_remove(best))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, anchor: Option<&str>) -> Option<Target> {
        Some(Target::File {
            path: path.into(),
            rooted: path.starts_with('/'),
            anchor: anchor.map(Into::into),
        })
    }

    #[test]
    fn reads_where_links_go() {
        let base = Path::new("docs");
        assert_eq!(target("guide.md", base), file("docs/guide.md", None));
        assert_eq!(
            target("./a/../guide.md#Some-Part", base),
            file("docs/guide.md", Some("Some-Part"))
        );
        assert_eq!(target("../../up.md", base), file("../up.md", None));
        assert_eq!(target("/top.md", base), file("/top.md", None));
        assert_eq!(target("/../top.md", base), file("/top.md", None));
        assert_eq!(target("..", base), file(".", None));
        // Spaces and other letters may come as `%` and hex digits, and a
        // query is no part of the file.
        assert_eq!(
            target("my%20notes.md?plain=1#caf%C3%A9", base),
            file("docs/my notes.md", Some("café"))
        );
        // A `%` without them stays, also before what Rust reads as a
        // number.
        for name in ["100%.md", "100%+1.md", "%-1.md", "% 1.md", "%+f", "%2", "%"] {
            assert_eq!(target(name, base), file(&format!("docs/{name}"), None));
        }
        assert_eq!(target("#usage", base), Some(Target::Anchor("usage".into())));
        assert_eq!(target("#", base), Some(Target::Anchor(String::new())));
        assert_eq!(target(" ", base), None);
        for url in [
            "https://example.org/a.md#x",
            "mailto:a@b.org",
            "vscode:open",
        ] {
            assert_eq!(target(url, base), Some(Target::Url(url.into())));
        }
        assert_eq!(
            target("file:///etc/notes.md#x", base),
            Some(Target::File {
                path: "/etc/notes.md".into(),
                rooted: false,
                anchor: Some("x".into()),
            })
        );
        assert_eq!(
            target("FILE://localhost/a/./b.md", base),
            Some(Target::File {
                path: "/a/b.md".into(),
                rooted: false,
                anchor: None,
            })
        );
        assert_eq!(
            target("file://elsewhere/a.md", base),
            Some(Target::Url("file://elsewhere/a.md".into()))
        );
        // A name that isn't UTF-8 still names its file.
        let Some(Target::File { path, .. }) = target("%FF.md", Path::new("")) else {
            panic!("not a file");
        };
        assert_eq!(path.as_os_str().as_encoded_bytes(), b"\xff.md");
    }

    #[test]
    fn knows_markdown_files() {
        for name in ["a.md", "b.MARKDOWN", "LICENSE", "dir/c.mdx.md"] {
            assert!(is_markdown(Path::new(name)), "{name}");
        }
        for name in ["main.rs", "a.md.orig", "picture.png"] {
            assert!(!is_markdown(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn finds_the_files_that_links_open() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path();
        std::fs::create_dir_all(top.join(".git")).unwrap();
        std::fs::create_dir_all(top.join("docs/empty")).unwrap();
        std::fs::create_dir_all(top.join("docs/other")).unwrap();
        for f in [
            "docs/guide.md",
            "docs/README.md",
            "docs/readme.txt",
            "docs/main.rs",
        ] {
            std::fs::write(top.join(f), "").unwrap();
        }
        std::fs::write(top.join("docs/other/Readme.markdown"), "").unwrap();
        let docs = top.join("docs");
        let guide = docs.join("guide.md");
        assert_eq!(locate(&guide, false, &docs), Ok(guide.clone()));
        assert_eq!(locate(&docs, false, top), Ok(docs.join("README.md")));
        assert_eq!(
            locate(&docs.join("other"), false, top),
            Ok(docs.join("other/Readme.markdown"))
        );
        assert!(
            locate(&docs.join("empty"), false, top)
                .unwrap_err()
                .starts_with("No README in")
        );
        assert!(
            locate(&docs.join("main.rs"), false, top)
                .unwrap_err()
                .starts_with("Not a Markdown")
        );
        assert!(
            locate(&docs.join("gone.md"), false, top)
                .unwrap_err()
                .starts_with("No such file")
        );
        // `/docs/guide.md` starts at the top of the repository, when no
        // such file is at the top of the file system.
        assert_eq!(locate(Path::new("/docs/guide.md"), true, &docs), Ok(guide));
        assert!(locate(Path::new("/docs/guide.md"), false, &docs).is_err());
    }
}
