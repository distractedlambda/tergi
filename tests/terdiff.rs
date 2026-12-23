//! terdiff, run as the real executable on a pseudo-terminal
//! (`src/terdiff/`): it draws the differences, follows changes to the
//! files, names them in the title, tells the terminal how to bring it
//! back, and quits.

use std::path::Path;
use std::process::Command;

use crossterm::event::KeyCode;
use tergi::app::cmd::{Cmd, Context, Overlay};
use tergi::app::doc::{Row, Section};
use tergi::app::input::Target;
use tergi::app::{Focus, Suspend};
use tergi::git::diff::DEFAULT_LINE_LIMIT;
use tergi::terdiff::allows;
use tergi::util::base64;

use crate::common::pty::{Terminal, exe, has};
use crate::common::ui::Ui;

const TOKEN: &str = "a-token-for-terdiff";

/// Start `terkit terdiff <args>` in `dir`.
fn terdiff(dir: &Path, args: &[&str], token: Option<&str>) -> Terminal {
    let mut all = vec!["terdiff"];
    all.extend(args);
    Terminal::tool(&all, dir, token)
}

#[test]
fn shows_the_differences_and_follows_the_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    let d = dir.path();
    std::fs::write(d.join("old.txt"), "one\ntwo\nthree\n").expect("write");
    std::fs::write(d.join("new.txt"), "one\n2\nthree\n").expect("write");
    let mut t = terdiff(d, &["old.txt", "new.txt"], Some(TOKEN));
    t.wait_for("the files", |out| has(out, "old.txt → new.txt"), || {});
    let out = t.output();
    assert!(
        has(&out, "\x1b]0;terdiff: old.txt → new.txt\x1b\\"),
        "the title"
    );
    // The terminal learns to compare the same files again, by their full
    // paths, which on macOS are the temporary folder's after its links.
    let real = d.canonicalize().expect("canonicalize");
    let argv = [
        exe().as_os_str().as_encoded_bytes(),
        b"terdiff",
        real.join("old.txt").as_os_str().as_encoded_bytes(),
        real.join("new.txt").as_os_str().as_encoded_bytes(),
    ]
    .map(base64)
    .join(",");
    assert!(has(&out, &format!(":argv={argv}:")), "the report");

    // Editors often save by writing another file and renaming it.
    let tmp = d.join(".new.txt.tmp");
    std::fs::write(&tmp, "one\n2\nthree\nfour\n").expect("write");
    std::fs::rename(&tmp, d.join("new.txt")).expect("rename");
    t.wait_for("the new line", |out| has(out, "four"), || {});

    t.type_bytes(b"q");
    let (status, out) = t.finish();
    assert!(status.success(), "{status}");
    assert!(has(&out, ":clear=1:"), "quitting clears the report");
    assert!(has(&out, "\x1b[?1000l"), "the mouse is given back");
}

#[test]
fn compares_folders_and_standard_input() {
    let dir = tempfile::tempdir().expect("tempdir");
    let d = dir.path();
    for (path, text) in [
        ("a/same.txt", "same\n"),
        ("b/same.txt", "same\n"),
        ("a/src/lib.rs", "fn old() {}\n"),
        ("b/src/lib.rs", "fn new() {}\n"),
        ("b/added.txt", "added\n"),
    ] {
        let path = d.join(path);
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("mkdir");
        std::fs::write(path, text).expect("write");
    }
    let mut t = terdiff(d, &["a", "b"], None);
    t.wait_for(
        "the files",
        |out| has(out, "added.txt") && has(out, "src/lib.rs") && has(out, "2 files"),
        || {},
    );
    assert!(!has(&t.output(), "same.txt"), "files that are the same");
    t.type_bytes(b"q");
    let (status, _) = t.finish();
    assert!(status.success(), "{status}");

    // A pipe, as from the shell's `<(...)`, is read once, and the
    // terminal can't start it again.
    let fifo = d.join("fifo");
    let made = Command::new("mkfifo").arg(&fifo).status().expect("mkfifo");
    assert!(made.success());
    let writer = std::thread::spawn(move || {
        std::fs::write(fifo, "fn old() {}\n").expect("write the pipe");
    });
    let mut t = terdiff(
        d,
        &["--label", "before.rs", "fifo", "b/src/lib.rs"],
        Some(TOKEN),
    );
    t.wait_for(
        "the file",
        |out| has(out, "before.rs → b/src/lib.rs"),
        || {},
    );
    writer.join().expect("the writer");
    assert!(has(&t.output(), ":clear=1:"), "nothing to start again");
    t.type_bytes(b"q");
    let (status, _) = t.finish();
    assert!(status.success(), "{status}");
}

