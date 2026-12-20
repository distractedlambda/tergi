//! Asking Rex, the terminal, to do what a program can't do with escape
//! sequences, such as opening a pane, through its command line, `rex`.
//! The commands are described at
//! <https://www.superlogical.com/rex/docs/automate/cli>.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use tokio::process::Command;

/// The Rex pane that this process runs in, and the `rex` to ask.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rex {
    /// The pane's block, which Rex names in `REX_BLOCK`.
    block: OsString,
    /// The `rex` in `REX_BIN_DIR`, the one that goes with the server that
    /// runs the pane, if it's there. Rex puts that folder first on `PATH`,
    /// but a shell's startup files can change that.
    exe: PathBuf,
}

/// Where a new pane goes, next to this one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Right,
    Below,
}

impl Rex {
    /// The pane this process runs in, if it runs in Rex.
    pub fn from_env() -> Option<Rex> {
        Rex::from_vars(
            std::env::var_os("REX_BLOCK"),
            std::env::var_os("REX_BIN_DIR"),
        )
    }

    fn from_vars(block: Option<OsString>, bin_dir: Option<OsString>) -> Option<Rex> {
        let block = block.filter(|b| !b.is_empty())?;
        let exe = bin_dir
            .filter(|d| !d.is_empty())
            .map(|d| Path::new(&d).join("rex"))
            .filter(|p| p.is_file())
            .unwrap_or_else(|| PathBuf::from("rex"));
        Some(Rex { block, exe })
    }

    /// Open a pane on `side` of this one, which runs `command` in `dir`.
    pub fn split(&self, side: Side, dir: &Path, command: &[OsString]) -> Command {
        let side = match side {
            Side::Right => "right",
            Side::Below => "below",
        };
        let mut cmd = self.command();
        cmd.arg("split")
            .arg("-b")
            .arg(&self.block)
            .args(["--split", side, "--cwd"])
            .arg(dir)
            .arg("--")
            .args(command);
        cmd
    }

    /// Open an address on the computer that shows Rex, such as a web page
    /// in its browser.
    pub fn open(&self, url: &str) -> Command {
        let mut cmd = self.command();
        cmd.args(["open", "--", url]);
        cmd
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.exe);
        // The pane's server is running, and `rex` shouldn't start another
        // one if it can't reach it.
        cmd.arg("--autostart=false")
            .env_remove(crate::resume::TOKEN)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        cmd
    }
}

/// Run a command that `Rex` made, to its end, and say why it failed if it
/// did, from the first line it wrote to standard error.
pub async fn run(mut cmd: Command) -> Result<(), String> {
    let out = cmd
        .output()
        .await
        .map_err(|e| format!("Couldn't run rex: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    Err(match err.lines().map(str::trim).find(|l| !l.is_empty()) {
        Some(line) => format!("rex: {}", line.trim_start_matches("Error: ")),
        None => format!("rex failed ({})", out.status),
    })
}

/// The program that `argv0`, the name a tool was started with, ran, as a
/// path that works from any folder: one with a slash from the current
/// folder, and a bare name as `PATH` finds it. Neither follows symbolic
/// links, so the file name stays the same, and terkit picks the same tool
/// from it (`tool::choose`).
pub fn program(argv0: &OsStr) -> PathBuf {
    let p = Path::new(argv0);
    if argv0.as_encoded_bytes().contains(&b'/') {
        return std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    }
    std::env::var_os("PATH")
        .iter()
        .flat_map(std::env::split_paths)
        .map(|dir| dir.join(p))
        .find(|c| c.is_file())
        .and_then(|c| std::path::absolute(c).ok())
        .unwrap_or_else(|| p.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(cmd: &Command) -> Vec<String> {
        let c = cmd.as_std();
        std::iter::once(c.get_program())
            .chain(c.get_args())
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn asks_rex_for_panes_next_to_its_own() {
        assert_eq!(Rex::from_vars(None, Some("/bin".into())), None);
        assert_eq!(Rex::from_vars(Some("".into()), None), None);
        let dir = tempfile::tempdir().unwrap();
        // Without a `rex` in `REX_BIN_DIR`, it's the one on `PATH`.
        let rex = Rex::from_vars(Some("block:1".into()), Some(dir.path().into())).unwrap();
        assert_eq!(rex.exe, Path::new("rex"));
        std::fs::write(dir.path().join("rex"), "").unwrap();
        let rex = Rex::from_vars(Some("block:1".into()), Some(dir.path().into())).unwrap();
        let exe = dir.path().join("rex").to_string_lossy().into_owned();
        let command = ["/bin/terkit".into(), "terdown".into(), "/a b.md".into()];
        let cmd = rex.split(Side::Below, Path::new("/home"), &command);
        assert_eq!(
            args(&cmd),
            [
                &exe,
                "--autostart=false",
                "split",
                "-b",
                "block:1",
                "--split",
                "below",
                "--cwd",
                "/home",
                "--",
                "/bin/terkit",
                "terdown",
                "/a b.md",
            ]
        );
        assert!(
            cmd.as_std()
                .get_envs()
                .any(|(k, v)| k == crate::resume::TOKEN && v.is_none())
        );
        assert_eq!(
            args(&rex.open("https://x.org")),
            [&exe, "--autostart=false", "open", "--", "https://x.org"]
        );
    }

    #[tokio::test]
    async fn says_why_rex_failed() {
        let sh = |script: &str| {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", script]).stderr(Stdio::piped());
            cmd
        };
        assert_eq!(run(sh("exit 0")).await, Ok(()));
        assert_eq!(
            run(sh("echo >&2; echo 'Error: block not found' >&2; exit 3")).await,
            Err("rex: block not found".into())
        );
        assert!(
            run(sh("exit 1"))
                .await
                .unwrap_err()
                .starts_with("rex failed")
        );
        assert!(
            run(Command::new("/no/such/rex"))
                .await
                .unwrap_err()
                .starts_with("Couldn't run rex")
        );
    }

    #[test]
    fn finds_the_program_a_tool_ran() {
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(program(OsStr::new("/bin/x")), Path::new("/bin/x"));
        assert_eq!(program(OsStr::new("./bin/x")), cwd.join("bin/x"));
        assert_eq!(
            program(OsStr::new("sh")).file_name(),
            Some(OsStr::new("sh"))
        );
        assert!(program(OsStr::new("sh")).is_absolute());
        assert_eq!(
            program(OsStr::new("no-such-program-here")),
            Path::new("no-such-program-here")
        );
    }
}
