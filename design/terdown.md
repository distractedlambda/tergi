# terdown, a reader for Markdown

terdown shows a Markdown document in the terminal, drawn the way tergi
draws commit messages, and scrolls it with less's and vim's keys. It is
one of terkit's tools (`terkit.md`). It reads the file again whenever
it changes, so it can show a document beside the editor that changes
it.

The code is in `src/terdown/`: the state and the keys in `mod.rs`
(`Viewer`), drawing in `draw.rs`, searching in `search.rs`, and the
command line and the main loop in `run.rs`. The document is drawn by
`ui::markdown::document`.

## Drawing the document

`markdown::document` uses the same renderer as commit messages
(`diffs.md`, "Drawing the message as Markdown"), so paragraphs wrap,
lists hang under their markers, code blocks keep their lines and get
syntax colors, and tables line up their columns. A `Flavor` changes
what a document needs differently from a commit message:

- **Headings** are in the accent color, after dim `#` marks that give
  their level, since a terminal can't make them bigger. A wrapped
  heading hangs under its first word. A blank line always comes before
  and after a heading, which `Renderer::gap` asks for. Otherwise a
  blank line goes where the text has one, as in messages: that keeps a
  list right under the line that introduces it.
- **Reference definitions** are hidden, as Markdown hides them, so
  every link but an autolink is followed by its address. A message
  shows them where they were written instead.
- **Strikethrough** works with `~~`, as on GitHub. Subscripts are on,
  so that a single `~` makes a subscript and not a strikethrough, and a
  subscript is drawn as it was written, tildes and all. So the text
  between `~/a` and `~/b` stays as it is, which is why messages leave
  strikethrough out.
- **GitHub's alerts**, such as `> [!WARNING]`, get a label line and a
  bar in their color: the accent for notes, and the theme's colors for
  success, warnings and errors for tips, warnings and cautions.
  Important ones are magenta (`Theme::rename_fg`).
- **Front matter**, YAML between `---` lines or TOML between `+++`
  lines at the very start, is drawn as code in its language.
- **HTML comments** are hidden, whether they are blocks or inline.
  Other HTML is shown as written.
- **Trailers** aren't looked for.

`Rendered` also says, for each line, where its block starts in the text,
how wide the quote bars, markers and code's indent in front of it are,
and whether it goes on from the line before, which wrapped. It also
lists the lines that start headings, with the anchors that links name
them by, and the links, with where each one goes and the columns it's
drawn on, line by line. A link's address after it counts as part of
it, and an image in a link is part of the link.

A heading's anchor is the one GitHub gives it, as github-slugger makes
them: its text in lowercase, without punctuation, with `-` for each
space, and a number after it if an earlier heading had the same anchor.

## Width and position

Lines wrap to the terminal less a column on each side, but no wider
than `[terdown] text_width` in the config, 100 by default, since long
lines are hard to read. 0 wraps to the terminal. Code blocks and
tables don't wrap, and `h` and `l` scroll the whole document sideways,
as far as the end of its widest line.

`Viewer::layout` draws the document again when the width to wrap to
changes, and after the settings or the terminal's colors change. The
top line stays: before drawing again, `anchor` notes the block the top
line is in, as its start in the text, and how many lines into it the
top line is. Afterwards the view starts that many lines into the same
block, or at its last line if it got shorter.

When the file changes, the text is different, so blocks start
elsewhere. The view keeps its line number instead, since an edit is
most likely where the reader is looking.

## Searching

`/` and `?` open a prompt in the bar, a single-line `TextArea`, to
search down or up. Search looks through the drawn lines, not the
Markdown (`search.rs`). That is what the reader sees and wants to find:
a link's address, a word that was bold, a heading's text. It leaves out
quote bars, list markers and heading marks, from `Rendered::prefixes`,
so a search for `#` doesn't find every heading. Lines that wrapped are
joined again, with a space where the wrap took the place of one
(`Rendered::wrapped`), so a phrase is found wherever the wrap fell.
That also makes the matches the same at any width, which is what lets
the current match keep its number when the width changes. Lines that
are apart in the text, such as the lines of code, aren't joined. A
query is plain text, and it ignores case unless it has a capital
letter, like vim's `smartcase`.

