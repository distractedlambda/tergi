//! Running terkit's tools on a pseudo-terminal, for tests of what they
//! write to the terminal outside of drawing, such as the title and the
//! reports. The test holds the other end and plays the terminal.

use std::fs::File;
use std::io::{ErrorKind, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use bstr::{BStr, ByteSlice as _};
use rustix::process::{Pid, Signal, kill_process};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{Winsize, tcsetwinsize};
use sha2::{Digest as _, Sha256};
use tergi::resume;

use super::Scratch;

pub const TIMEOUT: Duration = Duration::from_secs(30);

/// The executable that has the tools in it.
pub fn exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_terkit"))
}

/// The last question in each query that tergi sends the terminal
/// (`terminal::query`), for the terminal's attributes (DA1), and our
/// answer to it.
const LAST_QUESTION: (&[u8], &[u8]) = (b"\x1b[c", b"\x1b[?62c");

/// tergi, running on a pseudo-terminal that we hold the other end of.
pub struct Terminal {
    child: Child,
    input: File,
    /// Everything tergi has written so far.
    output: Arc<Mutex<Vec<u8>>>,
    /// Gets a message once tergi's output has ended.
    ended: mpsc::Receiver<()>,
    /// What we answer to the other questions of a query.
    answers: Arc<Mutex<Vec<u8>>>,
    /// Where tergi keeps its config and state, so that it doesn't use the
    /// user's.
    _home: tempfile::TempDir,
}

impl Terminal {
    /// Start tergi in `repo`, with `token` as the terminal's token.
    pub fn start(repo: &Scratch, token: Option<&str>) -> Terminal {
        Terminal::start_with(repo, token, |_, _| {})
    }

    /// Start tergi as `start` does, after `setup` has changed its command,
    /// for example to set a variable. `setup` also gets the folder that
    /// tergi takes as `XDG_CONFIG_HOME`, to write a config file in.
    pub fn start_with(
        repo: &Scratch,
        token: Option<&str>,
        setup: impl FnOnce(&mut Command, &Path),
    ) -> Terminal {
        Terminal::start_answering(repo, token, setup, Vec::new())
    }

    /// Start tergi as `start_with` does, with `answers` as the answers to
    /// the questions of a query before the last one, such as OSC answers
    /// with colors. Without any, we only answer the last question, as a
    /// terminal does that has neither colors to report nor the kitty
    /// keyboard protocol.
    pub fn start_answering(
        repo: &Scratch,
        token: Option<&str>,
        setup: impl FnOnce(&mut Command, &Path),
        answers: Vec<u8>,
    ) -> Terminal {
        Terminal::run(&exe(), &["tergi"], repo.path(), token, setup, answers)
    }

    /// Run terkit with `args`, a tool's name and its arguments, in `dir`.
    pub fn tool(args: &[&str], dir: &Path, token: Option<&str>) -> Terminal {
        Terminal::run(&exe(), args, dir, token, |_, _| {}, Vec::new())
    }

