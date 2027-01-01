# Reading the terminal

Crossterm and ratatui draw tergi, but tergi reads the terminal's input
itself. Besides keys, mouse events and pastes, the input carries the
terminal's answers to tergi's questions, such as its colors, and its
reports, such as a switch to a light color scheme. Crossterm's reader
can't handle either. This document explains the thread that reads the
terminal, the parser, and the queries.

The code is in `src/terminal/`: the thread and the queries in
`reader.rs`, the parser in `parse.rs`, and the sequences that set the
terminal up in `mod.rs`. The main loop in `src/app/run.rs` decides when to
ask, and hands the answers to the app.

## Why not crossterm's reader

Crossterm's parser has two problems with what the terminal sends:

- It reads `ESC ]` as Alt+], and the rest of an OSC string as more
  keys. The answers to OSC 10, 11 and 4, which report the terminal's
  colors, are OSC strings, so they came out as a burst of keys.
- After `CSI ?`, it waits for a `u` or a `c`, the ends of the only two
  reports it knows. Any other report, such as the color scheme report
  `CSI ? 997 ; 1 n`, made it swallow every key until the user happened
  to type a `u` or a `c`.

Crossterm doesn't make its parser public, so we can't feed it bytes
either. `parse.rs` is a copy of crossterm 0.29's parser, with its MIT
license, changed to fix both problems. Keys and mouse events come out as
crossterm's `Event`s, as before, so the rest of tergi didn't change.

No other parser we found would have done instead (as of December 2026):

- Crossterm's main branch, unreleased since 0.29, no longer waits after
  a `CSI ?` report it doesn't know, but drops the color scheme report
  as an error and still reads `ESC ]` as Alt+]. A pull request that
  added color queries was closed without being merged.
- termina, Helix's terminal library, reports OSC answers, color scheme
  reports and DA1. But it only reads OSC 10 to 19, not the palette's
  OSC 4. It takes `ESC ]` for an OSC string at any time, so after Alt+]
  it holds back every key until a BEL or an ST comes. A `CSI ?` report
  with a final byte it doesn't know still swallows the keys after it.
  And its events are its own types, so all of tergi's key handling
  would have to change, or go through a translation.
- termwiz, WezTerm's library, reports keys, the mouse and pastes, and
  nothing else.
- Generic parsers of escape sequences, such as `vte`, split the input
  into sequences but don't know what keys they mean, which is most of
  what crossterm's parser does.

## The thread

`Reader::start` starts a thread that waits with mio until the terminal
has input, reads it, and sends what the parser makes of it over a Tokio
channel. `Reader::next` gives the main loop one `Input` at a time:

- `Input::Event`: a key, a mouse event, a paste or a focus change.
- `Input::Scheme`: the terminal switched to a dark or a light scheme.
- `Input::Answers`: the answers to a query, all at once.

The thread reads only as many bytes as `FIONREAD` says are waiting, so
`read` never blocks. That lets `Reader::stop` stop it at once: it wakes
the thread with a mio `Waker` and joins it. The main loop stops the
reader before it runs an editor or stops for Ctrl+Z, and starts it again
afterwards. Dropping crossterm's `EventStream` only asked its thread to
stop, without waiting for it. The parser goes
back and forth between threads, so a sequence that was cut off when the
thread stopped is finished when it starts again.

A thread is the way to do this without unsafe code, which tergi
forbids. Tokio's `AsyncFd` would let the main loop wait on the terminal
itself, with nothing to stop, but since Tokio 1.54 its constructors are
`unsafe`. Tokio's pipe type takes a file safely, but it wants the file in
non-blocking mode, and standard input shares that mode with the shell
and every program tergi starts. Tokio's own files read on a pool of
threads whose reads can't be called off, so one would take a key meant
for the editor.

`FIONREAD` also tells the parser whether more input is waiting after
what it read. A lone Esc at the end of the input is the Esc key only if
nothing more is waiting, since it could start a sequence.

Like crossterm, we read standard input when it is a terminal, and
`/dev/tty` otherwise. mio uses kqueue on macOS, which refuses `/dev/tty`
with `EINVAL`, though it takes the terminal's own device, such as
`/dev/ttys001`. So when mio can't wait on the first choice, `open` in
`reader.rs` tries standard output and then standard error. Terminals
open their device for reading and writing, and the shell passes it on as
standard input, output and error alike, so the keys can be read from any
of the three. A redirection, as in `2>/dev/ttys001`, opens it only for
writing, so `open` skips those. We don't open the device by its name
(`ttyname`) instead, because after `su` it still belongs to the other
user.

The window size comes from `SIGWINCH`, which `Session::next`
(`src/terminal/session.rs`) gets from Tokio and turns into an
`Event::Resize`, as crossterm did.

## Bursts of input

The mouse can send events faster than a tool draws, above all over a slow
connection. So when `Session::next` gives a mouse move, a drag or a step
of the wheel, the main loops pass it to `Session::burst`, which adds
every such event that has come since, up to 1000. They handle them all
before they draw again. Each event is still handled, so no step of the
wheel is lost. `Reader::next_if` takes what has come without waiting,
and keeps the first thing that doesn't belong to the burst for
`Reader::next`.

A key, a click, a paste or a focus change ends a burst, and gets a frame
of its own:

- Keys and clicks act on what is on screen, and some of that is only
  worked out while drawing: what can be clicked (`App::hits`), where the
  panes are, and how far a list can scroll. The command log, for example,
  opens with a scroll offset of `usize::MAX`, which the first frame
  brings into range.
