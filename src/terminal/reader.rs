//! Reading the terminal, and asking it questions.
//!
//! A thread of its own waits with mio until the terminal has input, reads
//! what is there, and sends what `Parser` makes of it to the main loop.
//! It reads only what `FIONREAD` says is waiting, so it never blocks in
//! `read`, and `Reader::stop` can stop it at once. That matters before an
//! editor runs, since any key the thread read would be lost to the editor.
//!
//! Like crossterm, we read standard input when it is a terminal, and
//! `/dev/tty` otherwise. On macOS, mio's kqueue can't wait on `/dev/tty`,
//! so there we read the terminal through standard output or standard
//! error instead (`open`).

use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, IsTerminal as _};
use std::os::fd::{AsFd as _, AsRawFd as _, BorrowedFd, OwnedFd};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use mio::unix::SourceFd;
use mio::{Events, Interest, Poll, Registry, Token, Waker};
use rustix::fs::{OFlags, fcntl_getfl};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use super::parse::{Answers, Expect, Input, Parser};

const TTY: Token = Token(0);
const WAKE: Token = Token(1);

/// Open the terminal's input, and register it with `registry`.
fn open(registry: &Registry) -> io::Result<OwnedFd> {
    let stdin = io::stdin();
    let tty = if stdin.is_terminal() {
        stdin.as_fd().try_clone_to_owned()?
    } else {
        File::open("/dev/tty")?.into()
    };
    let Err(error) = register(registry, &tty) else {
        return Ok(tty);
    };
    // On macOS, kqueue refuses `/dev/tty` with `EINVAL`, but takes the
    // terminal's own device, such as `/dev/ttys001`. Terminals open that
    // for reading and writing, and give it to the shell as standard
    // input, output and error alike, so we can read it through the
    // others. A redirection to a terminal only lets us write.
    let (stdout, stderr) = (io::stdout(), io::stderr());
    for fd in [stdout.as_fd(), stderr.as_fd()] {
        if fd.is_terminal() && can_read(fd) {
            let tty = fd.try_clone_to_owned()?;
            if register(registry, &tty).is_ok() {
                return Ok(tty);
            }
        }
    }
    Err(error)
}

fn register(registry: &Registry, tty: &OwnedFd) -> io::Result<()> {
    registry.register(&mut SourceFd(&tty.as_raw_fd()), TTY, Interest::READABLE)
}

/// Whether `fd` was opened for reading.
fn can_read(fd: BorrowedFd<'_>) -> bool {
    fcntl_getfl(fd).is_ok_and(|flags| flags & OFlags::RWMODE != OFlags::WRONLY)
}

/// What the terminal sends, and the questions we ask it.
pub struct Reader {
    rx: UnboundedReceiver<io::Result<Input>>,
    tx: UnboundedSender<io::Result<Input>>,
    /// The thread that reads the terminal, while one does.
    thread: Option<Thread>,
    /// The parser, while no thread has it.
    parser: Option<Parser>,
    expect: Arc<Expect>,
    /// The query on its way, if one is, and whether it asks about the
    /// keyboard.
    asking: Option<bool>,
    /// Whether to ask again once the query on its way is answered, since
    /// the answers may be out of date by the time they come.
    again: bool,
    /// Input that came while we waited for answers, or that `next_if`
    /// left.
    held: VecDeque<Input>,
}

impl Reader {
    /// Start reading the terminal.
    pub fn start() -> io::Result<Reader> {
        let (tx, rx) = unbounded_channel();
        let expect = Arc::new(Expect::default());
        let mut reader = Reader {
            rx,
            tx,
            thread: None,
            parser: Some(Parser::new(expect.clone())),
            expect,
            asking: None,
            again: false,
            held: VecDeque::new(),
        };
        reader.resume()?;
        Ok(reader)
    }

    /// Stop reading the terminal, for example while an editor runs. This
    /// waits for the thread to handle what it read already.
    pub fn stop(&mut self) {
        if let Some(thread) = self.thread.take() {
            self.parser = Some(thread.stop());
        }
    }

    /// Start reading the terminal again after `stop`. Answers to a query
    /// sent before went to the program that ran in the meantime, so we
    /// forget it.
    pub fn resume(&mut self) -> io::Result<()> {
        self.asking = None;
        self.again = false;
        self.expect.end();
        if let Some(parser) = self.parser.take() {
            self.thread = Some(Thread::start(parser, self.tx.clone())?);
        }
        Ok(())
    }

    /// Ask the terminal for its colors, and with `keyboard`, whether it has
    /// the kitty keyboard protocol (see `terminal::query`). With a query
    /// already on its way, ask again once it is answered.
    pub fn ask(&mut self, keyboard: bool) {
        match &mut self.asking {
            Some(k) => {
                *k |= keyboard;
                self.again = true;
            }
            None => {
                super::query(&self.expect, keyboard);
                self.asking = Some(keyboard);
            }
        }
    }

    /// Note that the query on its way was answered, and give whether it
    /// asked about the keyboard.
    pub fn answered(&mut self) -> bool {
        let keyboard = self.asking.take().unwrap_or(false);
        if std::mem::take(&mut self.again) {
            self.ask(false);
        }
        keyboard
    }

