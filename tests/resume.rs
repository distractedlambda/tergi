//! The reports that tell the terminal how to bring tergi back after the
//! terminal restarts (`src/resume.rs`). The main loop sends them, so these
//! tests run the real executable on a pseudo-terminal and play the
//! terminal's part.

use std::ffi::OsStr;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use bstr::{BStr, ByteSlice as _};
use rustix::process::Signal;
use sha2::{Digest as _, Sha256};
use tergi::util::base64;

use crate::common::Scratch;
use crate::common::pty::{Terminal, exe, signal};

/// The token that the tests' terminal gives tergi.
const TOKEN: &str = "a-token-for-the-tests-0123";

fn wait_for_reports(t: &Terminal, n: usize, meanwhile: impl FnMut()) {
    t.wait_for(
        &format!("{n} reports"),
        |out| reports(out).len() >= n,
        meanwhile,
    );
}

/// The bodies of the reports in `out`, without their `mac`, after checking
/// that each `mac` is right.
fn reports(out: &[u8]) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = out;
    while let Some(i) = rest.find(b"\x1b]7577;") {
        rest = &rest[i + 7..];
        let Some(end) = rest.find(b"\x1b\\") else {
            break;
        };
        let report = std::str::from_utf8(&rest[..end]).expect("UTF-8 report");
        let (body, mac) = report.rsplit_once(":mac=").expect("a mac");
        let hash = Sha256::digest(format!("{body}:{TOKEN}").as_bytes());
        let expected: String = hash.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(mac, expected, "the mac of {body}");
        found.push(body.to_owned());
        rest = &rest[end..];
    }
    found
}

/// Check that a report is for `pid` and was made just now, and give the
/// rest of it and its time.
fn parse(report: &str, pid: u32) -> (&str, u64) {
    let mut parts = report.splitn(3, ':');
    assert_eq!(
        parts.next(),
        Some(format!("pid={pid}").as_str()),
        "{report}"
    );
    let time: u64 = parts
        .next()
        .and_then(|t| t.strip_prefix("time="))
        .and_then(|t| t.parse().ok())
        .expect("a time");
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("a clock after 1970")
        .as_secs();
    assert!(now.abs_diff(time) < 60, "{report} at {now}");
    (parts.next().expect("more keys"), time)
}

/// What a report says to run: tergi as we started it, which is `terkit
/// tergi`, and the repository.
fn argv(repo: &Path) -> String {
    argv_of(&[exe().as_os_str(), OsStr::new("tergi")], repo)
}

/// What a report says to run: `program`, then the repository.
fn argv_of(program: &[&OsStr], repo: &Path) -> String {
    let repo = repo.canonicalize().expect("canonicalize");
    let all: Vec<String> = program
        .iter()
        .chain([&repo.as_os_str()])
        .map(|a| base64(a.as_encoded_bytes()))
        .collect();
    format!("argv={}", all.join(","))
}

#[test]
fn reports_until_the_user_quits() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    s.commit_all("first");
    let mut t = Terminal::start(&s, Some(TOKEN));
    let pid = t.pid();
    wait_for_reports(&t, 1, || {});
    let first = reports(&t.output());
    let (rest, time) = parse(&first[0], pid);
    assert_eq!(rest, argv(s.path()));

    // Ctrl+Z stops tergi. Coming back, it reports again, since programs
    // run from the shell in the meantime may have reported in its place.
    t.type_bytes(b"\x1a");
    wait_for_reports(&t, 2, || signal(pid, Signal::CONT));
    let second = reports(&t.output());
    let (rest, later) = parse(&second[1], pid);
    assert_eq!(rest, argv(s.path()));
    assert!(later >= time);

    t.type_bytes(b"q");
    let (status, out) = t.finish();
    assert!(status.success(), "{status}");
    let all = reports(&out);
    assert_eq!(all.len(), 3, "{all:?}");
    let (rest, last) = parse(&all[2], pid);
    assert_eq!(rest, "clear=1");
    assert!(last >= later);
}

/// When the terminal ends, tergi gets SIGHUP. That's when the terminal
/// needs the report, so tergi must not clear it.
#[test]
fn a_hangup_keeps_the_report() {
    let s = Scratch::new();
    let t = Terminal::start(&s, Some(TOKEN));
    wait_for_reports(&t, 1, || {});
    signal(t.pid(), Signal::HUP);
    let pid = t.pid();
    let (_, out) = t.finish();
    let all = reports(&out);
    assert_eq!(all.len(), 1, "{all:?}");
    assert_eq!(parse(&all[0], pid).0, argv(s.path()));
}

#[test]
fn no_reports_without_a_token() {
    let s = Scratch::new();
    let mut t = Terminal::start(&s, None);
    t.wait_for(
        "the alternate screen",
        |out| out.find(b"\x1b[?1049h").is_some(),
        || {},
    );
    t.type_bytes(b"q");
    let (status, out) = t.finish();
    assert!(status.success(), "{status}");
    assert_eq!(out.find(b"\x1b]7577"), None, "{:?}", BStr::new(&out));
}

/// Started through a link named after it, tergi reports the link, which
/// runs it again without naming the tool.
#[test]
fn a_link_reports_itself() {
    let s = Scratch::new();
    let bin = tempfile::tempdir().expect("tempdir");
    let link = bin.path().join("tergi");
    std::os::unix::fs::symlink(exe(), &link).expect("symlink");
    let mut t = Terminal::run(&link, &[], s.path(), Some(TOKEN), |_, _| {}, Vec::new());
    let pid = t.pid();
    wait_for_reports(&t, 1, || {});
    let first = reports(&t.output());
    assert_eq!(
        parse(&first[0], pid).0,
        argv_of(&[link.as_os_str()], s.path())
    );
    t.type_bytes(b"q");
    let (status, _) = t.finish();
    assert!(status.success(), "{status}");
}
