//! Telling the terminal what tergi is doing, with the Program Status
//! Protocol (OSC 7501): running an operation, done with one, failed, or
//! waiting for the user to finish a rebase or a merge. Rex shows it on
//! tabs that aren't focused. `design/tabs.md` explains how tergi uses
//! it, and the protocol itself is at
//! <https://www.superlogical.com/rex/docs/build/program-status>.

/// What tergi calls itself in its reports.
const APP: &str = "tergi";

/// The longest message, in bytes before base64, that a terminal has to
/// accept.
const MAX_MSG: usize = 2048;

/// What tergi says it is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum State {
    /// Nothing, waiting for the user's next command.
    #[default]
    Idle,
    /// Running an operation.
    Working,
    /// Finished an operation that the user may not have seen finish.
    Done,
    /// Can't go on until the user does something, such as finishing a
    /// rebase that stopped.
    Blocked,
    /// An operation failed.
    Error,
}

impl State {
    fn name(self) -> &'static str {
        match self {
            State::Idle => "idle",
            State::Working => "working",
            State::Done => "done",
            State::Blocked => "blocked",
            State::Error => "error",
        }
    }
}

/// One report: what tergi is doing, and why.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Status {
    pub state: State,
    /// How far along the work is, from 0 to 100, if it's known. Only
    /// working and blocked reports carry it.
    pub progress: Option<u8>,
    /// One line about what tergi is doing, waiting for or finished.
    pub msg: String,
}

impl Status {
    pub fn new(state: State, msg: impl Into<String>) -> Status {
        Status {
            state,
            progress: None,
            msg: msg.into(),
        }
    }

    /// The escape sequence that reports this status. It has no `id`, so
    /// it replaces the terminal's root record, which stands for the
    /// program in the foreground. It has no `title` either: the root
    /// record's label is the terminal's title.
    pub fn report(&self) -> String {
        let mut body = format!("state={}:app={APP}", self.state.name());
        if matches!(self.state, State::Working | State::Blocked)
            && let Some(p) = self.progress
        {
            body.push_str(&format!(":progress={}", p.min(100)));
        }
        let msg = crate::util::one_line(&self.msg, MAX_MSG);
        if !msg.is_empty() {
            body.push_str(":msg=");
            body.push_str(&crate::util::base64(msg.as_bytes()));
        }
        format!("\x1b]7501;{body}\x1b\\")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports() {
        assert_eq!(
            Status::default().report(),
            "\x1b]7501;state=idle:app=tergi\x1b\\"
        );
        // The message is base64, as in the protocol's examples.
        assert_eq!(
            Status::new(State::Done, "Upgraded 12 packages").report(),
            "\x1b]7501;state=done:app=tergi:msg=VXBncmFkZWQgMTIgcGFja2FnZXM=\x1b\\"
        );
        let working = Status {
            state: State::Working,
            progress: Some(40),
            msg: "Push".into(),
        };
        assert_eq!(
            working.report(),
            "\x1b]7501;state=working:app=tergi:progress=40:msg=UHVzaA==\x1b\\"
        );
        // Only working and blocked reports have progress.
        let error = Status {
            state: State::Error,
            ..working
        };
        assert_eq!(
            error.report(),
            "\x1b]7501;state=error:app=tergi:msg=UHVzaA==\x1b\\"
        );
        let blocked = Status {
            state: State::Blocked,
            progress: Some(250),
            msg: String::new(),
        };
        assert_eq!(
            blocked.report(),
            "\x1b]7501;state=blocked:app=tergi:progress=100\x1b\\"
        );
    }

    /// A terminal throws away a report whose message has a control
    /// character or is too long, so the message has to be one short line.
    #[test]
    fn messages_are_one_short_line() {
        let msg = |s: &str| {
            let report = Status::new(State::Error, s).report();
            report
                .strip_prefix("\x1b]7501;state=error:app=tergi:msg=")
                .and_then(|r| r.strip_suffix("\x1b\\"))
                .expect("a report with a message")
                .to_owned()
        };
        assert_eq!(
            msg("git push failed:\nerror: rejected\r\n"),
            crate::util::base64(b"git push failed: error: rejected")
        );
        let long = "é".repeat(MAX_MSG);
        assert_eq!(
            msg(&long),
            crate::util::base64("é".repeat(MAX_MSG / 2).as_bytes())
        );
        // The whole sequence stays under the protocol's limit.
        assert!(Status::new(State::Error, long).report().len() < 4096);
    }
}
