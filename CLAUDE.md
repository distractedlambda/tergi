# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

tergi is a terminal git client initially modeled on Sublime Merge, written in Rust
with ratatui, crossterm and Tokio. It is one of the tools in terkit, a
single executable that runs each tool under its own name, the way
busybox does. `README.md` describes what they do from
the user's side, and `todo/bugs.md` lists known bugs that nobody has fixed
yet. `design/` explains how each part works inside. `design/README.md`
lists the documents. Read the one for the part you are changing.

## Reporting bugs you find

When you notice a bug that `todo/bugs.md` doesn't mention, add it there,
even if it has nothing to do with your current task. Describe what goes
wrong, how to make it happen, and where in the code the cause is, if you
know. Commit the entry on its own. When you fix a bug that is listed
there, remove its entry in the same commit as the fix.

## Building and testing

Build and test inside the dev image from `dev/Containerfile`, not on the
host. The image has Rust, clippy, rustfmt, tmux, and a git new enough for
the reftable tests. It also sets a system-wide git identity, which the
tests need. Run these commands inside it:

```sh
cargo build
cargo test
cargo test --test integration ui::                        # one test file
cargo test --test integration staging::some_test_name     # one test
cargo test --lib git::patch                                # unit tests in one module
cargo clippy --all-targets
cargo fmt
```

Clippy lints are set in `Cargo.toml`. `unwrap_used` warns outside tests,
and `unsafe_code` is forbidden. Both dev and release builds use
`panic = "abort"`.

`.github/workflows/ci.yml` runs the tests on Linux and macOS and builds
release binaries with the `dist` profile, all on Linux. The macOS binary
is cross-compiled against the stub SDK that `dev/macos-sdk.sh` makes,
and its header says how to do the same by hand. For each push to `main`,
CI also makes a prerelease with the binaries. That doesn't wait for the
macOS job, because GitHub's macOS runners are unreliable. CI names the
Rust version itself, so change it there too when you update the one in
`dev/Containerfile`.

Code is formatted with rustfmt's default settings. `rustfmt.toml` is empty
so that nobody's personal config applies. `tests/fmt.rs` runs
`cargo fmt --check`, so `cargo test` fails until you run `cargo fmt`.

To try the app by hand, run it inside tmux in the dev container, so you
can send it keys and capture the screen. Start it as `terkit tergi`.

## Architecture

### terkit and its tools

The crate builds one executable, `terkit`. `src/tool.rs` picks the tool
from the name terkit was started under, such as a link named `tergi`,
or else from the first argument, as in `terkit tergi`. `terkit
--install` makes the links (`design/terkit.md`). Each tool's code is a
module of the crate, and they share `terminal`, `theme`, `highlight`,
`ui::text`, `ui::markdown` and `config`. To add a tool, add it to
`Tool`, call its main function from `src/main.rs`, and add it to the
links that `.github/workflows/ci.yml` packs.

terdown, a reader for Markdown, is in `src/terdown/`
(`design/terdown.md`). It draws a document with
`ui::markdown::document`, the renderer of commit messages with a few
changes that documents need. Its loop is much simpler than tergi's:
the only background work is watching the file, finding the Markdown
files in a folder for its tree (`src/terdown/find.rs`), and running
Rex's command line for links (`src/rex.rs`).

tess, a pager, is in `src/tess/` (`design/tess.md`). It doesn't wrap
lines, and colors the text with `highlight`. Its loop is terdown's,
with a thread that reads a pipe as it comes, and lexing in the
background for large texts.

terdiff, which compares two files or folders, is tergi's `App` without
a repository (`design/terdiff.md`). When `App::terdiff` is set, the
detail pane fills the window and shows `Source::Paths`, which
`src/terdiff/` reads, diffs and watches, and `terdiff::allows` keeps
the commands to those that don't need a repository. Code that touches
the repository, the history or the other panes has to leave terdiff
alone, as `start`, `refresh` and `layout` do.

The rest of this section is about tergi.

### Event loop

`app/run.rs` runs one loop. It draws a frame, waits for either a terminal
event or an `AppEvent` from `App::next`, then handles that event and
everything else already queued before it draws again.

All slow work happens in background Tokio tasks that the `App` owns in a
`JoinSet` (`App::spawn`). Tasks send their results back as `AppEvent`s
over an unbounded channel. If a task panics, the panic comes back out of
`App::next` or `App::try_recv`. Blocking work, such as diffing or
parsing a large diff, goes through `util::blocking`.

