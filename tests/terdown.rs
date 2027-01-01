//! terdown, run as the real executable on a pseudo-terminal
//! (`src/terdown/`): it draws the document, follows changes to the file,
//! searches it, follows links, browses a folder, tells the terminal how to bring it back,
//! and takes the mouse to click links and copy text.

use std::path::Path;
use std::process::Command;

use bstr::ByteSlice as _;
use tergi::util::base64;

use crate::common::pty::{Terminal, exe, has, reports};

const TOKEN: &str = "a-token-for-terdown";

/// Start `terkit terdown <file>` in `dir`.
fn terdown(dir: &Path, file: &str, token: Option<&str>) -> Terminal {
    Terminal::tool(&["terdown", file], dir, token)
}

#[test]
fn draws_the_document_and_follows_the_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let doc = dir.path().join("doc.md");
    std::fs::write(&doc, "# Heading\n\nSome *first* text.\n").expect("write");
    let mut t = terdown(dir.path(), "doc.md", None);
    t.wait_for("the document", |out| has(out, "Heading"), || {});
    let out = t.output();
    // terdown takes the mouse, in SGR's encoding.
    assert!(has(&out, "\x1b[?1000h") && has(&out, "\x1b[?1006h"));
    assert!(!has(&out, "\x1b[?1007h"));
    assert!(has(&out, "doc.md"), "the bar names the file");

    // Editors often save by writing another file and renaming it.
    let tmp = dir.path().join(".doc.md.tmp");
    std::fs::write(&tmp, "# Heading\n\nNow it says something else.\n").expect("write");
    std::fs::rename(&tmp, &doc).expect("rename");
    t.wait_for("the new text", |out| has(out, "else."), || {});

    t.type_bytes(b"q");
    let (status, out) = t.finish();
    assert!(status.success(), "{status}");
    assert!(has(&out, "\x1b[?1000l"), "the mouse is given back");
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
    std::fs::write(&first, "# First\n\nSee [it](docs/guide.md#usage) again.\n").expect("write");
    t.wait_for("the new text", |out| has(out, "again."), || {});

    // A click on the link, in SGR's encoding, follows it too. The link
    // is on the third line, after "See " and a column of margin.
    let start = t.output().len();
    t.type_bytes(b"\x1b[<0;6;3M\x1b[<0;6;3m");
    t.wait_for("the guide", |out| has(&out[start..], "Usage"), || {});
    t.type_bytes(b"q");
    let (status, _) = t.finish();
    assert!(status.success(), "{status}");
}

#[test]
fn browses_a_folder() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join("docs")).expect("mkdir");
    std::fs::write(dir.path().join("docs/guide.md"), "How to use it.\n").expect("write");
    std::fs::write(dir.path().join("main.rs"), "").expect("write");
    let cwd = dir.path().canonicalize().expect("canonicalize");
    let last_report = |out: &[u8]| reports(out, TOKEN).pop().unwrap_or_default();
    let argv = |path: &Path| base64(path.as_os_str().as_encoded_bytes());

    // Without a path, it's the folder terdown runs in.
    let mut t = Terminal::tool(&["terdown"], dir.path(), Some(TOKEN));
    t.wait_for("the tree", |out| has(out, "guide.md"), || {});
    assert!(!has(&t.output(), "main.rs"));
    assert!(last_report(&t.output()).ends_with(&format!(",{}", argv(&cwd))));
    // A new file shows up, in a new folder too.
    std::fs::create_dir(dir.path().join("new")).expect("mkdir");
    std::fs::write(dir.path().join("new/plan.md"), "The plan.\n").expect("write");
    t.wait_for("the new file", |out| has(out, "plan.md"), || {});

    // Down from the folder to the file, which opens, and Esc comes back.
    let start = t.output().len();
    t.type_bytes(b"j\r");
    t.wait_for("the guide", |out| has(&out[start..], "How"), || {});
    let guide = argv(&cwd.join("docs/guide.md"));
    t.wait_for("a report", |out| last_report(out).ends_with(&guide), || {});
    let start = t.output().len();
    t.type_bytes(b"\x1b");
    t.wait_for("the tree", |out| has(&out[start..], "plan.md"), || {});
    t.type_bytes(b"\x1b");
    let (status, _) = t.finish();
    assert!(status.success(), "{status}");
}

