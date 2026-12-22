//! Telling the terminal how to bring a tool back after the terminal
//! restarts, with the Program Resume Protocol (OSC 7577). Rex is a
//! terminal that supports it. `design/resuming.md` explains how tergi
//! uses it, and terdown and tess do the same for their files
//! (`design/terdown.md`, `design/tess.md`). The protocol itself is at
//! <https://www.superlogical.com/rex/docs/build/program-resume>.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest as _, Sha256};

/// The variable that holds the terminal's token. The terminal sets it only
/// for the first process it starts, and a report proves that it comes from
/// a program that knows it.
pub const TOKEN: &str = "OSC7577_TOKEN";

/// The longest sequence, from the escape to the terminator, that every
/// terminal has to accept.
const MAX_LEN: usize = 2048;

/// Builds the reports for this run of a tool.
pub struct Reporter {
    token: String,
    /// The command that starts the tool again, or `None` if a report
    /// can't carry it.
    command: Option<Vec<String>>,
}

impl Reporter {
    /// A reporter for this process, or `None` if the terminal doesn't
    /// support the protocol. `command` starts the tool again: the
    /// program, as `argv[0]` names it, and its arguments. Without one,
    /// the reports tell the terminal not to.
    pub fn from_env(command: Option<&[&OsStr]>) -> Option<Reporter> {
        let token = std::env::var(TOKEN).ok().filter(|t| !t.is_empty())?;
        // Without a working directory, which can happen when it was
        // removed, only a relative `argv[0]` can't be reported.
        let cwd = std::env::current_dir().unwrap_or_default();
        let command = command.and_then(|c| self::command(c, &cwd));
        Some(Reporter { token, command })
    }

    /// The sequences that tell the terminal how to bring this process back.
    /// We send them when we start and each time we get the terminal back.
    pub fn report(&self) -> String {
        now().map_or_else(String::new, |time| self.report_at(std::process::id(), time))
    }

    /// The sequence that tells the terminal not to bring this process back.
    /// We send it only when the user quits. A terminal that ends sends
    /// SIGHUP, or takes our input away, and that's when the terminal needs
    /// the report most.
    pub fn clear(&self) -> String {
        now().map_or_else(String::new, |time| self.clear_at(std::process::id(), time))
    }

    fn report_at(&self, pid: u32, time: u64) -> String {
        let Some(command) = &self.command else {
            return self.clear_at(pid, time);
        };
        let argv: Vec<String> = command
            .iter()
            .map(|a| crate::util::base64(a.as_bytes()))
            .collect();
        let report = self.seal(&format!("pid={pid}:time={time}:argv={}", argv.join(",")));
        if report.len() <= MAX_LEN {
            return report;
        }
        // A terminal ignores a report that is longer than it can read, and
        // then an earlier record stays in place. One that can read it
        // takes it anyway.
        self.clear_at(pid, time) + &report
    }

    fn clear_at(&self, pid: u32, time: u64) -> String {
        self.seal(&format!("pid={pid}:time={time}:clear=1"))
    }

    fn seal(&self, body: &str) -> String {
        format!("\x1b]7577;{body}:mac={}\x1b\\", mac(body, &self.token))
    }
}

/// The seconds since 1970, which is what a report's `time` holds. The
/// terminal ignores a report whose time is far from its own clock.
fn now() -> Option<u64> {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    (secs > 0).then_some(secs)
}

