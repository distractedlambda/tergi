# tess, a pager

tess shows text from a file or a pipe in the terminal, and scrolls it
with less's and vim's keys. Lines don't wrap: a long one goes on past
the edge, and the view scrolls sideways to it. The text can get syntax
colors, from tergi's lexers. It is one of terkit's tools (`terkit.md`).

The code is in `src/tess/`: the state and the keys in `mod.rs`
(`Viewer`), the lines of the text in `text.rs`, drawing in `draw.rs`,
searching in `search.rs`, selecting with the mouse in `select.rs`, and
the command line and the main loop in `run.rs`. Much of it follows
terdown (`terdown.md`), which reads documents the same way: the keys,
the search prompt, the mouse and the bar.

## Where the text comes from

`run::open` reads what the command line names, before tess sets up the
terminal, so that a file that isn't there is an error on the command
line:

- A file is read all at once, and watched for changes as terdown
  watches its document, with `config::watch_file`. `r` reads it again
  by hand.
- Standard input, with `-` or with no file when it isn't a terminal, is
  read a piece at a time as it comes, by a thread of its own
  (`run::stream`), which sends each piece to the main loop. Reading
  blocks, and a pipe may never end, so it can't be done before the
  screen shows. When tess quits, the thread is left waiting, and the
  process ends around it.
- A file that isn't a regular one, such as a named pipe or the `<(...)`
  of a shell, is read a piece at a time too, and isn't watched.
- Standard input that is the terminal too, with `-`, is read up to its
  end, Ctrl+D, first, since the keys come from it afterwards.

When standard input isn't a terminal, the keys come from `/dev/tty`, or
on macOS from standard output (`terminal-input.md`).

The main loop takes in what else has come after each event before it
draws again, so a fast pipe doesn't draw a frame for every piece. It
takes at most 256 events, 16 MiB of a pipe, so that keys don't wait
behind a pipe that never stops.

When standard output isn't a terminal, tess copies what it reads to it
as it is, as less does, and doesn't touch the terminal.

## The lines

`Text` keeps the text as one string and where each line starts in it.
`Text::push` takes the next piece. Text that isn't UTF-8 shows as
U+FFFD, as `String::from_utf8_lossy` makes it, but a piece can end in
the middle of a character, so the bytes that may start one wait for the
next piece. The last line can be cut off too, and grows with the next
piece. A newline at the very end doesn't start another line. A carriage
return before a newline is part of the line end, so a file with
Windows's line ends looks as it should. Any other control character
shows as `�`, as tergi shows them in diffs.

Sideways scrolling stops at the end of the widest line, so `Text` keeps
that width. Each new line is measured as it comes. When the last line
grows, measuring goes on from its last cell, which may have grown too,
as with an accent. Otherwise a long line that comes in many pieces would
be measured from its start for each one. Most lines are ASCII, where
every byte is a cell and only tabs are wider than a column, so they skip
splitting into graphemes. Tabs reach multiples of `tab_width` from
tergi's config.

A file without newlines, such as minified JavaScript, can be one line of
many megabytes, so a frame only looks at the part of each line that's on
screen. `Text::part` finds its bytes, and the colors, the search's marks
and the drawing go by those. If the line is ASCII without tabs up to the
right edge, its columns are its bytes, and finding the part takes no
time. Otherwise it means splitting the line into graphemes from its
start to the right edge.

The view keeps its first line, `scroll`, and the columns scrolled off
the left, `hscroll`. Both stop where the text ends, as in terdown. `$`
scrolls sideways to the end of the widest line on screen, rather than
the widest in the text, which may be far away.

## Following the end

Going to the end, with `G`, End, or scrolling down onto the last line,
makes the view follow the end, as `tail -f` does: as more lines come,
the view stays at the bottom. Scrolling up, going to a line, and going
to a match stop that. The view doesn't follow at first, so a pipe whose
first lines take less than a screen still shows its top once more has
come.

When the file changes, the view keeps its first line, since an edit is
most likely where the reader is. If it follows the end, it stays at the
end, which suits a log that grows. When the new text starts with all of
the old, as a log's does, only the rest is split into lines and measured,
and the colors, the search's match and the selection stay.

## Colors

`--lang` names the language: a name or an extension, as the info string
of a code block in Markdown names one (`Language::named`), or else a
file's name (`Language::for_path`), such as `Makefile` or
`Cargo.lock`. `text`, `plain` and `none` turn colors off. Without
`--lang`, a file's language comes from its name, or from a `#!` line at
its top, as for a file in a diff (`highlight::language_of`). A pipe gets
only what its name gives, if it has a name, and standard input none.
The bar shows the language's name (`Language::name`).

The lexers always read a text from its start, which tergi's diffs do
too. `Viewer::lex` lexes the text before each frame when it has grown
or been replaced since. A text up to `DRAW_LEX_BYTES` (1 MiB) is lexed
then and there, so that it never shows plain. A larger one is lexed in
the background, on a copy of the text, by a `LexJob`, and shows plain
until its colors come back. Only one job runs at a time.

A pipe that brings a line now and then would have all its text lexed
again for each one, from the start. That took all of a core for 8 MiB of
Rust with a line every 20 ms. So while a pipe is open, its text is only
lexed again when the screen comes within 64 KiB (`LEX_AHEAD`) of the end
of what was lexed, or when there's twice as much as then
(`Viewer::colored`). When the pipe ends, the rest is lexed. A view that
follows the end of a pipe still has all of it lexed for each frame that
shows more.

The text in a pipe doesn't change once it has come, so the colors of
its start stay right while more comes, except near the end of what was
lexed, where a token may go on into what came after. The 64 KiB keep
that off the screen, and the next lexing gets it right. A file that
changes other than by growing gets new text, and `generation` counts
those, so that colors found for the text before are dropped.

