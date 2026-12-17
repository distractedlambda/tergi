//! Running the tergi executable on a pseudo-terminal, for tests of what
//! it writes to the terminal outside of drawing, such as its title and
//! its reports. The test holds the other end and plays the terminal.

use std::fs::File;
use std::io::{ErrorKind, Read as _, Write as _};
use std::path::Path;
use std::process::{Child, Command, ExitStatus};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use bstr::{BStr, ByteSlice as _};
use rustix::process::{Pid, Signal, kill_process};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{Winsize, tcsetwinsize};
use tergi::resume;

use super::Scratch;

pub const TIMEOUT: Duration = Duration::from_secs(30);

/// What tergi asks the terminal while it sets it up, and what we answer.
/// crossterm asks for the terminal's attributes to find out whether it has
/// the kitty keyboard protocol, and ratatui asks where the cursor is.
const ANSWERS: [(&[u8], &[u8]); 2] = [(b"\x1b[c", b"\x1b[?62c"), (b"\x1b[6n", b"\x1b[1;1R")];

/// tergi, running on a pseudo-terminal that we hold the other end of.
pub struct Terminal {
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
        // tergi treats some terminals differently, and it shouldn't take
        // the one that runs the tests for one of those.
        cmd.env_remove("TERM_PROGRAM");
        setup(&mut cmd, &home.path().join("config"));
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

pub fn signal(pid: u32, signal: Signal) {
    let pid = Pid::from_raw(pid.try_into().expect("pid")).expect("pid");
    kill_process(pid, signal).expect("send a signal to tergi");
}
