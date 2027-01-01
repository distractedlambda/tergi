//! tess, run as the real executable on a pseudo-terminal (`src/tess/`):
//! it shows a file in its language and follows changes to it, shows a
//! pipe's text as it comes, searches, tells the terminal how to bring it
//! back, and copies its input when its output isn't a terminal.

use std::path::Path;
use std::process::Command;

use bstr::ByteSlice as _;
use ratatui::style::Color;
use tergi::highlight::Kind;
use tergi::theme::Theme;
use tergi::util::base64;

use crate::common::pty::{Terminal, exe, has, reports};

const TOKEN: &str = "a-token-for-tess";

/// Start `terkit tess <args>` in `dir`.
fn tess(dir: &Path, args: &[&str], token: Option<&str>) -> Terminal {
    let mut all = vec!["tess"];
    all.extend(args);
    Terminal::tool(&all, dir, token)
}

/// The text color that the terminal was last told to use before the
/// first `text` in `out`. Crossterm sets it along with the background, as
/// in `ESC [ 38;2;R;G;B;48;2;R;G;B m`.
fn color_of(out: &[u8], text: &str) -> Option<Color> {
    let at = out.find(text.as_bytes())?;
    let start = out[..at].rfind(b"\x1b[38;2;")? + 7;
    let end = start + out[start..].find(b"m")?;
    let rgb: Vec<u8> = out[start..end]
        .split_str(";")
        .take(3)
        .map(|n| n.to_str().ok()?.parse().ok())
        .collect::<Option<_>>()?;
    match rgb[..] {
        [r, g, b] => Some(Color::Rgb(r, g, b)),
        _ => None,
    }
}

#[test]
fn shows_a_file_in_its_language_and_follows_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("main.rs");
    std::fs::write(&file, "fn main() {}\n").expect("write");
    let mut t = tess(dir.path(), &["main.rs"], None);
    // The screen only gets what changed, and colors come between the
    // words, so this looks for single words.
    t.wait_for(
        "the file",
        |out| has(out, "main") && has(out, "Rust"),
        || {},
    );
    let out = t.output();
    // tess takes the mouse, in SGR's encoding.
    assert!(has(&out, "\x1b[?1000h") && has(&out, "\x1b[?1006h"));
    assert!(has(&out, "main.rs"), "the bar names the file");
    let theme = Theme::named(Theme::DEFAULT).expect("the default theme");
    let keyword = theme.syntax_colors(false).color(Kind::Keyword, "fn");
    assert_eq!(color_of(&out, "fn"), keyword);

    // Editors often save by writing another file and renaming it.
    let tmp = dir.path().join(".main.rs.tmp");
    std::fs::write(&tmp, "fn main() {}\nfn other() {}\n").expect("write");
    std::fs::rename(&tmp, &file).expect("rename");
    t.wait_for("the new text", |out| has(out, "other"), || {});

    t.type_bytes(b"q");
    let (status, out) = t.finish();
    assert!(status.success(), "{status}");
    assert!(has(&out, "\x1b[?1000l"), "the mouse is given back");
}

/// A Perl script that runs a command in a session of its own, with
/// standard output as the session's terminal. Its first argument is
/// `TIOCSCTTY`, and the rest are the command. `setsid -c` does the same,
/// but macOS doesn't have it.
const IN_A_SESSION: &str = "use POSIX; \
    my $tiocsctty = shift; \
    POSIX::setsid() > 0 or die \"setsid: $!\"; \
    ioctl(STDOUT, $tiocsctty + 0, 0) or die \"TIOCSCTTY: $!\"; \
    exec @ARGV or die \"exec: $!\";";

/// The `ioctl` that makes a terminal the session's own.
const TIOCSCTTY: &str = if cfg!(target_os = "macos") {
    // `_IO('t', 97)`
    "536900705"
} else {
    "21518"
};

/// A pipe, as a shell makes one, shows as it comes. The pipe is standard
/// input, so the keys come from `/dev/tty`, which is only there for a
/// process whose session has the pseudo-terminal as its terminal. On
/// macOS they come from standard output (`design/terminal-input.md`), but
/// crossterm still turns on raw mode through `/dev/tty`.
#[test]
fn shows_a_pipe_as_it_comes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let script = "{ echo 'the first line'; \
                  while [ ! -e go ]; do sleep 0.02; done; \
                  echo 'the second line'; } | \"$0\" tess";
    let exe = exe();
    let mut t = Terminal::run(
        Path::new("perl"),
        &[
            "-e",
            IN_A_SESSION,
            TIOCSCTTY,
            "sh",
            "-c",
            script,
            exe.to_str().expect("UTF-8"),
        ],
        dir.path(),
        None,
        |_: &mut Command, _: &Path| {},
        Vec::new(),
    );
    // The screen only gets what changed, so this looks for single words.
    t.wait_for("the first line", |out| has(out, "first"), || {});
    let out = t.output();
    assert!(!has(&out, "second"));
    assert!(has(&out, "standard input"));
    std::fs::write(dir.path().join("go"), "").expect("write");
    t.wait_for("the second line", |out| has(out, "second"), || {});
    t.type_bytes(b"q");
    let (status, _) = t.finish();
    assert!(status.success(), "{status}");
}