/// The hash that proves a report comes from a program that knows the
/// token: SHA-256 of the body, a colon and the token, as hex.
fn mac(body: &str, token: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(body.as_bytes());
    hash.update(b":");
    hash.update(token.as_bytes());
    hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// `argv` as a report carries it. The terminal may run the command in
/// another directory than `cwd`, the one the tool runs in, so a relative
/// program is made absolute. The tools name files in the arguments by
/// their full paths for the same reason.
fn command(argv: &[&OsStr], cwd: &Path) -> Option<Vec<String>> {
    let (argv0, args) = argv.split_first()?;
    let mut command = vec![program(argv0, cwd)?];
    for a in args {
        command.push(text(a)?);
    }
    Some(command)
}

/// How the command names the program, from the name it was started with. A name
/// without a slash came from `PATH`, and the terminal looks it up there
/// again. A path has to be absolute, so a relative one is joined to the
/// directory it was relative to. Neither follows symbolic links, so a
/// restart runs whatever file the same name finds then, such as a newer
/// terkit.
fn program(argv0: &OsStr, cwd: &Path) -> Option<String> {
    let name = text(argv0)?;
    if !name.contains('/') {
        return (!name.is_empty() && !name.starts_with('-')).then_some(name);
    }
    // Collecting the components leaves out the `.` ones, which `./tergi`
    // would leave in the middle. `..` has to stay, since it would mean
    // something else after a symbolic link.
    let path: PathBuf = cwd.join(argv0).components().collect();
    if !path.is_absolute() {
        return None;
    }
    text(path.as_os_str())
}

/// `s` as UTF-8 without control characters, which is all a report can
/// carry.
fn text(s: &OsStr) -> Option<String> {
    let s = s.to_str()?;
    (!s.chars().any(char::is_control)).then(|| s.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt as _;

    /// The token that the protocol's examples use.
    const TOKEN: &str = "dummy-token-replace-me";

    fn reporter(command: Option<&[&str]>) -> Reporter {
        Reporter {
            token: TOKEN.into(),
            command: command.map(|c| c.iter().map(|&a| a.to_owned()).collect()),
        }
    }

    #[test]
    fn examples_from_the_protocol() {
        let nvim = reporter(Some(&[
            "nvim",
            "-S",
            "/home/user/.local/state/nvim/sessions/8f2c1d.vim",
        ]));
        assert_eq!(
            nvim.report_at(74877, 1795543200),
            "\x1b]7577;pid=74877:time=1795543200:argv=bnZpbQ==,LVM=,L2hvbWUvdXNlci8ubG9jYWwvc3RhdGUvbnZpbS9zZXNzaW9ucy84ZjJjMWQudmlt:mac=9dbb99bfb856749a87563839d7ce9062818d78cf25909db93f309e0cd3b1909b\x1b\\"
        );
        assert_eq!(
            nvim.clear_at(74877, 1795543200),
            "\x1b]7577;pid=74877:time=1795543200:clear=1:mac=c30603369f98fef581a4098be889175b0c74f0641e49f8b25f4326cb38f97c93\x1b\\"
        );
        let wrap = reporter(Some(&["resume-wrap", "ssh", "devbox"]));
        assert_eq!(
            wrap.report_at(90412, 1795543200),
            "\x1b]7577;pid=90412:time=1795543200:argv=cmVzdW1lLXdyYXA=,c3No,ZGV2Ym94:mac=e76149d0ba54a83570ffab0583867dacdfa23928ba9d18604f0badea88b62b65\x1b\\"
        );
    }

    #[test]
    fn a_command_that_cant_be_reported_clears() {
        let r = reporter(None);
        assert_eq!(
            r.report_at(74877, 1795543200),
            r.clear_at(74877, 1795543200)
        );
    }

    #[test]
    fn a_long_command_clears_first() {
        let report = |n: usize| {
            let path = format!("/{}", "a".repeat(n));
            reporter(Some(&["tergi", &path])).report_at(1, 1795543200)
        };
        let clear = reporter(None).clear_at(1, 1795543200);
        let n = (1..).find(|&n| report(n).len() > MAX_LEN).unwrap();
        assert!(report(n).starts_with(&clear));
        assert!(report(n)[clear.len()..].contains(":argv="));
        // Base64 grows four characters at a time, so the longest report
        // that goes alone is at most that far from the limit.
        assert!(!report(n - 1).contains("clear=1"));
        assert!(report(n - 1).len() > MAX_LEN - 4);
    }

    #[test]
    fn commands() {
        let cwd = Path::new("/home/user/src");
        let repo = Path::new("/home/user/src/project");
        let command =
            |argv0: &OsStr, cwd: &Path, repo: &Path| command(&[argv0, repo.as_os_str()], cwd);
        let c = |argv0: &str| command(OsStr::new(argv0), cwd, repo);
        let both = |program: &str| Some(vec![program.to_owned(), repo.display().to_string()]);
        assert_eq!(c("tergi"), both("tergi"));
        assert_eq!(c("/usr/local/bin/tergi"), both("/usr/local/bin/tergi"));
        assert_eq!(c("./tergi"), both("/home/user/src/tergi"));
        assert_eq!(
            c("project/target/debug/tergi"),
            both("/home/user/src/project/target/debug/tergi")
        );
        assert_eq!(c("../bin/tergi"), both("/home/user/src/../bin/tergi"));
        assert_eq!(c(""), None);
        // Without a working directory, a relative path can't be resolved.
        let nowhere = |argv0: &str| command(OsStr::new(argv0), Path::new(""), repo);
        assert_eq!(nowhere("tergi"), both("tergi"));
        assert_eq!(
            nowhere("/usr/local/bin/tergi"),
            both("/usr/local/bin/tergi")
        );
        assert_eq!(nowhere("./tergi"), None);
        assert_eq!(c("-tergi"), None);
        assert_eq!(c("ter\ngi"), None);
        assert_eq!(command(OsStr::from_bytes(b"\xfftergi"), cwd, repo), None);
        // A repository whose path a report can't carry.
        for path in [
            "/home/user/a\nb".as_bytes(),
            "/home/user/\u{7f}".as_bytes(),
            "/home/user/\u{9b}".as_bytes(),
            b"/home/user/caf\xe9",
        ] {
            let repo = Path::new(OsStr::from_bytes(path));
            assert_eq!(command(OsStr::new("tergi"), cwd, repo), None);
        }
        let repo = Path::new("/home/user/café, ünïcödé: ok");
        assert!(command(OsStr::new("tergi"), cwd, repo).is_some());
        // Started as `terkit tergi`.
        assert_eq!(
            self::command(&["terkit", "tergi", "/r"].map(OsStr::new), cwd),
            Some(vec!["terkit".into(), "tergi".into(), "/r".into()])
        );
        assert_eq!(self::command(&[], cwd), None);
    }
}