    /// Run `program` with `args` in `dir`, as `start_answering` runs
    /// tergi.
    pub fn run(
        program: &Path,
        args: &[&str],
        dir: &Path,
        token: Option<&str>,
        setup: impl FnOnce(&mut Command, &Path),
        answers: Vec<u8>,
    ) -> Terminal {
        let manager = File::from(openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).expect("openpt"));
        grantpt(&manager).expect("grantpt");
        unlockpt(&manager).expect("unlockpt");
        let name = ptsname(&manager, Vec::new()).expect("ptsname");
        let subsidiary = File::options()
            .read(true)
            .write(true)
            .open(name.to_str().expect("UTF-8 name"))
            .expect("open the pseudo-terminal");
        // Set the size on the subsidiary once it is open, as `openpty(3)`
        // does. macOS doesn't let the manager set it before the
        // subsidiary is open (`ENOTTY`), and opening the subsidiary the
        // first time clears it.
        let size = Winsize {
            ws_row: 30,
            ws_col: 100,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        tcsetwinsize(&subsidiary, size).expect("set the window size");

        let home = tempfile::tempdir().expect("tempdir");
        let mut cmd = Command::new(program);
        cmd.args(args)
            .current_dir(dir)
            .env("TERM", "xterm-256color")
            .env("XDG_CONFIG_HOME", home.path().join("config"))
            .env("XDG_DATA_HOME", home.path().join("data"))
            .stdin(subsidiary.try_clone().expect("dup"))
            .stdout(subsidiary.try_clone().expect("dup"))
            .stderr(subsidiary);
        match token {
            Some(token) => cmd.env(resume::TOKEN, token),
            // The terminal running the tests may have given us its token.
            None => cmd.env_remove(resume::TOKEN),
        };
        // tergi treats some terminals differently, and it shouldn't take
        // the one that runs the tests for one of those. In Rex, terdown
        // would open panes in it.
        for var in ["TERM_PROGRAM", "REX_BLOCK", "REX_BIN_DIR", "REX_SERVER"] {
            cmd.env_remove(var);
        }
        setup(&mut cmd, &home.path().join("config"));
        let child = cmd.spawn().expect("start tergi");
        // Let go of our copies of the pseudo-terminal, so that reading the
        // other end stops once tergi exits. On Linux the read fails with
        // `EIO`, and on macOS it reads nothing, as at the end of a file.
        drop(cmd);

        let output = Arc::new(Mutex::new(Vec::new()));
        let answers = Arc::new(Mutex::new(answers));
        let (done, ended) = mpsc::channel();
        let mut reader = manager.try_clone().expect("dup");
        let mut writer = manager.try_clone().expect("dup");
        let out = Arc::clone(&output);
        let answer = Arc::clone(&answers);
        std::thread::spawn(move || {
            let mut buf = [0; 4096];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let (question, last) = LAST_QUESTION;
                        if buf[..n].find(question).is_some() {
                            let mut all = answer.lock().expect("lock").clone();
                            all.extend_from_slice(last);
                            let _ = writer.write_all(&all);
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
            input: manager,
            output,
            ended,
            answers,
            _home: home,
        }
    }

    /// Answer the next queries with `answers`, as `start_answering` does.
    pub fn answer_with(&self, answers: Vec<u8>) {
        *self.answers.lock().expect("lock") = answers;
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn output(&self) -> Vec<u8> {
        self.output.lock().expect("lock").clone()
    }

    pub fn type_bytes(&mut self, bytes: &[u8]) {
        self.input.write_all(bytes).expect("write to tergi");
    }

    /// Wait until tergi's output passes `test`, doing `meanwhile` each time
    /// it doesn't.
    pub fn wait_for(&self, what: &str, test: impl Fn(&[u8]) -> bool, mut meanwhile: impl FnMut()) {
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

    /// Wait for tergi to exit, and give everything it wrote.
    pub fn finish(mut self) -> (ExitStatus, Vec<u8>) {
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

/// Whether `s` is somewhere in `out`.
pub fn has(out: &[u8], s: &str) -> bool {
    out.find(s.as_bytes()).is_some()
}

/// The bodies of the reports in `out`, without their `mac`, after checking
/// that each `mac` is right for `token`.
pub fn reports(out: &[u8], token: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = out;
    while let Some(i) = rest.find(b"\x1b]7577;") {
        rest = &rest[i + 7..];
        let Some(end) = rest.find(b"\x1b\\") else {
            break;
        };
        let report = std::str::from_utf8(&rest[..end]).expect("UTF-8 report");
        let (body, mac) = report.rsplit_once(":mac=").expect("a mac");
        let hash = Sha256::digest(format!("{body}:{token}").as_bytes());
        let expected: String = hash.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(mac, expected, "the mac of {body}");
        found.push(body.to_owned());
        rest = &rest[end..];
    }
    found
}

pub fn signal(pid: u32, signal: Signal) {
    let pid = Pid::from_raw(pid.try_into().expect("pid")).expect("pid");
    kill_process(pid, signal).expect("send a signal to tergi");
}
