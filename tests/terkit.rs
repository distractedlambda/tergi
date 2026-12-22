//! terkit's own command line, and how it picks a tool (`src/tool.rs`).
//! These run the real executable.

use std::io::ErrorKind;
use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use tergi::tool::Tool;

use crate::common::pty::exe;

fn run(program: &Path, args: &[&str]) -> Output {
    let start = Instant::now();
    loop {
        let out = Command::new(program)
            .args(args)
            .env_remove(tergi::resume::TOKEN)
            .output();
        match out {
            // A copy of terkit that was just written can't run while a
            // process that another test forks still has it open, until
            // that process runs its own program.
            Err(e)
                if e.kind() == ErrorKind::ExecutableFileBusy
                    && start.elapsed() < Duration::from_secs(10) =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            out => return out.expect("run terkit"),
        }
    }
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn help_lists_the_tools() {
    let out = run(&exe(), &["--help"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let help = stdout(&out);
    assert!(help.contains("terkit <TOOL> [ARGS]..."), "{help}");
    let tools = help.split("Tools:\n").nth(1).expect("a list of tools");
    for tool in Tool::ALL {
        let line = tools
            .lines()
            .find(|l| l.trim_start().starts_with(tool.name()));
        assert!(line.is_some_and(|l| l.ends_with(tool.about())), "{help}");
    }
    // Without arguments, terkit shows the help, but as a mistake.
    let out = run(&exe(), &[]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("Tools:"), "{}", stderr(&out));
    let out = run(&exe(), &["--version"]);
    assert!(out.status.success());
    assert_eq!(
        stdout(&out),
        format!("terkit {}\n", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn unknown_tools_fail() {
    let out = run(&exe(), &["tergl", "a"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        stderr(&out).contains("there's no tool called 'tergl'"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn tools_run_by_argument_and_by_name() {
    let out = run(&exe(), &["tergi", "--version"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        stdout(&out),
        format!("tergi {}\n", env!("CARGO_PKG_VERSION"))
    );
    // The tool's help names it the way it was started.
    let out = run(&exe(), &["tergi", "--help"]);
    assert!(
        stdout(&out).contains("Usage: terkit tergi [PATH]"),
        "{}",
        stdout(&out)
    );

    let dir = tempfile::tempdir().expect("tempdir");
    let link = dir.path().join("tergi");
    std::os::unix::fs::symlink(exe(), &link).expect("symlink");
    let out = run(&link, &["--help"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        stdout(&out).contains("Usage: tergi [PATH]"),
        "{}",
        stdout(&out)
    );
    let link = dir.path().join("terdown");
    std::os::unix::fs::symlink(exe(), &link).expect("symlink");
    let out = run(&link, &["--help"]);
    assert!(
        stdout(&out).contains("Usage: terdown [OPTIONS] [FILE]"),
        "{}",
        stdout(&out)
    );
    let link = dir.path().join("terdiff");
    std::os::unix::fs::symlink(exe(), &link).expect("symlink");
    let out = run(&link, &["--help"]);
    assert!(
        stdout(&out).contains("Usage: terdiff [OPTIONS] <OLD> <NEW>"),
        "{}",
        stdout(&out)
    );
    let link = dir.path().join("tess");
    std::os::unix::fs::symlink(exe(), &link).expect("symlink");
    let out = run(&link, &["--help"]);
    assert!(
        stdout(&out).contains("Usage: tess [OPTIONS] [FILE]"),
        "{}",
        stdout(&out)
    );
    let link = dir.path().join("tergi");
    // Errors name the tool.
    let nothing = dir.path().join("nothing");
    let nothing = nothing.to_str().expect("UTF-8");
    let out = run(&link, &[nothing]);
    assert!(!out.status.success());
    assert!(stderr(&out).starts_with("tergi: "), "{}", stderr(&out));
    // terdiff checks its paths before it takes the terminal.
    let out = run(&exe(), &["terdiff", "/dev/null", nothing]);
    assert!(!out.status.success());
    assert_eq!(stderr(&out), format!("terdiff: {nothing} doesn't exist\n"));
}

#[test]
fn install_makes_links() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).expect("mkdir");
    let out = run(&exe(), &["--install", bin.to_str().expect("UTF-8")]);
    assert!(out.status.success(), "{}", stderr(&out));
    let link = bin.join("tergi");
    let links: String = Tool::ALL
        .iter()
        .map(|t| format!("{}\n", bin.join(t.name()).display()))
        .collect();
    assert_eq!(stdout(&out), links);
    let target = std::fs::read_link(&link).expect("a link");
    assert_eq!(target, exe().canonicalize().expect("canonicalize"));
    let out = run(&link, &["--version"]);
    assert!(stdout(&out).starts_with("tergi "), "{}", stdout(&out));

    // Next to terkit, a link names it without its folder, so the two can
    // move together.
    let copy = dir.path().join("terkit");
    std::fs::copy(exe(), &copy).expect("copy terkit");
    let out = run(&copy, &["--install"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let target = std::fs::read_link(dir.path().join("tergi")).expect("a link");
    assert_eq!(target, Path::new("terkit"));

    // A file that isn't a link stays.
    std::fs::remove_file(&link).expect("remove");
    std::fs::write(&link, "mine").expect("write");
    let out = run(&exe(), &["--install", bin.to_str().expect("UTF-8")]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("isn't a link"), "{}", stderr(&out));
    assert_eq!(std::fs::read_to_string(&link).expect("read"), "mine");
}