// The rest drive the App as terdiff, as `tests/ui.rs` drives it as
// tergi.

/// A folder with these files in it.
fn folder(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    for (path, text) in files {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("mkdir");
        std::fs::write(path, text).expect("write");
    }
    dir
}

fn paths(u: &Ui) -> Vec<String> {
    u.app
        .section_files(Section::Commit)
        .iter()
        .map(|f| f.path().to_string())
        .collect()
}

#[test]
fn the_pane_is_the_whole_window() {
    let dir = folder(&[("a/x.txt", "1\n"), ("b/x.txt", "2\n"), ("b/y.txt", "y\n")]);
    let d = dir.path();
    let mut u = Ui::terdiff(&d.join("a"), &d.join("b"));
    assert_eq!(paths(&u), ["x.txt", "y.txt"]);
    assert_eq!(u.app.focus, Focus::Detail);
    assert!(u.screen().contains("2 files  +2 −1"), "{}", u.screen());
    let others = |t: &Target| {
        matches!(
            t,
            Target::HistoryRow(_) | Target::SidebarRow(_) | Target::Splitter(_)
        )
    };
    assert!(!u.app.hits.iter().any(|(_, t)| others(t)));
    assert_eq!(u.app.areas.detail_frame, u.app.areas.body);

    // The keys that would go to another pane, or to the repository, do
    // nothing.
    for code in [
        KeyCode::Char('h'),
        KeyCode::Left,
        KeyCode::Esc,
        KeyCode::Tab,
        KeyCode::Char('1'),
        KeyCode::Char(','),
        KeyCode::Char('@'),
    ] {
        u.key(code);
        assert_eq!(u.app.focus, Focus::Detail, "{code:?}");
        assert!(u.app.overlays.is_empty(), "{code:?}");
    }
    // Neither the help nor a right-click offers anything else.
    for open in [KeyCode::Char('?'), KeyCode::Char('.')] {
        u.key(open);
        let Some(Overlay::Menu(m)) = u.app.overlays.last() else {
            panic!("no menu\n{}", u.screen());
        };
        assert!(m.items.iter().all(|a| allows(&a.cmd)), "{:?}", m.items);
        u.key(KeyCode::Esc);
    }
    // Lines can't be picked, since nothing acts on them.
    u.key(KeyCode::Char('l'));
    u.key(KeyCode::Char('l'));
    u.key(KeyCode::Char('v'));
    assert_eq!(u.app.detail.anchor, None);
}

#[test]
fn long_names_leave_room_for_the_counts() {
    let deep = "a-folder-with-a-long-name/".repeat(5);
    let (old, new) = (format!("{deep}old"), format!("{deep}new"));
    let dir = folder(&[
        (&format!("{old}/x.txt"), "1\n"),
        (&format!("{new}/x.txt"), "2\n"),
        (&format!("{new}/y.txt"), "y\n"),
    ]);
    let d = dir.path();
    let u = Ui::terdiff(&d.join(&old), &d.join(&new));
    let screen = u.screen();
    let bar = screen.lines().next().expect("the top bar");
    // Both names are cut from the start.
    assert!(bar.starts_with(" …"), "{bar}");
    assert!(bar.contains("name/old → …"), "{bar}");
    assert!(bar.contains("name/new   2 files  +2 −1"), "{bar}");
}