- A key can quit, or start an editor, and what comes after it isn't for
  the tool then.

## The parser

`Parser::advance` takes bytes as they come and keeps the start of a
sequence that hasn't finished until the rest arrives, as crossterm's
does. Each byte goes into a buffer, and the buffer is parsed again. A
complete sequence gives its input and empties the buffer, one that
can't be parsed is dropped, and one that could still go on stays.

What changed from crossterm's:

- **Reports.** After `CSI` with `?`, `>` or `=`, the parser waits for a
  final byte (`@` to `~`) and drops reports it doesn't know whole. It
  knows the kitty keyboard protocol's flags (`CSI ? flags u`), the
  primary device attributes (`CSI ? … c`), and the color scheme
  reports (`CSI ? 997 ; 1 n` for dark and `; 2 n` for light).
- **Esc before another sequence.** Crossterm's parser takes `ESC ESC`
  for one Esc key. Over a slow connection, Esc often comes in one read
  with the sequence after it, and the rest of that sequence then came
  out as letters. No sequence we read starts with two ESC bytes, so the
  first is the Esc key and the second starts over.
- **OSC strings.** `ESC ]` starts an OSC string only while answers to a
  query are on their way, which `Expect` says. The string ends with ST
  (`ESC \`) or BEL. Otherwise `ESC ]` is still Alt+], which a terminal
  without the kitty keyboard protocol sends for it. The main thread
  starts the wait just before it sends a query, the answer to the last
  question ends it, and so does a timeout of five seconds, in case the
  terminal never answers.
- **`CSI … R`** is F3 with modifiers, never the cursor position, since
  tergi doesn't ask for it. Ratatui's `Terminal::clear` does ask, through
  crossterm, which would read the answer and the keys before it. So
  `terminal::clear` clears the screen and resets ratatui's buffers
  itself.
- In raw mode, `\n` is always Ctrl+J. Crossterm checked whether raw mode
  was on.

## Queries

`terminal::query` asks the terminal, in one write:

1. with `keyboard`, for the kitty keyboard protocol's flags (`CSI ? u`),
   which only terminals with the protocol answer,
2. for its text color and background (OSC 10 and 11),
3. for its 16 ANSI colors (OSC 4, one at a time),
4. for its primary device attributes (DA1, `CSI c`).

Every terminal answers DA1, and terminals answer in the order they're
asked. So the answer to DA1 means the terminal has said all it will.
The parser gathers the answers before it, and then gives them as one
`Answers`. `config-and-themes.md` explains what the colors become.

`Reader` sends one query at a time. A reason to ask while one is on its
way makes it ask once more after the answers come, since they may be out
of date by then. The main loop asks:

- **At startup and after an editor or Ctrl+Z**, with `keyboard`. It
  waits up to half a second for the answers before it draws, so that
  the first frame has the terminal's colors and no other theme flashes
  first. Input that comes in the meantime waits in `Reader`. Answers
  that come later still count. If the terminal has the kitty keyboard
  protocol, `terminal::enhance_keyboard` turns it on. Crossterm used to
  ask with its own query, `supports_keyboard_enhancement`, which read
  the terminal with crossterm's reader.
- **When the terminal reports a new color scheme.** `terminal::enter`
  turns on mode 2031, Contour's color palette update notifications,
  which Rex and others support.
- **When the terminal gets the focus back.** Rex reports a switch
  between dark and light, but not one from a dark theme to another, so
  this catches changes the user made in another window.

## Tests

- `src/terminal/parse.rs` checks parsing keys in the legacy encodings
  and the kitty protocol's, mouse events in each encoding, pastes, focus
  changes, sequences split between reads, Esc right before a sequence, reports that don't swallow the
  keys after them, gathering answers, `ESC ]` before and after a query,
  and the forms of colors.
- `shows_a_pipe_as_it_comes` in `tests/tess.rs` types keys while
  standard input is a pipe. On Linux they come from `/dev/tty`, and on
  macOS from standard output.
- The tests in `src/terminal/reader.rs` check that `next_if` keeps the
  input in order.
- `a_burst_of_mouse_moves_costs_few_frames` in `tests/terminal.rs` sends
  mouse moves and steps of the wheel to each tool while it's stopped, and
  counts the frames it draws once it goes on.
- `tests/terminal.rs` runs the executable on a pseudo-terminal with the
  harness in `tests/common/pty.rs`, which answers each query. In
  `the_theme_follows_the_terminal`, tergi draws in the colors it was
  given, turns the kitty protocol on, and asks again after a scheme
  report and after getting the focus back. A `q` right after a report
  still quits. `outside_rex_the_theme_is_tergis` checks that the colors
  stay unused outside Rex, and that the protocol stays off when the
  terminal doesn't answer its question.

## Known gaps

- On macOS, no key can be read when standard input isn't a terminal and
  neither standard output nor standard error is one that was opened for
  reading, as in `ls | tess >/dev/tty 2>/dev/null`. The tool then quits
  with "could not read from the terminal".
- Keys reach tergi as crossterm's `Event`s, so the parser can only
  report what those can say.
- A terminal that changes its colors without a scheme report, and
  without tergi losing the focus, isn't noticed until tergi gets the
  focus back.
- A terminal that never answers DA1 delays the first frame by half a
  second. Its late answers to OSC questions, if any, become keys after
  the five seconds of `Expect`.