    /// Wait up to `timeout` for the answers to the query on its way, and
    /// keep whatever else comes in the meantime for `next`.
    pub async fn wait_for_answers(&mut self, timeout: Duration) -> io::Result<Option<Answers>> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let input = tokio::select! {
                input = self.rx.recv() => input,
                () = tokio::time::sleep_until(deadline) => return Ok(None),
            };
            match input {
                Some(Ok(Input::Answers(a))) => return Ok(Some(a)),
                Some(Ok(other)) => self.held.push_back(other),
                Some(Err(e)) => return Err(e),
                None => return Ok(None),
            }
        }
    }

    /// The next thing the terminal sends.
    pub async fn next(&mut self) -> io::Result<Input> {
        if let Some(input) = self.held.pop_front() {
            return Ok(input);
        }
        match self.rx.recv().await {
            Some(input) => input,
            // We hold a sender, so the channel never closes.
            None => std::future::pending().await,
        }
    }

    /// The next thing the terminal sent, if it's here already and `want`
    /// takes it. Otherwise it stays for `next`.
    pub fn next_if(&mut self, want: impl FnOnce(&Input) -> bool) -> io::Result<Option<Input>> {
        let input = match self.held.pop_front() {
            Some(input) => input,
            None => match self.rx.try_recv() {
                Ok(input) => input?,
                Err(_) => return Ok(None),
            },
        };
        if want(&input) {
            return Ok(Some(input));
        }
        self.held.push_front(input);
        Ok(None)
    }
}

/// The thread that reads the terminal.
struct Thread {
    waker: Arc<Waker>,
    thread: JoinHandle<Parser>,
}

impl Thread {
    /// Start reading the terminal, sending what comes to `tx`. A read that
    /// fails is sent too, and ends the thread.
    fn start(parser: Parser, tx: UnboundedSender<io::Result<Input>>) -> io::Result<Thread> {
        let poll = Poll::new()?;
        let tty = open(poll.registry())?;
        let waker = Arc::new(Waker::new(poll.registry(), WAKE)?);
        let thread = std::thread::Builder::new()
            .name("terminal input".into())
            .spawn(move || read(parser, &tty, poll, &tx))?;
        Ok(Thread { waker, thread })
    }

    /// Stop reading, once the thread has handled what it read already, and
    /// give back the parser, with the start of any sequence that hasn't
    /// finished arriving.
    fn stop(self) -> Parser {
        let _ = self.waker.wake();
        match self.thread.join() {
            Ok(parser) => parser,
            Err(panic) => std::panic::resume_unwind(panic),
        }
    }
}

/// How much to read at once.
const BUFFER: usize = 4096;

fn read(
    mut parser: Parser,
    tty: &OwnedFd,
    mut poll: Poll,
    tx: &UnboundedSender<io::Result<Input>>,
) -> Parser {
    let mut events = Events::with_capacity(4);
    let mut buf = [0; BUFFER];
    let mut out = Vec::new();
    loop {
        if let Err(e) = poll.poll(&mut events, None) {
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            let _ = tx.send(Err(e));
            return parser;
        }
        if events.iter().any(|e| e.token() == WAKE) {
            return parser;
        }
        // mio only reports when input arrives, so read all that's there.
        loop {
            let waiting = match rustix::io::ioctl_fionread(tty) {
                Ok(n) => usize::try_from(n).unwrap_or(usize::MAX),
                Err(e) => {
                    let _ = tx.send(Err(e.into()));
                    return parser;
                }
            };
            if waiting == 0 {
                break;
            }
            let n = match rustix::io::read(tty, &mut buf[..waiting.min(BUFFER)]) {
                Ok(0) => break,
                Ok(n) => n,
                Err(rustix::io::Errno::INTR) => continue,
                Err(e) => {
                    let _ = tx.send(Err(e.into()));
                    return parser;
                }
            };
            parser.advance(&buf[..n], n < waiting, &mut out);
            for input in out.drain(..) {
                if tx.send(Ok(input)).is_err() {
                    return parser;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::{Event, KeyCode};

    use super::*;

    /// A reader without a terminal, which gets `input`.
    fn reader(input: impl IntoIterator<Item = io::Result<Input>>) -> Reader {
        let (tx, rx) = unbounded_channel();
        for i in input {
            tx.send(i).expect("send");
        }
        Reader {
            rx,
            tx,
            thread: None,
            parser: None,
            expect: Arc::default(),
            asking: None,
            again: false,
            held: VecDeque::new(),
        }
    }

    fn key(c: char) -> Input {
        Input::Event(Event::Key(KeyCode::Char(c).into()))
    }

    #[tokio::test]
    async fn next_if_leaves_what_isnt_wanted_in_its_place() {
        let mut r = reader(['a', 'b', 'c'].map(|c| Ok(key(c))));
        let mut next_if = |c| r.next_if(|i| *i == key(c)).expect("no error");
        assert_eq!(next_if('a'), Some(key('a')));
        assert_eq!(next_if('c'), None);
        assert_eq!(next_if('b'), Some(key('b')));
        assert_eq!(next_if('b'), None);
        assert_eq!(r.next().await.expect("no error"), key('c'));
        assert_eq!(r.next_if(|_| true).expect("no error"), None);
    }

    #[test]
    fn next_if_gives_errors() {
        let mut r = reader([Err(io::ErrorKind::Other.into())]);
        assert!(r.next_if(|_| false).is_err());
    }
}