#[test]
fn searches_and_numbers_the_lines() {
    let dir = tempfile::tempdir().expect("tempdir");
    let text: String = (0..100)
        .map(|i| match i {
            70 => format!("Line {i} has a needle in it.\n"),
            _ => format!("Line {i} has some words in it.\n"),
        })
        .collect();
    std::fs::write(dir.path().join("words.txt"), text).expect("write");
    let mut t = tess(dir.path(), &["words.txt"], None);
    t.wait_for("the text", |out| has(out, "Line 0 "), || {});
    assert!(!has(&t.output(), "Line 70"));
    t.type_bytes(b"/Needle");
    t.wait_for("no matches", |out| has(out, "No matches"), || {});
    // Backspace, as terminals send it, and Enter. The screen only gets
    // what changed, so this looks for the line's number, the match drawn
    // in reverse, and the file's name back in the bar.
    let start = t.output().len();
    t.type_bytes(b"\x7f\x7f\x7f\x7f\x7f\x7fneedle\r");
    t.wait_for(
        "the match",
        |out| {
            let new = &out[start..];
            has(new, "70") && has(new, "\x1b[7m") && has(new, "words.txt")
        },
        || {},
    );
    let start = t.output().len();
    t.type_bytes(b"#");
    // The view put the match in the middle, so lines 57 to 85 show, and
    // the last one's number isn't in any line's text.
    t.wait_for("line numbers", |out| has(&out[start..], " 85"), || {});
    t.type_bytes(b"q");
    let (status, _) = t.finish();
    assert!(status.success(), "{status}");
}

#[test]
fn scrolls_while_a_drag_is_held_on_the_bar() {
    let dir = tempfile::tempdir().expect("tempdir");
    let text: String = (100..200).map(|i| format!("line{i}\n")).collect();
    std::fs::write(dir.path().join("lines.txt"), text).expect("write");
    let mut t = tess(dir.path(), &["lines.txt"], None);
    t.wait_for("the text", |out| has(out, "line100"), || {});
    // Down on the third line, and then one move onto the bar. The mouse
    // stays there until the end of the text shows.
    t.type_bytes(b"\x1b[<0;2;3M\x1b[<32;8;30M");
    t.wait_for("the last line", |out| has(out, "Bot"), || {});
    t.type_bytes(b"\x1b[<0;8;30m");
    let all: Vec<String> = (102..200).map(|i| format!("line{i}")).collect();
    let copy = format!("\x1b]52;c;{}\x07", base64(all.join("\n").as_bytes()));
    t.wait_for("the copy", |out| has(out, &copy), || {});
    t.type_bytes(b"q");
    let (status, _) = t.finish();
    assert!(status.success(), "{status}");
}

#[test]
fn reports_the_file_by_its_full_path() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("notes"), "Text.\n").expect("write");
    let mut t = tess(dir.path(), &["-N", "--lang", "md", "notes"], Some(TOKEN));
    t.wait_for("a report", |out| !reports(out, TOKEN).is_empty(), || {});
    t.wait_for("the language", |out| has(out, "Markdown"), || {});
    let report = reports(&t.output(), TOKEN).remove(0);
    // tess makes the path absolute from the folder it runs in, which on
    // macOS is the temporary folder after its links.
    let file = dir
        .path()
        .canonicalize()
        .expect("canonicalize")
        .join("notes");
    let argv = [
        exe().as_os_str().as_encoded_bytes(),
        b"tess",
        b"--line-numbers",
        b"--lang=md",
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
fn copies_its_input_into_a_pipe() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("a.rs");
    let text = b"fn main() {}\n\tlet x = 1;\r\nnot UTF-8: \xff\n";
    std::fs::write(&file, text).expect("write");
    let run = |args: &[&str], stdin: std::process::Stdio| {
        Command::new(exe())
            .arg("tess")
            .args(args)
            .stdin(stdin)
            .current_dir(dir.path())
            .env("XDG_CONFIG_HOME", dir.path().join("config"))
            .output()
            .expect("run tess")
    };
    let out = run(
        &[file.to_str().expect("UTF-8")],
        std::process::Stdio::null(),
    );
    assert!(out.status.success(), "{}", out.stderr.to_str_lossy());
    assert_eq!(out.stdout, text);
    let out = run(
        &["-l", "rust"],
        std::fs::File::open(&file).expect("open").into(),
    );
    assert!(out.status.success(), "{}", out.stderr.to_str_lossy());
    assert_eq!(out.stdout, text);
    // Its errors come before it would take the terminal.
    let out = run(&["-l", "cobol"], std::process::Stdio::null());
    assert_eq!(out.status.code(), Some(2));
    assert!(
        out.stderr
            .to_str_lossy()
            .contains("no colors for that language"),
        "{}",
        out.stderr.to_str_lossy()
    );
    let out = run(&["nothing"], std::process::Stdio::null());
    assert!(!out.status.success());
    assert!(
        out.stderr
            .to_str_lossy()
            .starts_with("tess: could not read nothing"),
        "{}",
        out.stderr.to_str_lossy()
    );
}
