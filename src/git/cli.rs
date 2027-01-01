//! Running the `git` executable.
//!
//! Every write goes through here so that hooks, signing, credential helpers and
//! the user's config behave exactly as they do on the command line.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};

/// One entry in the command log view.
#[derive(Debug, Clone)]
pub struct LogEntry {
    pub time: SystemTime,
    pub command: String,
    pub ok: bool,
    pub output: String,
}

/// Extra environment and input for a single git invocation.
#[derive(Default, Clone)]
pub struct RunOpts {
    pub env: Vec<(&'static str, OsString)>,
    pub stdin: Option<Vec<u8>>,
    /// Treat these exit codes as success too (`git diff --no-index` exits 1
    /// when there are differences).
    pub ok_codes: Vec<i32>,
}

#[derive(Clone)]
pub struct Git {
    workdir: PathBuf,
    log: Arc<Mutex<Vec<LogEntry>>>,
    idle: Arc<Mutex<Idle>>,
}

/// Processes that are waiting for their next request. See `Process`.
#[derive(Default)]
struct Idle {
    /// Goes up by one each time `stop_processes` runs.
    generation: u64,
    processes: Vec<Process>,
}

pub struct Output {
    pub stdout: Vec<u8>,
    pub stderr: String,
}

impl Output {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
}

const MAX_LOG: usize = 500;

/// How much of a `Process`'s stderr is kept for error messages.
const MAX_STDERR: usize = 8 * 1024;

impl Git {
    pub fn new(workdir: impl Into<PathBuf>) -> Self {
        Self {
            workdir: workdir.into(),
            log: Arc::new(Mutex::new(Vec::new())),
            idle: Arc::new(Mutex::new(Idle::default())),
        }
    }

    pub fn workdir(&self) -> &Path {
        &self.workdir
    }

    pub fn log_entries(&self) -> Vec<LogEntry> {
        self.log.lock().map(|l| l.clone()).unwrap_or_default()
    }

    /// A `git` command with the settings every command gets. It is a std
    /// command so that blocking code can run it too. Async code turns it
    /// into a Tokio command with `Command::from`.
    fn base_command(&self) -> std::process::Command {
        let mut cmd = std::process::Command::new("git");
        cmd.current_dir(&self.workdir)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_PAGER", "cat")
            .env("PAGER", "cat")
            // Never let git open an editor on our terminal. Callers that need a
            // specific editor override this.
            .env("GIT_EDITOR", "true")
            .args(["-c", "color.ui=false", "-c", "core.quotepath=false"])
            // We read commit messages and stash names as UTF-8, and git
            // would otherwise convert them to the user's log encoding.
            .args(["-c", "i18n.logOutputEncoding=UTF-8"])
            // With this set, `git log` and `git stash list` print what gpg
            // says about a signature before the commit, where we expect the
            // commit itself.
            .args(["-c", "log.showSignature=false"])
            .stdin(Stdio::null());
        // With this set, `foo` would also match `Foo`, and no pathspec
        // magic can turn that off for one path. The other settings of this
        // kind work together with `ops::pathspec`.
        cmd.env_remove("GIT_ICASE_PATHSPECS");
        // tergi tells the terminal how to bring it back, so nothing it
        // starts should do it in its place (`design/resuming.md`).
        cmd.env_remove(crate::resume::TOKEN);
        // ssh asks for passphrases, passwords and new host keys on
        // /dev/tty, which tergi owns. With this, ssh runs an askpass
        // program instead, even with a terminal. The default one always
        // fails, so ssh gives up rather than asking. An askpass program
        // the user set up shows its own window, so we keep theirs.
        cmd.env("SSH_ASKPASS_REQUIRE", "force");
        if std::env::var_os("SSH_ASKPASS").is_none() {
            cmd.env("SSH_ASKPASS", "false");
        }
        cmd
    }

    /// Run a read-only command. These are not logged, and they don't take
    /// optional locks, so `git status` won't rewrite the index and wake up our
    /// own file watcher.
    pub async fn read<S: AsRef<OsStr>>(&self, args: &[S]) -> Result<Output> {
        self.read_opts(args, &RunOpts::default()).await
    }

    pub async fn read_opts<S: AsRef<OsStr>>(&self, args: &[S], opts: &RunOpts) -> Result<Output> {
        let mut cmd = Command::from(self.base_command());
        // Nobody wants the answer once the task asking for it is gone. Commands
        // that change the repository are left to finish, so they don't stop
        // halfway through.
        cmd.env("GIT_OPTIONAL_LOCKS", "0").kill_on_drop(true);
        self.exec(cmd, args, opts, false).await
    }