/// What the `rex` that `fake_rex` made was run with, a line for each
/// argument and a blank line after each run, once it has run `runs`
/// times.
fn rex_runs(log: &Path, runs: usize) -> String {
    for _ in 0..500 {
        let text = std::fs::read_to_string(log).unwrap_or_default();
        if text.matches("\n\n").count() >= runs {
            return text;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    panic!(
        "rex didn't run {runs} times: {:?}",
        std::fs::read_to_string(log)
    );
}

/// A `rex` in `dir` that writes down how it was run in `dir/rex.log`,
/// and fails as Rex does if `dir/fail` is there.
fn fake_rex(dir: &Path) {
    let rex = dir.join("rex");
    std::fs::write(
        &rex,
        "#!/bin/sh\n\
         dir=$(dirname \"$0\")\n\
         printf '%s\\n' \"$@\" '' >> \"$dir/rex.log\"\n\
         if [ -e \"$dir/fail\" ]; then echo 'Error: block not found' >&2; exit 3; fi\n",
    )
    .expect("write");
    let mut perms = std::fs::metadata(&rex).expect("metadata").permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
    std::fs::set_permissions(&rex, perms).expect("chmod");
}

#[test]
fn ctrl_click_opens_panes_in_rex() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bin = tempfile::tempdir().expect("tempdir");
    fake_rex(bin.path());
    std::fs::create_dir(dir.path().join("docs")).expect("mkdir");
    std::fs::write(
        dir.path().join("doc.md"),
        "[Guide](docs/guide.md#usage) and [web](https://example.org)\n",
    )
    .expect("write");
    std::fs::write(dir.path().join("docs/guide.md"), "# Guide\n").expect("write");
    let mut t = Terminal::run(
        &exe(),
        &["terdown", "doc.md"],
        dir.path(),
        None,
        |cmd: &mut Command, _: &Path| {
            cmd.env("REX_BLOCK", "block:test")
                .env("REX_BIN_DIR", bin.path());
        },
        Vec::new(),
    );
    t.wait_for("the document", |out| has(out, "Guide"), || {});
    // Ctrl+click, in SGR's encoding, on "Guide" in the first line.
    t.type_bytes(b"\x1b[<16;3;1M\x1b[<16;3;1m");
    let log = bin.path().join("rex.log");
    let cwd = dir.path().canonicalize().expect("canonicalize");
    let pane = |side: &str| {
        [
            "--autostart=false",
            "split",
            "-b",
            "block:test",
            "--split",
            side,
            "--cwd",
            cwd.to_str().expect("UTF-8"),
            "--",
            exe().to_str().expect("UTF-8"),
            "terdown",
            "--anchor=usage",
            cwd.join("docs/guide.md").to_str().expect("UTF-8"),
            "",
        ]
        .map(|a| format!("{a}\n"))
        .concat()
    };
    assert_eq!(rex_runs(&log, 1), pane("right"));
    // With Shift, below. Rex's errors show in the bar.
    std::fs::write(bin.path().join("fail"), "").expect("write");
    t.type_bytes(b"\x1b[<20;3;1M\x1b[<20;3;1m");
    assert_eq!(rex_runs(&log, 2), pane("right") + &pane("below"));
    t.wait_for("the error", |out| has(out, "rex: block not found"), || {});
    std::fs::remove_file(bin.path().join("fail")).expect("remove");
    // A click on a web link opens it on the computer that shows Rex.
    t.type_bytes(b"\x1b[<0;35;1M\x1b[<0;35;1m");
    assert!(
        rex_runs(&log, 3).ends_with("--autostart=false\nopen\n--\nhttps://example.org\n\n"),
        "{}",
        rex_runs(&log, 3)
    );
    t.type_bytes(b"q");
    let (status, _) = t.finish();
    assert!(status.success(), "{status}");
}

#[test]
fn copies_what_the_mouse_selects() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("doc.md"), "Some words to copy.\n").expect("write");
    let mut t = terdown(dir.path(), "doc.md", None);
    t.wait_for("the document", |out| has(out, "copy."), || {});
    // A drag from the first column of text to the tenth.
    t.type_bytes(b"\x1b[<0;2;1M\x1b[<32;6;1M\x1b[<32;11;1M\x1b[<0;11;1m");
    let copy = format!("\x1b]52;c;{}\x07", base64(b"Some words"));
    t.wait_for("the copy", |out| has(out, &copy), || {});
    t.type_bytes(b"q");
    let (status, _) = t.finish();
    assert!(status.success(), "{status}");
}

#[test]
fn reports_the_file_by_its_full_path() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("doc.md"), "Text.\n").expect("write");
    let mut t = terdown(dir.path(), "doc.md", Some(TOKEN));
    t.wait_for("a report", |out| !reports(out, TOKEN).is_empty(), || {});
    let report = reports(&t.output(), TOKEN).remove(0);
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
    assert!(report.ends_with(&format!(":argv={argv}")), "{report}");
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
    // A byte order mark doesn't keep the first line from being a heading.
    std::fs::write(&doc, "\u{feff}# Title\nText.\n").expect("write");
    for path in [doc.to_str().expect("UTF-8"), "-"] {
        let out = Command::new(exe())
            .args(["terdown", path])
            .stdin(std::fs::File::open(&doc).expect("open"))
            .env("XDG_CONFIG_HOME", dir.path().join("config"))
            .output()
            .expect("run terdown");
        assert_eq!(out.stdout.to_str_lossy(), "# Title\n\nText.\n");
    }
}

#[test]
fn lists_a_folders_files_into_a_pipe() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(dir.path().join("docs/sub")).expect("mkdir");
    for f in ["docs/b.md", "docs/README.md", "docs/sub/a.md", "docs/x.rs"] {
        std::fs::write(dir.path().join(f), "").expect("write");
    }
    let run = |args: &[&str]| {
        Command::new(exe())
            .arg("terdown")
            .args(args)
            .current_dir(dir.path())
            .env("XDG_CONFIG_HOME", dir.path().join("config"))
            .output()
            .expect("run terdown")
    };
    let out = run(&["docs"]);
    assert!(out.status.success(), "{}", out.stderr.to_str_lossy());
    assert_eq!(
        out.stdout.to_str_lossy(),
        "docs/README.md\ndocs/b.md\ndocs/sub/a.md\n"
    );
    let out = run(&["--anchor", "x", "docs"]);
    assert!(!out.status.success());
    assert!(has(&out.stderr, "--anchor needs a file"));
}
