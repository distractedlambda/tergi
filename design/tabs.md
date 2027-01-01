# The terminal's tab

tergi tells the terminal two things that it can show on tergi's tab or
pane. The title names the repository, its branch and what's going on in
it. The program status says whether tergi is working, done with an
operation, failed, or waiting for the user. Neither changes the screen
inside the terminal.

`App::title` and `App::program_status` in `src/app/tab.rs` decide what
to show. `terminal::set_title` in `src/terminal.rs` sends the title, and
`src/program_status.rs` builds the status reports. The loop in
`src/app/run.rs` sends each of them when it changes, after drawing a frame,
as it does with the pointer shape. `App::handle` never writes to the
terminal, so the tests can run any command.

## The title

```
tergi: project (main) · rebasing 2/5 · 1 conflict · Pull…
```

- `tergi:` comes first, because some terminals show only the title on
  the tab and nothing else would say which program the pane runs.
- The repository is the name of the working tree's folder.
- The branch is in parentheses. A detached HEAD shows as `detached at`
  and the short commit id. During a rebase, HEAD is detached, so the
  title names the branch being rebased, which git keeps in
  `rebase-merge/head-name`. An unborn branch has no ref yet, so its
  name comes from the working directory's status. That status also
  gives the branch if it loads before the refs do. Before either loads,
  the title has no branch.
- After a `·` come a rebase or a `git am` with its step, a merge,
  cherry-pick or revert that stopped, and the number of conflicted
  files.
- Last is the running operation, with the label the top bar shows. It
  shows up only after the operation has run for half a second
  (`SHOW_AFTER`). Most operations, such as staging a line, end sooner,
  and the tab would flicker for each one.

The title goes through `util::one_line`, which turns control characters
into spaces. A folder's name can hold any byte but `/`, and an escape
character in the title would end the sequence that carries it, or start
another one. `set_title` drops control characters again before it
writes, since that's where the sequence is built.

`terminal_title = false` in the config file turns the title off, and so
does the palette command "Stop setting the terminal's title". Then
`App::title` gives `None`, and the loop gives the terminal its own
title back.

### Setting it

The title goes out as OSC 0, ended with ST. OSC 0 sets both the window
title and the icon name. OSC 2 sets only the window title, but
iTerm2's tabs take their title from the icon name, and WezTerm prefers
the icon name for its tabs once a program has set it. Rex, kitty,
Ghostty, Alacritty, foot and VTE ignore the icon name.

Many terminals don't show the title as it is. kitty and WezTerm put it
in a template the user can change, iTerm2 adds the job's name, Ptyxis
adds ` — tergi` after it, and tmux shows it as the pane's title in its
status line. Konsole doesn't show it at all by default. Its tab already
reads `<folder> : tergi`. tergi doesn't use Konsole's OSC 30, which
would replace the user's format for the tab for the rest of the
session, nor screen's and tmux's `ESC k`, which in tmux would keep the
window's name after tergi quits.

### Giving it back

When tergi quits or hands the terminal to another program, the title
should go back to what it was. Asking the terminal for its title
(`CSI 21 t`) doesn't work in nearly any terminal, because a title an
attacker set could be read back as typed input. So tergi relies on two
other ways:

- Before the first title, `CSI 22;0 t` saves the terminal's title on
  xterm's title stack, and `CSI 23;0 t` brings it back. xterm, VTE,
  kitty, Alacritty, foot, iTerm2 and tmux have the stack. The `0` has to
  be there: tmux and Ghostty ignore the sequence without it.
- Rex, Ghostty, WezTerm, Konsole and Windows Terminal have no title
  stack, and the pop leaves tergi's title in place. So before bringing
  the title back, tergi sets an empty one. Rex, Ghostty, kitty and
  GNOME Terminal go back to their default title then, which in Rex
  names the program in the foreground and its folder. Where the stack
  works, the pop replaces the empty title right away.

WezTerm shows an empty title as an empty tab, so when `TERM_PROGRAM` is
`WezTerm`, tergi skips it, and the tab keeps tergi's title until the
shell sets another one. Shells don't always do that. fish sets the
title before each prompt, and so does Fedora's bash for a `TERM` that
starts with `xterm`, but zsh doesn't without a framework such as Oh My
Zsh.

`set_title(None)` does both, and only if a title was set. `restore`
calls it, so the title comes back when tergi quits, before it runs the
editor or stops for Ctrl+Z, and when it panics. The loop then forgets
the title it set, so the first frame after it gets the terminal back
saves the title and sets tergi's again. Vim and Neovim do the same.

## The program status