    pub async fn read_text<S: AsRef<OsStr>>(&self, args: &[S]) -> Result<String> {
        Ok(self.read(args).await?.text())
    }

    /// The user's editor, as git would pick it. We set `GIT_EDITOR` on every
    /// command we run, so asking git with that in place would just return
    /// our own setting.
    ///
    /// The setting is a shell command, which can name a program by a path
    /// that isn't UTF-8, so it comes back as it is.
    pub async fn editor(&self) -> Result<OsString> {
        let mut cmd = Command::from(self.base_command());
        cmd.env_remove("GIT_EDITOR");
        let out = self
            .exec(cmd, &["var", "GIT_EDITOR"], &RunOpts::default(), false)
            .await?;
        Ok(OsString::from_vec(out.stdout.trim_ascii().to_vec()))
    }

    /// Run a command that may change the repository. It is recorded in the
    /// command log whether it succeeds or not.
    pub async fn run<S: AsRef<OsStr>>(&self, args: &[S]) -> Result<Output> {
        self.run_opts(args, &RunOpts::default()).await
    }

    pub async fn run_opts<S: AsRef<OsStr>>(&self, args: &[S], opts: &RunOpts) -> Result<Output> {
        let cmd = Command::from(self.base_command());
        self.exec(cmd, args, opts, true).await
    }

    async fn exec<S: AsRef<OsStr>>(
        &self,
        mut cmd: Command,
        args: &[S],
        opts: &RunOpts,
        logged: bool,
    ) -> Result<Output> {
        let args: Vec<&OsStr> = args.iter().map(AsRef::as_ref).collect();
        cmd.args(&args);
        for (k, v) in &opts.env {
            cmd.env(k, v);
        }
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        if opts.stdin.is_some() {
            cmd.stdin(Stdio::piped());
        }
        let child = cmd.spawn().context("could not run git")?;
        let (status, stdout, stderr) = wait(child, opts.stdin.as_deref(), |_| ()).await?;
        self.finish(&args, opts, logged, status, stdout, &stderr)
    }