Only the lines in the first 16 MiB get colors (`LEX_LIMIT`). That takes
about 60 ms to lex, and its tokens take up to about 50 MB, at 12 bytes
each. Lines past it are plain.

## Searching

`/` and `?` open the same prompt as terdown's, which searches as it's
typed, and `n` and `N` go on from the match the search is at if it's on
screen, and otherwise from the screen, as terdown's do. A query is plain
text, and it ignores case unless it has a capital letter, like vim's
`smartcase`. A match doesn't go past the end of its line.

terdown lists every match of a search before it goes to the first one.
A pager's text can be much larger, and keep growing, so tess doesn't
(`search.rs`). `Search::next` looks a line at a time from where it
starts, going on from the other end if it gets to one, and stops at the
first match. Drawing finds the matches on each line on screen. So there
is no count of the matches in the bar, only "No matches" while a query
finds none. Folding case goes a line at a time too. An ASCII line's
lowercase is as long as the line, so its matches are where they are in
the lowercase. Any other line keeps where each character's lowercase
starts, since some get longer.

While the query being typed has no match, each new piece of the text is
searched as it comes (`Search::arrived`), and only the piece, so that a
pipe with much to bring isn't searched from its start each time. The
first match to come is gone to, as if the query had been typed then. A
file that changes other than by growing is searched again from the
screen.

Every match gets the theme's `find` background, and the one the search
is at is drawn in reverse, as in terdown.

## Keys

The keys are terdown's, without links and headings, and a count can go
before some of them, as in less and vim: `20j` scrolls 20 lines, and
`120g` or `120G` puts line 120 at the top. `0` on its own scrolls to the
left edge, and after another digit it's part of the count. Esc gives up
the count, then the search's marks, and then quits. The bar shows the
count being typed.

`H` and `L` scroll sideways by half the view, and `#` shows or hides
the line numbers, which `-N` shows from the start. Their column is as
wide as the number of the last line, and it grows as a pipe brings more
lines.

## The mouse

tess takes the mouse (`Mouse::Capture`) for its wheel, which scrolls a
line, or with Shift a column. So the terminal can't select text in it,
and tess selects text itself, as terdown does: a drag selects from the
cell where the button went down to the one under the mouse, and when
the button comes up, tess copies the text with OSC 52. Dragging onto
the top line or the bar scrolls, and so does dragging past the left or
right edge of the text, to select more than a screen. It goes on for as
long as the mouse is held there ("Scrolling during a drag" in
`commands-and-input.md`). The lines between
the ends are copied whole, with their tabs, even where they're
scrolled off the screen. Characters that aren't drawn because they take
up no columns are copied too (`text-width.md`).

## The terminal's tab and resuming

The title is `tess: ` and the file's name, unless `terminal_title` is
off. In a terminal that supports the Program Resume Protocol, tess
reports the command that opens the same file again, by its full path,
with `--lang` and `--line-numbers` if they were given (`resuming.md`).
A pipe can't come back, so tess reports `clear` in its place.

## Tests

- The unit tests in `src/tess/text.rs` check how text splits into
  lines, pieces that end in the middle of a character, the widths of
  lines, and which part of a line is on screen. Property tests check
  that where a pipe splits the text doesn't change it or its widths,
  that it decodes as `String::from_utf8_lossy` does, and that the part of
  a line on screen has the same cells as the whole line does there.
- The unit tests in `src/tess/mod.rs` scroll and count, scroll
  sideways and toggle line numbers, follow the end as pieces come and
  as the file changes, type searches and go through their matches,
  lex small texts at once, large ones in the background and a pipe's
  again only when it's needed, and select and copy with the mouse,
  scrolling while it's held at an edge. A property test takes random steps, with
  keys, pieces of a pipe, new text, sizes, drags and the wheel, and
  checks that the view stays in the text and that drawing doesn't
  panic.
- `src/tess/search.rs` checks case, folding and where `n` and `N` go
  from, `src/tess/select.rs` what a selection copies, and
  `src/tess/draw.rs` a drawn frame, its colors, line numbers and bar, a
  search's marks and the selection. `src/tess/run.rs` checks the names
  that `--lang` takes.
- `tests/tess.rs` runs the executable on a pseudo-terminal: it colors a
  file in its language and shows it again after it's replaced, shows a
  pipe's first line before the rest has come, searches and shows line
  numbers, scrolls to the end while a drag is held on the bar, and
  reports the file by its full path. The test of a pipe
  runs tess in a session of its own, so that its `/dev/tty` is the
  pseudo-terminal. Perl sets that up, since macOS has no `setsid`
  command. Into a pipe, tess copies its input as it is.

## Known gaps

- Escape sequences in the text, such as the colors of `git log
  --color` or `ls --color`, show as control characters, `�[31m`. tess
  has nothing like less's `-R`.
- tess reads all of a pipe as it comes, and keeps all of it, unlike
  less, which reads only as far as the reader goes. So a pipe that
  never ends, such as `yes`, fills the memory. A file is read whole
  before it shows.
- A file that keeps changing, such as a busy log, shows again only once
  its writes stop for 100 ms, and then it's read whole again.
- Only the first 16 MiB get colors.
- In a line of many megabytes that isn't ASCII, or has tabs, each frame
  far to the right takes long, since it splits the line up from its
  start: about a third of a second at 10 MB in a dev build.
- Search takes plain text, not regular expressions, and keeps no
  history. There is no count of matches.
- tess shows one text. It has no list of files, marks, or a way to
  quit by itself when the text fits on one screen, as `less -F` does.