`App::handle` and everything it calls are plain functions, so handling
an event never waits for git. When a handler needs to read something
from git first, it uses `App::spawn_read`. That runs the read in the
background and applies the result when it comes back as an event. The
user may have moved on by then, so the code that applies it checks that
its target is still there.

Refs and working directory loads run one at a time, which `Reload`
keeps track of. A refresh that arrives while a load is running makes it
run once more afterwards instead of starting a second copy. The history
walk and syntax highlighting number their requests with
`util::Generation` and drop results from older requests. The running
walk holds a clone of its counter and stops, killing its git, as soon
as a newer walk starts. Commit details go through a watch channel that
only keeps the newest request. A newer request drops the load that is
running.

The history selection is a commit id (`Selected`), not a row, because a
reload can move rows around while it runs. Anything else that outlives
the event that created it follows the same rule. The sidebar finds its
selected ref again by name after a reload, planner rows are found by
commit id, and a staging `Unit` names its file by path and keeps the
diff that its hunks and lines came from.

### Reading the terminal

Crossterm and ratatui draw, but tergi reads the terminal's input
itself, on a thread in `src/terminal/reader.rs`, with a parser copied
from crossterm's in `src/terminal/parse.rs`. Crossterm's parser can't
read the terminal's answers and reports, such as its colors for the
`terminal` theme (`design/terminal-input.md`). Keys and mouse events
still come out as crossterm's `Event`s. Don't use crossterm functions
that read the terminal, such as `cursor::position` or ratatui's
`Terminal::clear`, which calls it.

### Everything goes through the git CLI

- Every read and write runs the `git` executable through `git/cli.rs`.
  That way hooks, signing, credential helpers and the user's config
  behave as they do on the command line. `Git` keeps a log of the
  commands that change something, which the `@` overlay shows.
- The history walk in `git/log.rs` reads `git log` as it comes through
  `Git::stream`, and stops git when a newer walk replaces it. Commit
  diffs in `git/commit.rs` ask a `git diff-tree --stdin` and a
  `git cat-file --batch` that keep running between loads, so moving
  through the history doesn't start git for every commit. They get the
  files and their hunks from the first and the old side of each file
  from the second. As in the working directory, the hunks are git's,
  which follow the user's `diff.algorithm` and the `diff` attribute.
  `App::refresh` stops those processes, so the next load sees a
  changed config.
- Operations that change the repository go through `App::spawn_op`. Only
  one can run at a time. When it finishes, the app shows the result,
  applies its `After` action and refreshes everything.

### tergi calls itself

`main` checks for a special mode before picking a tool, because git
runs the terkit executable back, by its path. History rewriting runs `git rebase -i`
with `GIT_SEQUENCE_EDITOR` set to `terkit __seq-editor <todo>`, which
swaps in a todo list that tergi wrote. Rewords and squashes use
`exec git commit --amend -F <file>` lines, so git never opens an editor
(`git/rebase.rs`).

tergi never answers prompts from git or ssh. `Git::base_command` makes
them fail instead of asking on the terminal (`design/running-git.md`).

Integration tests set `repo.exe` to `CARGO_BIN_EXE_terkit`, because the
current executable there is the test runner.

### Resuming after the terminal restarts

In a terminal that sets `OSC7577_TOKEN`, such as Rex, tergi reports the
command that opens the same repository again (`src/resume.rs`,
`design/resuming.md`). Nothing tergi starts may get the token, and the
crate can't remove it from its own environment without unsafe code, so
every place that starts a program calls `env_remove(resume::TOKEN)`, as
`Git::base_command` does.

### The terminal's tab

tergi sets the terminal's title and reports what it's doing with the
Program Status Protocol (OSC 7501). `App::title` and
`App::program_status` in `app/tab.rs` decide what to show, and the main
loop sends each when it changes. `terminal::restore` gives the title
back (`design/tabs.md`).

### Commands and actions

`app/cmd.rs` defines `Cmd`, every action the user can take. Each pane
builds a list of `ActionDef`s from the current selection
(`App::actions`). That one list drives key handling, right-click menus,
the `?` help, the hint bar and the command palette. To add a feature,
add a `Cmd` variant, list it in the right pane's actions, and handle it
in `run_cmd`. Destructive commands ask first through `confirm_for`.