    /// Start a read-only command whose output the caller reads as it
    /// comes. `input` is written to its stdin. Stderr is collected by
    /// another task, so that git can't block on it, and `Stream::finish`
    /// turns it into the error if git fails.
    pub fn stream<S: AsRef<OsStr>>(&self, args: &[S], input: Vec<u8>) -> Result<Stream> {
        let args: Vec<&OsStr> = args.iter().map(AsRef::as_ref).collect();
        let mut cmd = Command::from(self.base_command());
        cmd.env("GIT_OPTIONAL_LOCKS", "0")
            .args(&args)
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().context("could not run git")?;
        if let Some(mut stdin) = child.stdin.take() {
            tokio::spawn(async move {
                let _ = stdin.write_all(&input).await;
            });
        }
        let mut err = child.stderr.take().context("no stderr")?;
        let stderr = tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = err.read_to_end(&mut buf).await;
            buf
        });
        let stdout = child.stdout.take().context("no stdout")?;
        Ok(Stream {
            git: self.clone(),
            command: first_arg(&args),
            child,
            stdout: tokio::io::BufReader::new(stdout),
            stderr,
        })
    }

    /// Log a finished command if asked, and turn a failure into an error
    /// with git's message.
    fn finish(
        &self,
        args: &[&OsStr],
        opts: &RunOpts,
        logged: bool,
        status: ExitStatus,
        stdout: Vec<u8>,
        stderr: &[u8],
    ) -> Result<Output> {
        let code = status.code().unwrap_or(-1);
        let ok = status.success() || opts.ok_codes.contains(&code);
        let stderr = String::from_utf8_lossy(stderr).into_owned();
        if logged {
            let mut output = String::from_utf8_lossy(&stdout).into_owned();
            output.push_str(&stderr);
            self.push_log(LogEntry {
                time: SystemTime::now(),
                command: format!("git {}", shell_join(args)),
                ok,
                output,
            });
        }
        if !ok {
            let msg = if stderr.trim().is_empty() {
                String::from_utf8_lossy(&stdout).trim().to_string()
            } else {
                stderr.trim().to_string()
            };
            bail!("git {} failed:\n{}", first_arg(args), msg);
        }
        Ok(Output { stdout, stderr })
    }

    /// Run a long command such as fetch or push. Progress lines from stderr
    /// are passed to `progress` as they arrive. Git separates progress updates
    /// with carriage returns, so both `\r` and `\n` end a line.
    pub async fn run_streaming<S: AsRef<OsStr>>(
        &self,
        args: &[S],
        opts: &RunOpts,
        mut progress: impl FnMut(&str),
    ) -> Result<Output> {
        let args: Vec<&OsStr> = args.iter().map(AsRef::as_ref).collect();
        let mut cmd = Command::from(self.base_command());
        cmd.args(&args);
        for (k, v) in &opts.env {
            cmd.env(k, v);
        }
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        let child = cmd.spawn().context("could not run git")?;
        let mut line = Vec::new();
        let (status, stdout, all_err) = wait(child, None, |chunk| {
            for &b in chunk {
                if b != b'\r' && b != b'\n' {
                    line.push(b);
                } else if !line.is_empty() {
                    progress(String::from_utf8_lossy(&line).trim());
                    line.clear();
                }
            }
        })
        .await?;
        let stderr = clean_progress(&String::from_utf8_lossy(&all_err));
        let ok = status.success();
        let mut output = String::from_utf8_lossy(&stdout).into_owned();
        output.push_str(&stderr);
        self.push_log(LogEntry {
            time: SystemTime::now(),
            command: format!("git {}", shell_join(&args)),
            ok,
            output,
        });
        if !ok {
            bail!("git {} failed:\n{}", first_arg(&args), stderr.trim());
        }
        Ok(Output { stdout, stderr })
    }

    /// The number that `start_process` should be given. Read it before
    /// reading any settings that the process's arguments depend on, so a
    /// `stop_processes` in between isn't missed.
    pub fn process_generation(&self) -> u64 {
        self.idle.lock().map_or(0, |idle| idle.generation)
    }

    /// Start a read-only command that keeps running and answers requests
    /// on its stdin. `name` is what `take_process` finds it by later.
    pub fn start_process<S: AsRef<OsStr>>(
        &self,
        name: String,
        args: &[S],
        generation: u64,
    ) -> Result<Process> {
        let mut cmd = Command::from(self.base_command());
        cmd.env("GIT_OPTIONAL_LOCKS", "0")
            .args(args)
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().context("could not run git")?;
        let stdin = child.stdin.take().context("no stdin")?;
        let stdout = child.stdout.take().context("no stdout")?;
        let mut err = child.stderr.take().context("no stderr")?;
        // Git can write to stderr at any time, such as a warning about the
        // rename limit. We have to keep reading it, or git would block once
        // the pipe is full. Only the end is kept, for error messages.
        let stderr = Arc::new(Mutex::new(Vec::new()));
        let kept = stderr.clone();
        let stderr_task = tokio::spawn(async move {
            let mut chunk = [0u8; 4096];
            while let Ok(n @ 1..) = err.read(&mut chunk).await {
                if let Ok(mut buf) = kept.lock() {
                    buf.extend_from_slice(&chunk[..n]);
                    let extra = buf.len().saturating_sub(MAX_STDERR);
                    buf.drain(..extra);
                }
            }
        });
        Ok(Process {
            name,
            generation,
            child,
            stdin,
            stdout: tokio::io::BufReader::new(stdout),
            stderr,
            stderr_task,
        })
    }

    /// Take a waiting process that was started under `name`, if there is
    /// one. Nobody else can use it until it is handed back with
    /// `put_process`.
    pub fn take_process(&self, name: &str) -> Option<Process> {
        let mut idle = self.idle.lock().ok()?;
        let i = idle.processes.iter().position(|p| p.name == name)?;
        Some(idle.processes.swap_remove(i))
    }

    /// Keep a process for the next request. Only hand it back after it
    /// has answered every request in full. Otherwise the next request
    /// would read the rest of an old answer.
    ///
    /// One process of each name is kept. Another one is stopped, and so
    /// is a process that started before the last `stop_processes`.
    pub fn put_process(&self, process: Process) {
        let Ok(mut idle) = self.idle.lock() else {
            return;
        };
        if process.generation == idle.generation
            && !idle.processes.iter().any(|p| p.name == process.name)
        {
            idle.processes.push(process);
        }
    }

    /// Stop the waiting processes, and make sure the ones still busy
    /// aren't kept. Git reads the config, the mailmap and the replace
    /// refs once when it starts, so the app calls this when the
    /// repository may have changed.
    pub fn stop_processes(&self) {
        let stopped = match self.idle.lock() {
            Ok(mut idle) => {
                idle.generation += 1;
                std::mem::take(&mut idle.processes)
            }
            Err(_) => return,
        };
        // Dropping them kills them, which doesn't need the lock.
        drop(stopped);
    }

    fn push_log(&self, entry: LogEntry) {
        if let Ok(mut log) = self.log.lock() {
            log.push(entry);
            if log.len() > MAX_LOG {
                let extra = log.len() - MAX_LOG;
                log.drain(..extra);
            }
        }
    }
}