#[test]
fn changes_load_again_and_keep_the_pane_as_it_was() {
    let dir = folder(&[
        ("a/one.txt", "1\n"),
        ("b/one.txt", "one\n"),
        ("a/two.txt", "2\n"),
        ("b/two.txt", "two\n"),
    ]);
    let d = dir.path();
    let mut u = Ui::terdiff(&d.join("a"), &d.join("b"));
    // Fold the first file, and go to the second.
    u.key(KeyCode::Char(' '));
    u.key(KeyCode::Char('j'));
    let at = |u: &Ui| u.app.detail.rows.get(u.app.detail.cursor).cloned();
    assert_eq!(
        at(&u),
        Some(Row::File {
            sec: Section::Commit,
            file: 1
        })
    );
    std::fs::write(d.join("b/added.txt"), "new\n").expect("write");
    u.wait("the new file", |u| paths(u).len() == 3);
    assert!(
        u.app
            .detail
            .collapsed
            .contains(&(Section::Commit, "one.txt".into())),
        "the fold stays"
    );
    // The cursor stays on its file, which moved down a row.
    assert_eq!(
        at(&u),
        Some(Row::File {
            sec: Section::Commit,
            file: 2
        })
    );
    // A file that goes back to how it was leaves.
    std::fs::write(d.join("b/two.txt"), "2\n").expect("write");
    u.wait("two.txt to go", |u| paths(u) == ["added.txt", "one.txt"]);
    std::fs::write(d.join("b/one.txt"), "1\n").expect("write");
    std::fs::remove_file(d.join("b/added.txt")).expect("remove");
    u.wait("no differences", |u| u.screen().contains("No differences"));
}

#[test]
fn large_diffs_show_in_full_once_asked() {
    let lines = |n: usize, word: &str| (0..n).map(|i| format!("{word} {i}\n")).collect::<String>();
    let big = DEFAULT_LINE_LIMIT;
    let dir = folder(&[
        ("a/big.txt", &lines(big, "old")),
        ("b/big.txt", &lines(big, "new")),
    ]);
    let d = dir.path();
    let mut u = Ui::terdiff(&d.join("a/big.txt"), &d.join("b/big.txt"));
    let large = |u: &Ui| u.app.section_files(Section::Commit)[0].too_large;
    assert!(large(&u));
    u.key(KeyCode::Char('l'));
    assert!(matches!(at_cursor(&u), Some(Row::Notice { .. })));
    u.key(KeyCode::Enter);
    u.wait("the whole diff", |u| !large(u));
    // It stays whole when the files change.
    std::fs::write(d.join("b/big.txt"), lines(big, "newer")).expect("write");
    u.wait("the changed file", |u| {
        u.app
            .detail
            .commit
            .as_ref()
            .and_then(|c| c.texts[0].new.clone())
            .is_some_and(|t| t.starts_with("newer"))
    });
    assert!(!large(&u));
}

fn at_cursor(u: &Ui) -> Option<Row> {
    u.app.detail.rows.get(u.app.detail.cursor).cloned()
}

#[test]
fn the_editor_opens_the_new_side() {
    let dir = folder(&[
        ("a/src/x.rs", "1\n"),
        ("b/src/x.rs", "2\n"),
        ("a/gone.rs", "\n"),
    ]);
    let d = dir.path();
    let mut u = Ui::terdiff(&d.join("a"), &d.join("b"));
    assert_eq!(paths(&u), ["gone.rs", "src/x.rs"]);
    // A deleted file has nothing to open.
    let opens = |u: &Ui| {
        u.app
            .actions(Context::Detail)
            .iter()
            .any(|a| matches!(a.cmd, Cmd::OpenInEditor(_)))
    };
    assert!(!opens(&u));
    u.key(KeyCode::Char('j'));
    assert!(opens(&u));
    u.dot('o');
    match &u.app.suspend {
        Some(Suspend::Edit(file)) => assert_eq!(file, &d.join("b/src/x.rs")),
        _ => panic!("the editor didn't open"),
    }
}