### Detail pane and drawing

`app/doc.rs` flattens a commit's diff, or the staging view, into a list
of `Row`s so it can be scrolled and drawn quickly. Line staging builds a
partial patch in `git/patch.rs` and feeds it to `git apply`. Syntax
highlighting (`highlight/`) lexes the files that come on screen while
drawing, so the frame already has their colors, up to a budget per
frame. Larger files go to a background worker, whose results are
matched to the current document by generation. Each language has its
own lexer, written with Logos. Colors come from lexing alone. The
lexers' patterns avoid large Unicode classes such as `\p{XID_Start}`,
which would add a lot of code to the executable. Callbacks look
characters up in a table instead (`highlight/unicode.rs`), which
`build.rs` makes. Identifiers that get no other color are colored by
their names. The highlighter always lexes the full text of each side of
a diff, never a hunk on its own, so a lexer may look ahead across lines.

`ui/draw.rs` draws in two phases. First it computes the layout and stores
it in `App::areas`. Between the phases, it gets the colors of the files
that came on screen. Then it draws and records clickable regions in
`App::hits` as `input::Target`s. Mouse handling in `app/input.rs` looks up
clicks in that hit list, so anything clickable must be registered while
drawing.

When the detail pane is scrolled into a file, its top row shows the
file's header (`Detail::sticky_header`) in place of the row at
`Detail::scroll`. Code that turns a screen row into a row of the
document without the hit list, or that scrolls a row into view, has to
allow for it, as `ensure_doc_visible` and dragging do.

Text is measured and drawn one grapheme at a time through `ui/text.rs`.
Use its `width`, `truncate`, `put` and `draw` rather than `len()`,
`chars().count()` or ratatui's `set_stringn`. `design/text-width.md`
explains the rules.

### File watching

`watch.rs` watches the working tree and the git directory, and it works
differently on Linux (inotify on each directory git doesn't ignore) and
macOS (FSEvents on the root). `design/watching.md` explains how it works
in detail. Read it before changing the watcher.

## Tests

- Unit tests live next to the code. Some use inline `insta` snapshots.
- Integration tests in `tests/` build scratch repositories with
  `common::Scratch`. Each file there is a module of `tests/main.rs`, so
  they all build into one binary and run at the same time. Cargo only
  finds a new file once you add it to the list in `tests/main.rs`.
- `tests/ui.rs` drives the whole `App` against a ratatui `TestBackend`
  with the `Ui` helper from `tests/common/ui.rs`. It sends real key and
  mouse events, and finds click targets through `App::hits`. The
  helper's `wait` handles events and draws until a condition holds,
  with a timeout. `wait_undrawn` doesn't draw, so the next `draw` is
  the first frame to show what the events changed.
- `tests/ui_props.rs` runs random sessions in the UI: keys, clicks,
  drags, resizes, palette commands, file edits and git commands behind
  the app's back. It has no model. It checks that nothing panics and
  that selections and cursors point at rows that exist.
- `dev/reference` has scripts that compare the lexers with the real
  lexers of their languages, such as clang's or Python's, in
  containers. They aren't part of `cargo test`. Run one with
  `dev/reference/run.sh <name>` on the host, where podman is, after
  changing its lexer. `dev/reference/README.md` explains them.
- Some tests need git 2.45 or newer for reftable repositories. With an
  older git they skip themselves.
- Property tests use `proptest`. The most important one is
  `tests/patch_props.rs`, which stages, unstages and discards random line
  selections with the real git and checks the result against a model.
  It does this both in a single step and in random sequences of steps
  over several files. Most property tests run 256 cases by default, and
  slow ones run fewer. Set `PROPTEST_CASES=5000` to search
  harder after changing the code they cover. When one fails, proptest
  saves the case under `proptest-regressions/`, in a file named after
  the test's path below `src/` or `tests/` (`tests/patch_props.rs`
  saves to `proptest-regressions/patch_props.txt`), and runs it first
  from then on. Check those files in.
- Property tests in `tests/` use `common::split_proptest!`, which splits
  their cases over several tests so that they run at the same time.
  `PROPTEST_CASES` still sets the total.
- The property tests that use the real git give each case a random set
  of git settings from `tests/common/settings.rs`, such as
  `diff.mnemonicPrefix` or `commit.cleanup`, because tergi runs git
  with the user's config. When you find another setting that changes
  what git prints or does, add it there.