/// How long `wait` still reads the output of a git that has exited.
const LINGER: Duration = Duration::from_millis(200);

/// Write `input` to git's stdin, and wait until git exits. Gives its
/// status and what it wrote to stdout and stderr. `on_stderr` gets each
/// piece of stderr as it comes.
///
/// A hook can leave a process running in the background that holds git's
/// pipes open, so we can't wait for the end of the output. Once git has
/// exited, all it wrote is in the pipes, and we only read for a moment
/// longer. Another task reads and drops what the process writes after
/// that, because it would get a signal that kills it if we closed the
/// pipes.
async fn wait(
    mut child: Child,
    input: Option<&[u8]>,
    mut on_stderr: impl FnMut(&[u8]),
) -> Result<(ExitStatus, Vec<u8>, Vec<u8>)> {
    let stdin = child.stdin.take();
    let mut stdout = child.stdout.take().context("no stdout")?;
    let mut stderr = child.stderr.take().context("no stderr")?;
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let (status, ended) = {
        let write = async {
            if let (Some(mut stdin), Some(input)) = (stdin, input) {
                let _ = stdin.write_all(input).await;
                // Dropping stdin here closes it, so git sees the end.
            }
        };
        let read_out = async { while let Ok(1..) = stdout.read_buf(&mut out).await {} };
        let read_err = async {
            let mut read = 0;
            while let Ok(1..) = stderr.read_buf(&mut err).await {
                on_stderr(&err[read..]);
                read = err.len();
            }
        };
        // Write the input while reading the output, so a large patch can't
        // deadlock against git filling up its stdout pipe.
        let io = async { tokio::join!(write, read_out, read_err) };
        tokio::pin!(io);
        tokio::select! {
            _ = &mut io => (child.wait().await, true),
            status = child.wait() => {
                (status, tokio::time::timeout(LINGER, io).await.is_ok())
            }
        }
    };
    if !ended {
        tokio::spawn(async move {
            let (mut a, mut b) = (tokio::io::sink(), tokio::io::sink());
            let _ = tokio::join!(
                tokio::io::copy(&mut stdout, &mut a),
                tokio::io::copy(&mut stderr, &mut b)
            );
        });
    }
    Ok((status.context("git did not finish")?, out, err))
}

/// A running git command, from `Git::stream`. Dropping it before
/// `finish` kills git.
pub struct Stream {
    git: Git,
    command: String,
    child: tokio::process::Child,
    stdout: tokio::io::BufReader<tokio::process::ChildStdout>,
    stderr: tokio::task::JoinHandle<Vec<u8>>,
}

impl Stream {
    pub fn stdout(&mut self) -> &mut tokio::io::BufReader<tokio::process::ChildStdout> {
        &mut self.stdout
    }

    /// Wait for git to exit. Fails with git's message if it failed.
    pub async fn finish(mut self) -> Result<()> {
        // Git may still be writing. Read the rest, so it doesn't block on
        // a full pipe.
        tokio::io::copy(&mut self.stdout, &mut tokio::io::sink())
            .await
            .context("reading from git failed")?;
        let status = self.child.wait().await.context("git did not finish")?;
        let stderr = self.stderr.await.unwrap_or_default();
        let args = [OsStr::new(&self.command)];
        self.git
            .finish(
                &args,
                &RunOpts::default(),
                false,
                status,
                Vec::new(),
                &stderr,
            )
            .map(drop)
    }
}

/// A read-only git command that keeps running between requests, such as
/// `git cat-file --batch`, from `Git::start_process`. The caller writes
/// requests to its stdin and reads the answers from its stdout. Dropping
/// it kills git.
pub struct Process {
    name: String,
    generation: u64,
    child: tokio::process::Child,
    stdin: tokio::process::ChildStdin,
    stdout: tokio::io::BufReader<tokio::process::ChildStdout>,
    stderr: Arc<Mutex<Vec<u8>>>,
    stderr_task: tokio::task::JoinHandle<()>,
}

impl Process {
    /// Its stdin and stdout, which can be used at the same time.
    pub fn io(
        &mut self,
    ) -> (
        &mut tokio::process::ChildStdin,
        &mut tokio::io::BufReader<tokio::process::ChildStdout>,
    ) {
        (&mut self.stdin, &mut self.stdout)
    }