The search runs again on each key, which is quick for any document
someone reads in a terminal. The view follows the first match from
where it was when the prompt opened: down from the top line of that
screen, or up from its bottom line, so a match already on screen comes
first. If there's none, the view goes back there, as it does on Esc,
which also brings back the search from before. The place to go back to
is kept across a new width the way the top line is.

`n` and `N` go on from the current match if it's on screen, and
otherwise from the screen, as the prompt does. A match comes into view
in the middle of the screen if it isn't all on it, and sideways if it's
in code past the edge. Going past an end goes on from the other, and
says so in the bar, as vim does. When the file changes, the matches
move, so there is no current match until the next `n`.

Every match gets the theme's `find` background, a tint of the palette's
yellow, and keeps its text colors. The current match is drawn in
reverse, as less draws every match: that stands out from a tint in
every palette, and its text keeps the contrast it had. A yellow strong
enough to stand out would be too light under light text in a dark
palette and too dark under dark text in a light one.

## Reading the file

`run` reads the file before it sets up the terminal, so a missing file
is an error on the command line. With no file, or with `-`, it reads
standard input when that isn't a terminal. The keys then come from
`/dev/tty` (`terminal-input.md`), which mio can't wait on in macOS, so
there terdown can't read standard input.

`config::watch_file` watches the file. It is the watcher of the config
file (`config-and-themes.md`), which only reads the bytes now, so it
watches the folder for changes to the name, waits for the writes to
settle and reads the file again. That catches editors that save by
renaming another file over it. A file that is missing for a moment is
ignored. `r` reads the file again by hand. terdown watches the config
file too, for a new theme or text width.

When standard output isn't a terminal, terdown prints the document as
plain text, wrapped to the text width, and doesn't touch the terminal.

## The mouse

tergi takes the mouse, but a reader is for reading, and copying text
out of it is common. So terdown sets the terminal up with
`Mouse::Wheel`, which leaves the mouse to the terminal, which can then
select text. It turns on mode 1007, alternate scroll, in which the
terminal sends the up and down arrow keys for the wheel on the
alternate screen, so the wheel still scrolls. Many terminals do that
without being asked. terdown saves the mode first (`CSI ? 1007 s`) and
puts it back when it ends (`CSI ? 1007 r`), so that a terminal that did
it anyway goes on doing it.

## The terminal's tab and resuming

The title is `terdown: ` and the file's name, unless
`terminal_title` is off. In a terminal that supports the Program Resume
Protocol, terdown reports the command that opens the same file again,
by its full path (`resuming.md`). A document from standard input can't
come back, so it reports `clear` in its place. terdown reports no
program status, since it is never busy.

## Tests

- The unit tests in `src/ui/markdown.rs` check each difference of the
  document flavor, the blocks of the lines, and the headings, and
  `any_text_draws` runs documents too.
- The unit tests in `src/terdown/mod.rs` check scrolling and its
  limits, the jumps between headings, sideways scrolling, wrapping to
  the text width, and keeping the place across new widths, settings
  and text. They also type searches: following the first match,
  cancelling, `n` and `N` in both directions, and the current match
  across a new width. `src/terdown/draw.rs` checks a drawn frame, its
  bar, and a search's marks and prompt.
- The unit tests in `src/terdown/search.rs` check matches across
  wraps, case, what's left out, wide letters, and where `n` goes from.
  A property test checks that the width doesn't change the matches.
- `tests/terdown.rs` runs the executable on a pseudo-terminal: it
  draws the file, leaves the mouse to the terminal and puts mode 1007
  back, shows the file again after it's replaced, searches it, and
  reports the file by its full path. Into a pipe, it prints plain
  text.

## Known gaps

- There is no way to follow a link.
- Search takes plain text, not regular expressions, and keeps no
  history of what was searched for.
- Images show their text and address, and HTML other than comments
  shows as written.
- Footnotes, math and definition lists aren't parsed, so they show as
  written.
- Tables don't wrap. A wide one scrolls sideways with everything else.
- A file deleted while terdown shows it stays on screen as it was.
