//! The reports that tell the terminal how to bring tergi back after the
//! terminal restarts (`src/resume.rs`). The main loop sends them, so these
//! tests run the real executable on a pseudo-terminal and play the
//! terminal's part.

use std::fs::File;
use std::io::{ErrorKind, Read as _, Write as _};
use std::path::Path;
use std::process::{Child, Command, ExitStatus};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bstr::{BStr, ByteSlice as _};
use rustix::process::{Pid, Signal, kill_process};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{Winsize, tcsetwinsize};
use sha2::{Digest as _, Sha256};
use tergi::resume;
use tergi::util::base64;

use crate::common::Scratch;

/// The token that the tests' terminal gives tergi.
const TOKEN: &str = "a-token-for-the-tests-0123";

const TIMEOUT: Duration = Duration::from_secs(30);

/// What tergi asks the terminal while it sets it up, and what we answer.
/// crossterm asks for the terminal's attributes to find out whether it has
/// the kitty keyboard protocol, and ratatui asks where the cursor is.
const ANSWERS: [(&[u8], &[u8]); 2] = [(b"\x1b[c", b"\x1b[?62c"), (b"\x1b[6n", b"\x1b[1;1R")];

/// tergi, running on a pseudo-terminal that we hold the other end of.
struct Terminal {
    child: Child,
    input: File,
    /// Everything tergi has written so far.
    output: Arc<Mutex<Vec<u8>>>,
    /// Gets a message once tergi's output has ended.
    ended: mpsc::Receiver<()>,
    /// Where tergi keeps its config and state, so that it doesn't use the
    /// user's.
    _home: tempfile::TempDir,
}

impl Terminal {
    /// Start tergi in `repo`, with `token` as the terminal's token.
    fn start(repo: &Scratch, token: Option<&str>) -> Terminal {
        let master = File::from(openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).expect("openpt"));
        grantpt(&master).expect("grantpt");
        unlockpt(&master).expect("unlockpt");
        let size = Winsize {
            ws_row: 30,
            ws_col: 100,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        tcsetwinsize(&master, size).expect("set the window size");
        let name = ptsname(&master, Vec::new()).expect("ptsname");
        let slave = File::options()
            .read(true)
            .write(true)
            .open(name.to_str().expect("UTF-8 name"))
            .expect("open the pseudo-terminal");

        let home = tempfile::tempdir().expect("tempdir");
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tergi"));
        cmd.current_dir(repo.path())
            .env("TERM", "xterm-256color")
            .env("XDG_CONFIG_HOME", home.path().join("config"))
            .env("XDG_DATA_HOME", home.path().join("data"))
            .stdin(slave.try_clone().expect("dup"))
            .stdout(slave.try_clone().expect("dup"))
            .stderr(slave);
        match token {
            Some(token) => cmd.env(resume::TOKEN, token),
            // The terminal running the tests may have given us its token.
            None => cmd.env_remove(resume::TOKEN),
        };
        let child = cmd.spawn().expect("start tergi");
        // Let go of our copies of the pseudo-terminal, so that reading the
        // other end fails once tergi exits.
        drop(cmd);

        let output = Arc::new(Mutex::new(Vec::new()));
        let (done, ended) = mpsc::channel();
        let mut reader = master.try_clone().expect("dup");
        let mut answers = master.try_clone().expect("dup");
        let out = Arc::clone(&output);
        std::thread::spawn(move || {
            let mut buf = [0; 4096];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        for (question, answer) in ANSWERS {
                            if buf[..n].find(question).is_some() {
                                let _ = answers.write_all(answer);
                            }
                        }
                        out.lock().expect("lock").extend_from_slice(&buf[..n]);
                    }
                    Err(e) if e.kind() == ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
            let _ = done.send(());
        });
        Terminal {
            child,
            input: master,
            output,
            ended,
            _home: home,
        }
    }

    fn pid(&self) -> u32 {
        self.child.id()
    }

    fn output(&self) -> Vec<u8> {
        self.output.lock().expect("lock").clone()
    }

    fn type_bytes(&mut self, bytes: &[u8]) {
        self.input.write_all(bytes).expect("write to tergi");
    }

    /// Wait until tergi's output passes `test`, doing `meanwhile` each time
    /// it doesn't.
    fn wait_for(&self, what: &str, test: impl Fn(&[u8]) -> bool, mut meanwhile: impl FnMut()) {
        let start = Instant::now();
        while !test(&self.output()) {
            assert!(
                start.elapsed() < TIMEOUT,
                "timed out waiting for {what}; tergi wrote {:?}",
                BStr::new(&self.output())
            );
            meanwhile();
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn wait_for_reports(&self, n: usize, meanwhile: impl FnMut()) {
        self.wait_for(
            &format!("{n} reports"),
            |out| reports(out).len() >= n,
            meanwhile,
        );
    }

    /// Wait for tergi to exit, and give everything it wrote.
    fn finish(mut self) -> (ExitStatus, Vec<u8>) {
        let start = Instant::now();
        let status = loop {
            if let Some(status) = self.child.try_wait().expect("wait for tergi") {
                break status;
            }
            assert!(
                start.elapsed() < TIMEOUT,
                "tergi didn't exit; it wrote {:?}",
                BStr::new(&self.output())
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        let _ = self.ended.recv_timeout(TIMEOUT);
        (status, self.output())
    }
}

fn signal(pid: u32, signal: Signal) {
    let pid = Pid::from_raw(pid.try_into().expect("pid")).expect("pid");
    kill_process(pid, signal).expect("send a signal to tergi");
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

/// What a report says to run: tergi as we started it, and the repository.
fn argv(repo: &Path) -> String {
    let repo = repo.canonicalize().expect("canonicalize");
    let exe = env!("CARGO_BIN_EXE_tergi");
    format!(
        "argv={},{}",
        base64(exe.as_bytes()),
        base64(repo.as_os_str().as_encoded_bytes())
    )
}

#[test]
fn reports_until_the_user_quits() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    s.commit_all("first");
    let mut t = Terminal::start(&s, Some(TOKEN));
    let pid = t.pid();
    t.wait_for_reports(1, || {});
    let first = reports(&t.output());
    let (rest, time) = parse(&first[0], pid);
    assert_eq!(rest, argv(s.path()));

    // Ctrl+Z stops tergi. Coming back, it reports again, since programs
    // run from the shell in the meantime may have reported in its place.
    t.type_bytes(b"\x1a");
    t.wait_for_reports(2, || signal(pid, Signal::CONT));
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
    t.wait_for_reports(1, || {});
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