    /// Stop git after an answer that didn't come as expected, and make an
    /// error with what it wrote to stderr.
    pub async fn error(mut self, what: &str) -> anyhow::Error {
        // Once git is gone, its stderr ends, and the task has read all of
        // it. A program that git started, such as the `git fetch` for a
        // missing object in a partial clone, keeps stderr open until it
        // finishes too.
        let _ = self.child.kill().await;
        let _ = (&mut self.stderr_task).await;
        let stderr = self
            .stderr
            .lock()
            .map(|buf| String::from_utf8_lossy(&buf).trim().to_string())
            .unwrap_or_default();
        if stderr.is_empty() {
            anyhow::anyhow!("git {}: {what}", self.name)
        } else {
            anyhow::anyhow!("git {}: {what}:\n{stderr}", self.name)
        }
    }
}

/// Keep only the final state of each progress line, so the log doesn't fill
/// up with hundreds of "Receiving objects: 12%" updates.
fn clean_progress(s: &str) -> String {
    s.split('\n')
        .map(|line| {
            line.rsplit('\r')
                .find(|p| !p.trim().is_empty())
                .unwrap_or("")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The git subcommand, for error messages.
/// The git command that `args` run, for error messages. Settings given
/// with `-c` come before it.
fn first_arg(args: &[&OsStr]) -> String {
    let mut args = args.iter();
    while let Some(a) = args.next() {
        if *a != "-c" {
            return a.to_string_lossy().into_owned();
        }
        args.next();
    }
    String::new()
}

/// Quote arguments for display in the command log. Bytes that aren't
/// UTF-8 show up as replacement characters.
pub fn shell_join(args: &[&OsStr]) -> String {
    let words = args.iter().map(|a| a.as_bytes());
    // Only a NUL byte makes this fail, and git can't be run with one.
    let joined = shlex::bytes::try_join(words.clone())
        .unwrap_or_else(|_| words.collect::<Vec<_>>().join(&b' '));
    String::from_utf8_lossy(&joined).into_owned()
}

/// Quote a word for `sh`. The word can be any bytes, such as a path that
/// isn't UTF-8. Fails if it holds a NUL byte, which no shell can handle.
pub fn shell_quote(word: &[u8]) -> Result<Vec<u8>> {
    Ok(shlex::bytes::try_quote(word)?.into_owned())
}

#[cfg(test)]
mod tests {
    use bstr::BStr;

    use super::*;

    /// Check that `sh` turns each quoted word back into the original. On
    /// macOS `/bin/sh` is bash, so try that too where there is one.
    ///
    /// If the quoting is broken, the words below run shell builtins only,
    /// so nothing happens outside the shell. The shell runs in an empty
    /// directory, so a stray glob or redirect can't touch real files.
    #[test]
    fn quoting_survives_the_shell() {
        let words = [
            "abc",
            "",
            "a b",
            "it's",
            "/a/{b,c}",
            "~x",
            "x=~",
            "$(echo injected)",
            "`echo injected`",
            ";echo injected",
            "|echo injected",
            ">out",
            "a\nb",
            "line\nbreak",
            "tab\tx",
            "\"q\"",
            "!^#*?[a]",
            "caf\u{e9}",
        ];
        // Latin-1 "café" and a lone continuation byte, which aren't UTF-8.
        let mut words: Vec<&[u8]> = words.iter().map(|w| w.as_bytes()).collect();
        words.extend([&b"caf\xe9"[..], b"\x80x"]);
        let mut script: Vec<u8> = Vec::new();
        for w in &words {
            script.extend(b"printf '%s\\0' ");
            script.extend(shell_quote(w).expect("quote"));
            script.push(b'\n');
        }
        let mut expected: Vec<u8> = Vec::new();
        for w in &words {
            expected.extend(*w);
            expected.push(0);
        }
        let dir = tempfile::tempdir().expect("tempdir");
        for shell in [&["sh"][..], &["bash", "--posix"]] {
            let Ok(out) = std::process::Command::new(shell[0])
                .args(&shell[1..])
                .current_dir(dir.path())
                .arg("-c")
                .arg(OsStr::from_bytes(&script))
                .output()
            else {
                continue;
            };
            assert_eq!(BStr::new(&out.stdout), BStr::new(&expected), "{shell:?}");
        }
        assert!(shell_quote(b"a\0b").is_err());
    }

    #[test]
    fn git_never_gets_the_resume_token() {
        let cmd = Git::new(".").base_command();
        let token = cmd
            .get_envs()
            .find(|(k, _)| *k == OsStr::new(crate::resume::TOKEN));
        assert_eq!(token, Some((OsStr::new(crate::resume::TOKEN), None)));
    }

    #[test]
    fn progress_cleanup() {
        let s = "Counting: 1%\rCounting: 50%\rCounting: 100%, done.\nok\n";
        assert_eq!(clean_progress(s), "Counting: 100%, done.\nok\n");
    }
}