The [Program Status Protocol](https://www.superlogical.com/rex/docs/build/program-status)
(OSC 7501) lets a program tell the terminal what it's doing. Rex shows
a spinner on a tab that isn't focused while its program works, a mark
when it's blocked, and a mark in the session picker on sessions with
work that finished or waits for the user. iTerm2 3.7.5, kitty 0.50 and
Zellij 0.46 read it too. A terminal must ignore an OSC it doesn't know,
so tergi sends reports without asking first.

A report looks like this, with the message in base64:

```
ESC ] 7501 ; state=working:app=tergi:progress=45:msg=UHVsbDogUmVjZWl2aW5nIG9iamVjdHM= ESC \
```

Each report replaces the terminal's root record, the one with no `id`,
which stands for the program in the foreground. It has no `title`,
because the root record's label is the terminal's title.
`App::program_status` picks the first of these that holds:

1. **Working**, while an operation runs, once it has run for
   `SHOW_AFTER`, as in the title. The message is the operation's label,
   and the progress is the percentage in git's last progress line,
   such as 45 in `Receiving objects:  45% (9/20)`. The phase before
   the percentage goes in the message. Lines without a percentage only
   count things, and each new count would be another report, so they
   add nothing.
2. **Error**, after an operation failed, with its error as the message.
   An operation that git refused unless forced, such as deleting a
   branch that isn't fully merged, hasn't failed. tergi asks whether to
   force it instead (see `commands-and-input.md`), and the tab says
   nothing about it.
3. **Blocked**, while a rebase, merge, cherry-pick, revert or `git am`
   waits for the user to continue or abort it. The message is the
   banner's text, from `App::repo_state_text`. tergi leaves out `kind`,
   since none of the protocol's kinds (permission, question,
   credentials) fits.
4. **Done**, after an operation that took at least two seconds
   (`DONE_AFTER`) succeeded. The message is its label and the last line
   git printed. The user may have looked away from a fetch or push that
   took that long. The end of a quicker one isn't news.
5. **Idle** otherwise.

`App::finished` keeps how the last operation ended, as
`tab::Finished::after` decided, until the user next does something in
tergi: a key, a click, a scroll, a paste or the terminal getting focus.
The pointer moving over the pane doesn't count, and neither does a
resize. Starting another operation also forgets it.

The loop sends a report only when the status changes. Before the first
one, the terminal has no record from tergi, which is as good as idle,
so a tergi that never runs anything slow sends nothing. A message goes
through `util::one_line` and is cut to the 2048 bytes that every
terminal has to accept, because a terminal throws away a report whose
message holds a control character or is too long.

### When the terminal drops it

A terminal drops working and blocked records when its program exits or
the shell prints a prompt. Rex also drops them when another program
takes the foreground, such as the editor, or the shell after Ctrl+Z.
So after the loop gets the terminal back, it forgets what it reported,
and a working or blocked status goes out again. Idle doesn't, since a
missing record means the same.

Quitting sends no report. When the user quits with `q`, that key
already cleared a done or error record, and the terminal drops working
and blocked records when tergi exits. An idle record stays in Rex until
something replaces it, but Rex's docs only mention marks for work that
runs, waits for the user or finished.

### OSC 9;4

ConEmu's progress sequence, `OSC 9;4`, shows a progress bar in Windows
Terminal, GNOME Terminal, Ghostty, iTerm2, kitty and Konsole. tergi
doesn't send it. In Rex it adds nothing to OSC 7501, and older kitty,
foot and iTerm2 take any OSC 9 for a desktop notification and would
show one that reads `4;3`. Sending it safely would mean guessing the
terminal from variables such as `TERM_PROGRAM`, and sending it again
every few seconds, since iTerm2 and Ghostty hide a bar after about 15
seconds without one.

## Tests

- The unit tests in `src/program_status.rs` build reports and check
  that messages become one short line. Those in `src/app/tab.rs` read
  git's progress lines and decide which operations count as finished.
  `one_line` in `src/util.rs` has a property test.
- `tests/tab.rs` checks the titles and statuses of the app in scratch
  repositories: the branch, a detached HEAD, an unborn branch, a folder
  name with control characters, a stopped merge and rebase, an
  operation while it runs, a slow one that's done until a key, a quick
  one, a failure that comes before blocked, and the setting.
- The rest of `tests/tab.rs` runs the tergi executable on a
  pseudo-terminal with the harness in `tests/common/pty.rs`.
  `sets_the_title_and_gives_it_back` checks that each stretch from
  saving the title to bringing it back ends with an empty title, once
  until Ctrl+Z and once until `q`. `wezterm_gets_no_empty_title` and
  `no_title_when_the_setting_is_off` check those cases, and
  `reports_a_stopped_merge_again_after_ctrl_z` checks that the blocked
  status goes out again.

We also checked by hand, with the debug build:

- In Rex 1.0.1, on a server of its own: the block's `title` method
  showed tergi's title, then an empty one after Ctrl+Z and after `q`.
  `program_status` showed the blocked merge, nothing while tergi was
  stopped, the same record after `fg`, and idle after the merge ended.
  Rex has no title stack (a pop after a push left the pushed-over
  title in place), and it ignores OSC 1.
- In tmux 3.5a, `#{pane_title}` went from the title the shell set to
  tergi's and back to the shell's after `q`.

## Known gaps

- What Rex's app draws for each state, and for an empty title, comes
  from its docs and from the user, not from a test. The checks above
  read the server's records.
- A terminal without a title stack loses the title that the shell set
  before tergi started, until the shell sets one again.
- The title doesn't say which host tergi runs on, which matters when
  it runs over ssh in a terminal that doesn't show the host itself.
