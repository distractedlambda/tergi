//! terdown, run as the real executable on a pseudo-terminal
//! (`src/terdown/`): it draws the document, follows changes to the file,
//! searches it, tells the terminal how to bring it back, and leaves the
//! mouse to the terminal.

use std::path::Path;
use std::process::Command;

use bstr::ByteSlice as _;
use sha2::{Digest as _, Sha256};
use tergi::util::base64;

use crate::common::pty::{Terminal, exe};

const TOKEN: &str = "a-token-for-terdown";

/// Start `terkit terdown <file>` in `dir`.
fn terdown(dir: &Path, file: &str, token: Option<&str>) -> Terminal {
    Terminal::run(
        &exe(),
        &["terdown", file],
        dir,
        token,
        |_: &mut Command, _: &Path| {},
        Vec::new(),
    )
}

fn has(out: &[u8], s: &str) -> bool {
    out.find(s.as_bytes()).is_some()
}

#[test]
fn draws_the_document_and_follows_the_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let doc = dir.path().join("doc.md");
    std::fs::write(&doc, "# Heading\n\nSome *first* text.\n").expect("write");
    let mut t = terdown(dir.path(), "doc.md", None);
    t.wait_for("the document", |out| has(out, "Heading"), || {});
    let out = t.output();
    // The wheel turns into arrow keys, and the mouse stays the terminal's.
    assert!(has(&out, "\x1b[?1007s\x1b[?1007h"));
    assert!(!has(&out, "\x1b[?1000h"));
    assert!(has(&out, "doc.md"), "the bar names the file");

    // Editors often save by writing another file and renaming it.
    let tmp = dir.path().join(".doc.md.tmp");
    std::fs::write(&tmp, "# Heading\n\nNow it says something else.\n").expect("write");
    std::fs::rename(&tmp, &doc).expect("rename");
    t.wait_for("the new text", |out| has(out, "else."), || {});

    t.type_bytes(b"q");
    let (status, out) = t.finish();
    assert!(status.success(), "{status}");
    assert!(has(&out, "\x1b[?1007r"), "the mode is put back");
}

#[test]
fn searches_the_document() {
    let dir = tempfile::tempdir().expect("tempdir");
    let text: Vec<String> = (0..60)
        .map(|i| match i {
            45 => format!("Paragraph {i} has a needle in it."),
            _ => format!("Paragraph {i} has some words in it."),
        })
        .collect();
    std::fs::write(dir.path().join("doc.md"), text.join("\n\n")).expect("write");
    let mut t = terdown(dir.path(), "doc.md", None);
    t.wait_for("the document", |out| has(out, "Paragraph 0 "), || {});
    assert!(!has(&t.output(), "Paragraph 45"));
    t.type_bytes(b"/Needle");
    t.wait_for("no matches", |out| has(out, "No matches"), || {});
    // Backspace, as terminals send it, and Enter. The screen only gets
    // what changed, so this looks for the match drawn in reverse, and
    // for the file's name back in the bar.
    let start = t.output().len();
    t.type_bytes(b"\x7f\x7f\x7f\x7f\x7f\x7fneedle\r");
    t.wait_for(
        "the match",
        |out| {
            let new = &out[start..];
            has(new, "\x1b[7m") && has(new, "doc.md")
        },
        || {},
    );
    t.type_bytes(b"q");
    let (status, _) = t.finish();
    assert!(status.success(), "{status}");
}

