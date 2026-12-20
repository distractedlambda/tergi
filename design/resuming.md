# Resuming after the terminal restarts

Some terminals, such as [Rex](https://www.superlogical.com/rex/docs),
can bring back the programs that ran in their panes after the terminal
restarts for an update, a crash or a reboot. The
[Program Resume Protocol](https://www.superlogical.com/rex/docs/build/program-resume)
(OSC 7577) lets a program tell the terminal which command brings it
back. tergi tells it the command that opens the same repository again.

The reports are built in `src/resume.rs`. The loop in `src/app/run.rs`
decides when to send them.

## The protocol

A terminal that supports the protocol puts a random token in
`OSC7577_TOKEN`, in the environment of the first program it starts in
each pane. Without the token there is nothing to prove a report with,
so tergi sends none.

A report is one escape sequence:

```
ESC ] 7577 ; pid=74877:time=1795543200:argv=dGVyZ2k=,L2hvbWUvdXNlci9zcmMvcHJvamVjdA==:mac=… ESC \
```

- `pid` is the process to bring back, which is tergi itself.
- `time` is when the report was made. A terminal ignores a report whose
  time is more than about a minute from its own clock, so that a
  recording of the output can't be played back later. Each report is
  built when it is sent, never saved.
- `argv` is the command, each argument in base64. An argument has to be
  UTF-8 without control characters.
- `mac` is the SHA-256 hash of the rest of the report, a colon and the
  token, in hex. The token itself never leaves tergi, so neither the
  screen nor a recording of it shows it.

A report with `clear=1` in place of `argv` tells the terminal to forget
the command.

## The command

tergi reports `tergi` and the full path of the working tree, such as
`tergi /home/user/src/project`. That path is the one `Repo::open`
found, so it's the top of the working tree even if tergi was started in
a folder below it.

The repository's path is in the command because the terminal may start
the command in another directory. Rex starts it where tergi ran, which
it reads from the system, but when that directory is gone, it starts it
where it would start a new shell. tergi might also have been started with
a relative path, such as `tergi ../other`. A rule in Rex's config can
still limit the path, with `rex.match.under`.

The report has no `cwd` key. A terminal that gets a `cwd` doesn't resume
the program once that directory is gone, but tergi only needs the
repository to be there. Without the key, Rex uses the directory tergi
ran in, so quitting the resumed tergi leaves the user in the shell where
they started it.

The command starts tergi the way it was started. It is `argv[0]`, then
`tergi` if that came as an argument, as in `terkit tergi`
(`Launch::command`, `terkit.md`), then the repository. `argv[0]` is
made absolute where it has to be:

- A name without a slash, such as `tergi`, was found on `PATH`, and the
  terminal looks it up on `PATH` again. A restart then runs the tergi
  that is installed then, such as a newer one.
- A relative path, such as `./target/debug/tergi`, is joined to the
  directory tergi runs in, because the protocol only takes absolute
  paths. The `.` components are left out, but the `..` ones stay, since
  removing them would change the path when a folder is a symbolic link.

Nothing follows symbolic links. `std::env::current_exe` would, on Linux,
and a link such as Homebrew's `bin/terkit`, which points into a folder
named after the version, would then stop working after an update. It
would also lose the name of the tool, when a link named `tergi` started
it.

A report can't carry a path that isn't UTF-8 or that holds a control
character. tergi sends `clear` in place of such a report, so that an
older command doesn't come back in its place. A report longer than 2048
bytes, the most that every terminal has to read, needs a path of about
1500 bytes. A terminal that can't read it ignores it, and then the
older command would stay, so tergi sends `clear` first and the report
after it. A terminal that can read longer reports takes the second one.

## When tergi reports

- At start, once the terminal is set up. That is after the repository
  opened, so a tergi that fails to start never reports.
- Each time the loop gets the terminal back from the editor or from
  Ctrl+Z (see `background-work.md`). In the meantime, the user may have
  run another program from the shell that reported for itself, and a
  terminal that keeps one command for each pane then forgets tergi's.
- `clear` only when the user quits, that is when the loop ends with
  `App::quit` set. A terminal that ends sends SIGHUP, and a closed pane
  makes reading the terminal fail, and these are exactly the times when
  the terminal needs the command. tergi has no handlers for SIGHUP or
  SIGTERM, so they end it without a `clear`. Rex forgets a command on
  its own about two seconds after its program exits.

## The token and the programs tergi starts

A program that reports should take the token away from everything it
starts, so that nothing it runs reports in its place. Rust 2024 makes
`std::env::remove_var` unsafe, and the crate forbids unsafe code, so
tergi can't take the token out of its own environment. Instead,
`Git::base_command` and the command that runs the editor each call
`env_remove(resume::TOKEN)`. A new place that starts a program needs
the same call. Everything git starts, such as hooks, ssh, credential
helpers and tergi's own `__seq-editor`, gets its environment from git,
so it doesn't get the token either.

## Rex

Rex only resumes a command that a rule in its config trusts. This one
trusts tergi in any repository under the home directory:

```lua
rex.set("resume.trust.tergi", {
  command = { "tergi", rex.match.under("~") },
})
```

`rex block call -b <block> program_resume_records` shows what a pane
would resume, and why Rex doesn't trust it if it doesn't. We checked
these things with Rex 1.0.1, in a server of its own with a state
folder and config from a scratch directory, by restarting it:

- tergi came back in the same pane, with the same repository, and
  reported again. Quitting it with `q` removed the record at once and
  left the shell in the directory tergi had been started in.
- A report wins over Rex's `detect` rules. Once tergi reports, rules
  that detect `tergi` by its command line no longer bring it back, and
  Rex gives its report the reason `flags_differ`. A config needs a rule
  like the one above. Keeping the `detect` rules next to it still
  brings back an older tergi that doesn't report.
- A tergi started by its path, such as `./target/debug/tergi`, reports
  that path. The rule above didn't trust it (`no_rule`), though Rex's
  docs say that a rule that names a program trusts a path that leads to
  it. A rule that names the path works.

## Tests

- The unit tests in `src/resume.rs` build the reports from the
  protocol's examples, whose hashes are real, and check the commands
  built from different `argv[0]`s and paths, the `clear` for a command
  that can't be reported, and the `clear` before a long one.
- `git_never_gets_the_resume_token` in `src/git/cli.rs` checks that
  `Git::base_command` takes the token away.
- `tests/resume.rs` runs the tergi executable on a pseudo-terminal from
  rustix and plays the terminal, with the harness in
  `tests/common/pty.rs`. It answers the last question of each query
  that tergi sends (`terminal-input.md`), for the terminal's
  attributes. `reports_until_the_user_quits` checks the
  report at start, another after Ctrl+Z, sending SIGCONT until it comes,
  and the `clear` after `q`. `a_hangup_keeps_the_report` sends SIGHUP
  and checks that no `clear` follows. `no_reports_without_a_token`
  checks that tergi stays quiet without a token. These tests start tergi
  as `terkit tergi`, except `a_link_reports_itself`, which starts it
  through a link named `tergi` and checks that the report names the
  link.

## Known gaps

- Only the repository comes back. The selection, the focused pane, a
  commit message being written and an open dialog start over. The
  hidden branches and folds come back because tergi saves them anyway
  (see `src/state.rs`). The protocol suggests a state file named in the
  command for anything more.
- No test opens the editor. Ctrl+Z goes through the same code to get
  the terminal back, but nothing checks that the editor doesn't get the
  token.
