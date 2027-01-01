# terkit, one executable for every tool

tergi isn't the only terminal tool here. They share a lot: reading the
terminal, themes, syntax highlighting, drawing text. So they are built
into one executable, terkit, the way busybox is, and each tool runs
when terkit is started under its name. tergi is one of them.

The code is in `src/tool.rs`, and `src/main.rs` calls it.

## Picking the tool

`tool::choose` looks at the whole command line:

1. When the file name of `argv[0]` is a tool's name, terkit runs that
   tool with all the arguments. That is how a link named `tergi` that
   points to terkit runs tergi. Only the file name counts, so
   `/usr/local/bin/tergi` and `./tergi` work too.
2. Otherwise, when the first argument is a tool's name, terkit runs that
   tool with the rest, as in `terkit tergi ~/src/project`. A shell
   script that runs `terkit tergi "$@"` works as a tool too.
3. Otherwise the arguments are terkit's own: `--help`, `--version` and
   `--install`. Anything else is an error, which says there is no such
   tool.

Names have to match exactly. Under its own name, a tool takes every
argument as its own, so `tergi tergi` opens a repository called
`tergi`.

`Launch` records how the tool was started: `argv[0]`, and whether the
tool's name came as an argument. A tool needs it in two places:

- Its help. `tool::parse` gives clap the name the user typed, so the
  usage line reads `tergi [PATH]` or `terkit tergi [PATH]`.
- The command that brings it back after the terminal restarts
  (`resuming.md`). `Launch::command` puts the tool's name back after
  `argv[0]` when it came as an argument.

`tool::run` starts Tokio for a tool, and prints an error that ends it
after the tool's name, as in `tergi: / is not inside a git repository`.

## Commands that git runs

Git runs terkit back while tergi rewrites history
(`rewriting-history.md`), as `<executable> __seq-editor <ours> <git's>`.
tergi names the executable by `std::env::current_exe`. On Linux that
is terkit's real path, after links, so it has no tool's name. `main`
looks for `__seq-editor` before it picks a tool, so it works under any
name.

## `--install`

`terkit --install [DIR]` makes a symbolic link to terkit in `DIR` for
each tool, named after the tool. `DIR` is terkit's own folder if it's
left out. A link in terkit's own folder points to `terkit` by name, so
the two keep working when the folder moves or is reached through
another link, as a package manager's folders often are. Elsewhere, a
link points to terkit's full path.

A link that's already there is replaced, in one step: the new link is
made under a temporary name and renamed over the old one. Any other
file is left alone, and terkit fails, since it may be a tergi from
before terkit, or another program.

The release tarballs from CI hold terkit and the same links
(`.github/workflows/ci.yml`). The workflow lists the tools itself, so
a new tool goes there as well as in `Tool::ALL`.

## Noticing an update

When another terkit takes the place of the running one, tergi says so
at the right end of the top bar until it's restarted. The code is in
`src/exe.rs`, and `draw_topbar` in `src/ui/draw.rs` draws the warning.

`Running::current` opens the executable when tergi starts and keeps it
open. Installers and linkers put a new file at the path, so the open
file still has the program that is running. `Running::watch` looks at
the path every two seconds in the background. When the file there isn't
the one from before, by its inode, size and modification time, it
compares the contents with the open file. Installing the same build
again is no update, so there is no warning for it. If the program that is
running comes back, the warning goes away. While there is no file at the
path, as in the middle of an update, nothing changes.

It checks the path rather than watching the folder with notify. The
folder may be one where much else changes, such as `target/debug`, or
may itself be replaced, which would end the watch. Looking at one file
costs next to nothing.

A file that was written to in place counts as updated without a
comparison, because the open file has the new contents too. Linux
doesn't let anyone write to an executable while it runs, but macOS does.

Only tergi does this. It's the tool that stays open for days.

## What the tools share

Every tool is a module of the one crate, and they share its modules:

- `terminal`: setting up and restoring the terminal, and reading its
  input (`terminal-input.md`). `terminal::take` handles what every
  tool does with the terminal's input, such as asking for its colors
  again, and passes on the rest.
- `terminal::session`: what every main loop does with the terminal. A
  `Session` takes the terminal and gives it back, waits for its colors
  before the first frame, draws frames, sends the title and the
  pointer's shape when they change, waits for input or a new size,
  gathers a burst of mouse moves for one frame, and
  lets an editor or the shell have the terminal for a while. It also
  sends the reports that bring the tool back. The loops themselves stay
  apart, since each tool waits for other things besides.
- `theme` and `highlight`: themes, and syntax highlighting.
- `ui::text`: measuring and drawing text (`text-width.md`).
- `ui::wheel`: the steps of the mouse wheel, with a diagonal swipe on a
  trackpad kept to one way.
- `ui::select`: what the mouse has selected, in terdown and tess. What a
  selection copies depends on the tool, so each has that itself.
- `config`: the config file, `~/.config/tergi/config.toml`. terdown
  reads the theme and a few other settings from it, and its own table,
  `[terdown]`. tess reads the theme and a few other settings.
  `config::follow` watches it for them.
- `resume`: the reports that bring a tool back.
- `ui::markdown`: drawing Markdown, for tergi's commit messages and for
  terdown's documents.

tergi's own code is in `app`, `git`, `watch` and `state`, and its main
loop is in `app/run.rs`. terdown's is in `terdown` (`terdown.md`),
and tess's in `tess` (`tess.md`).
terdiff shares more than the rest: it is tergi's `App` without a
repository, with only the detail pane, so its main loop is tergi's
too (`app::run::serve`). Its own code, in `terdiff`, reads, diffs and
watches what it compares (`terdiff.md`).

`terminal::setup` takes what to do with the mouse. Every tool takes it
(`Mouse::Capture`), for their clicks, and terdown and tess select
text themselves. `Mouse::Wheel` would leave it to the terminal, so that the
terminal can select text, with the wheel still scrolling.

## Tests

- The unit tests in `src/tool.rs` check which tool each command line
  picks, the commands that start a tool again, and that `--install`
  replaces links but nothing else.
- The unit tests in `src/exe.rs` replace a file in several ways and check
  which count as an update. `warns_when_terkit_was_updated` in
  `tests/ui.rs` checks the warning.
- `tests/terkit.rs` runs the executable: its help and its errors, the
  tools through links and by argument, and `--install`.
- `a_link_reports_itself` in `tests/resume.rs` runs tergi through a
  link named `tergi`. The rest of the tests in `tests/` that run tergi
  run `terkit tergi`.

## Known gaps

- On Linux, an update that leaves the old executable where it was, and
  only points a link such as `/usr/local/bin/terkit` at a new one, goes
  unnoticed. The path that Linux gives for the running executable is the
  one after links. macOS gives the link, so it works there.
- The config file is still tergi's, `~/.config/tergi/config.toml`.
- A link needs the exact name. A link called `tergi-dev` or `git-ui`
  runs terkit, not tergi. A shell script that runs `terkit tergi "$@"`
  works under any name.