#[test]
fn follows_links_and_goes_back() {
    let dir = tempfile::tempdir().expect("tempdir");
    let first = dir.path().join("first.md");
    std::fs::create_dir(dir.path().join("docs")).expect("mkdir");
    std::fs::write(&first, "# First\n\nSee [the guide](docs/guide.md#usage).\n").expect("write");
    let filler = "Filler.\n\n".repeat(40);
    std::fs::write(
        dir.path().join("docs/guide.md"),
        format!("# Guide\n\n{filler}## Usage\n\nHow to use it.\n"),
    )
    .expect("write");
    let mut t = terdown(dir.path(), "first.md", Some(TOKEN));
    t.wait_for("the document", |out| has(out, "First"), || {});
    // Tab goes to the link, and Enter opens the guide at its heading.
    let start = t.output().len();
    t.type_bytes(b"\t\r");
    // The screen only gets what changed, so this looks for single words.
    t.wait_for("the guide", |out| has(&out[start..], "Usage"), || {});
    // The terminal learns to open the guide now.
    let reported = |out: &[u8], file: &[u8]| {
        let argv = base64(file);
        out.find(b"\x1b]7577;")
            .is_some_and(|_| out.find(argv.as_bytes()).is_some())
    };
    let guide = dir
        .path()
        .canonicalize()
        .expect("canonicalize")
        .join("docs/guide.md");
    assert!(reported(
        &t.output()[start..],
        guide.as_os_str().as_encoded_bytes()
    ));

    // Backspace, as terminals send it, comes back to the first file,
    // which is watched again.
    let start = t.output().len();
    t.type_bytes(b"\x7f");
    t.wait_for("the first file", |out| has(&out[start..], "First"), || {});
    std::fs::write(&first, "# First\n\nNow it says something else.\n").expect("write");
    t.wait_for("the new text", |out| has(out, "else."), || {});
    t.type_bytes(b"q");
    let (status, _) = t.finish();
    assert!(status.success(), "{status}");
}

#[test]
fn reports_the_file_by_its_full_path() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("doc.md"), "Text.\n").expect("write");
    let mut t = terdown(dir.path(), "doc.md", Some(TOKEN));
    t.wait_for("a report", |out| has(out, "\x1b]7577;"), || {});
    let out = t.output();
    let start = out.find(b"\x1b]7577;").expect("a report") + 7;
    let end = start + out[start..].find(b"\x1b\\").expect("the end of the report");
    let report = std::str::from_utf8(&out[start..end]).expect("UTF-8");
    let (body, mac) = report.rsplit_once(":mac=").expect("a mac");
    let hash = Sha256::digest(format!("{body}:{TOKEN}").as_bytes());
    let expected: String = hash.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(mac, expected);
    // terdown makes the path absolute from the folder it runs in, which
    // on macOS is the temporary folder after its links.
    let file = dir
        .path()
        .canonicalize()
        .expect("canonicalize")
        .join("doc.md");
    let argv = [
        exe().as_os_str().as_encoded_bytes(),
        b"terdown",
        file.as_os_str().as_encoded_bytes(),
    ]
    .map(base64)
    .join(",");
    assert!(body.ends_with(&format!(":argv={argv}")), "{body}");
    t.type_bytes(b"q");
    let (status, out) = t.finish();
    assert!(status.success(), "{status}");
    assert!(has(&out, ":clear=1:"), "quitting clears the report");
}

#[test]
fn prints_plain_text_into_a_pipe() {
    let dir = tempfile::tempdir().expect("tempdir");
    let doc = dir.path().join("doc.md");
    std::fs::write(&doc, "# Title\n\nSome *text* and `code`.\n\n- a\n- b\n").expect("write");
    let out = Command::new(exe())
        .args(["terdown", doc.to_str().expect("UTF-8")])
        .env("XDG_CONFIG_HOME", dir.path().join("config"))
        .output()
        .expect("run terdown");
    assert!(out.status.success(), "{}", out.stderr.to_str_lossy());
    assert_eq!(
        out.stdout.to_str_lossy(),
        "# Title\n\nSome text and code.\n\n• a\n• b\n"
    );
    let out = Command::new(exe())
        .args(["terdown", "-"])
        .stdin(std::fs::File::open(&doc).expect("open"))
        .env("XDG_CONFIG_HOME", dir.path().join("config"))
        .output()
        .expect("run terdown");
    assert!(out.stdout.starts_with(b"# Title\n"));
}
