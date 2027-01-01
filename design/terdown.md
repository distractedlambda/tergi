# terdown, a reader for Markdown

terdown shows a Markdown document in the terminal, drawn the way tergi
draws commit messages, and scrolls it with less's and vim's keys. It is
one of terkit's tools (`terkit.md`). It reads the file again whenever
it changes, so it can show a document beside the editor that changes
it.

For a folder, or without a path when standard input is a terminal,
terdown shows a tree of the Markdown files in the folder to pick from.

The code is in `src/terdown/`: the state and the keys in `mod.rs`
(`Viewer`), drawing in `draw.rs`, searching in `search.rs`, where links
go in `link.rs`, the tree in `tree.rs`, finding the files for it in
`find.rs`, and the command line and the main loop in `run.rs`.
The document is drawn by `ui::markdown::document`, and `src/rex.rs`
asks Rex for panes.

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
move, so there is no current match until the next `n`. But while a
search is being typed, it goes to its first match in the new text, from
the screen on, as tess does, and Esc still goes back to where the view
was.

Every match gets the theme's `find` background, a tint of the palette's
yellow, and keeps its text colors. The current match is drawn in
reverse, as less draws every match: that stands out from a tint in
every palette, and its text keeps the contrast it had. A yellow strong
enough to stand out would be too light under light text in a dark
palette and too dark under dark text in a light one.

## Following links

Tab goes to the next link and Shift+Tab to the one before, the way `n`
goes through matches (`search::next`): from the link it's at if that
starts on screen, and otherwise from the screen. The link is drawn in
reverse, as the current match is, and the bar shows where it goes, as a
browser does. Enter follows it while it's on screen, and otherwise
still scrolls down a line. Esc lets go of it along with the search.

`link::target` reads where a link goes the way GitHub reads links in a
repository:

- A path is relative to the document's folder. Its `.` and `..` parts
  are taken out the way a browser does it, without looking at the files
  (`link::normalize`), and `%` with two hex digits stands for a byte.
  A query, after `?`, is no part of the file.
- The part after `#` names a heading by its anchor
  (`Rendered::anchors`). With no path before it, the heading is in the
  same document. An empty anchor, or `top` when no heading has it, is
  the top.
- A `file:` address names a file on this machine. Anything else with a
  scheme, such as `https:`, is an address for something else to open.

The viewer goes to a heading in its own document by itself. It looks
for the anchor as written and then in lowercase, since GitHub's anchors
are lowercase but people don't always write them that way. A link to
another file is for the main loop to open, since that means reading
it: `Viewer::follow` leaves a `Request`, which `run` picks up after the
event. `link::locate` finds the file. A folder opens its README, as
GitHub shows one under a folder's files, and a path that starts with
`/` and isn't there is looked for from the top of the git repository
the document is in, which is what it means on GitHub. terdown shows
Markdown files, by their extensions, and files without one, such as
`LICENSE`, which are most likely text. For any other link, or one whose
file can't be read, the bar says why it didn't open.

The document that a link leaves goes on a stack, with where the view
was in it, kept as `anchor` keeps the top line across widths, and the
link Tab was at. Backspace or Ctrl+O goes back to it. A link to a
heading in the same document counts too, so a table of contents can be
gone back to. Going back to another file reads it again, in case it
changed while nothing watched it. There is no stack to go forward
again. A search stays on in the next document, as in less.

When the viewer shows another file, the main loop (`Watched` in `run.rs`)
watches that one instead, and has the `Session` report the command that
opens it to the terminal. A change to the file before can still come in after that,
from a read that the old watcher had started, so each change carries
the number of the watch it came from, and those of an older watch are
dropped. `--anchor` starts terdown at a heading.

## The tree of a folder

`Viewer::browse` starts a viewer with a `Tree`, which is then on screen
in place of a document while `Viewer::browsing` is set.
`Viewer::shown` says which of them it is, and the main loop watches and
reports that. Opening a file from the tree goes through the same
`Request` as following a link, so Ctrl+click opens a pane in Rex.

Esc in a document goes back to the tree, after it cleared the search
and the link, and so does Backspace once there's no link left to go
back over. Following links and then going back to the tree selects the
file they led to, if it's in the tree. The document stays in the viewer
in the meantime, so opening the same file again is where the reader
left it. `q` quits from both.

**Finding the files** (`find.rs`) runs in the background, since a folder
may be a whole home directory. In a git repository, `git ls-files` gives
the files that git tracks or would add. That leaves out ignored folders
such as `node_modules`, which often have more Markdown than the project,
and it's faster than reading the folders. git doesn't list what's in
submodules and other repositories inside, so each of those gets a
`git ls-files` of its own. A folder that git ignores is read as if there
were no repository, since whoever names it wants to see what's in it.
Outside a repository, `read_folders` reads the folders and leaves out
hidden ones, and when it comes to a repository, git takes over there.
Links to folders aren't followed. Only files with a Markdown extension
count, although links also open files without one, since most of those
aren't documents.

The first listing fills the tree as it goes. Later ones replace the
files once they're done, so that the tree doesn't flicker. One listing
runs at a time, and a change during it causes one more after it.

`find::watch` watches the folders that Markdown files are in, one by
one, rather than everything below the folder, which in a repository
would include build output. A folder that appears in one of those is
watched too, so a file that comes a while after its folder is seen. The
files are also listed again each time the reader comes back to the
tree, and by `r`, for files in folders that aren't watched.

**The rows** are made from the files each time something changes
(`Tree::rebuild`). A folder's README comes first, then its other files,
then its folders, so what a folder says about itself isn't below
everything deeper. A folder with nothing but another folder in it shares
its row, and the folders on a row fold and open as one. The row is folded
if any of them is, and folding or opening it does the same to all of
them (`Tree::set_open`). So a folded row stays one folded row when a
file comes that splits it up. Folders start open, except for
repositories inside the folder, since a folder of projects would
otherwise be one very long list. The
selection is a path. When rows come or go, it stays at the same height
on screen, and when its file is gone, the folder it was in is selected
instead. Until the reader moves, nothing is selected by path, so the
first row stays selected while files are still found.

`/` filters the tree by the files' paths, with plain text and the case
rule of search. The filter has folds of its own, which start out empty,
so it also finds files in folded folders and leaves the folds as they
were. Enter opens the selected file, and the filter stays for the next
one until Esc.

When standard output isn't a terminal, terdown prints the files' paths
in the order of the tree.

## Reading the file

`run` reads the file before it sets up the terminal, so a missing file
is an error on the command line. With `-`, or with no path when standard
input isn't a terminal, it reads standard input. The keys then come from
`/dev/tty`, or on macOS from standard output (`terminal-input.md`).
However a document comes in, its bytes go through `text`, which takes
away a byte order mark at the start, since pulldown-cmark doesn't.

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

terdown takes the mouse (`Mouse::Capture`), as tergi does, so that a
click can follow a link. A left click on a link, or on the address
after it, follows it when the button comes up on the same link. With
Ctrl, the link opens in a new pane instead, in Rex (below). The link
under the mouse lights up in the theme's hover color, the bar shows
where it goes, and the pointer is a hand over it (OSC 22, as in tergi)
and a text cursor over the rest of the document. Each step of the wheel
scrolls a line, or with Shift a column. As in tergi, a step on one axis
is dropped for 100 ms after the other one scrolled, so that a
trackpad's diagonal swipe goes one way.

A terminal that reports the mouse doesn't select text, except with
Shift held in most of them. But a reader is for reading, and copying
text out of it is common, so terdown selects text itself
(`select.rs`). A drag selects from the cell where the button went down
to the one under the mouse, both included, and draws it in the theme's
selection color. Dragging onto the top line or onto the bar scrolls for
as long as the mouse is held there, to select more than a screen
("Scrolling during a drag" in `commands-and-input.md`).
When the button comes up, terdown copies the text with OSC 52, which
works over SSH too, if the terminal allows it, as Rex does. The
selection stays on screen until the next key or click. It goes by the
drawn lines, so a new width or new text takes it away.

What it copies is what search looks through. Quote bars, list markers,
heading marks and the indent of code are left out. Lines that wrapped
are joined again, with a space where the wrap took the place of one,
so a paragraph comes out as one line, however narrow the view. Other
lines end with a newline, and lose the blanks at their ends. Characters
that take up no columns, such as a zero-width space, aren't drawn, and
search skips them, but they are copied when they're between two cells
of the selection (`text-width.md`). The renderer keeps them in its lines
for that.

## Panes in Rex

In Rex, Ctrl+click opens a link's file in a new pane to the right, and
Ctrl+Shift+click in one below. The new pane runs another terdown, with
a stack of its own, so the document with the link stays as it was
beside it. No escape sequence asks a terminal for a pane, so terdown
runs Rex's command line, as `rex split` with the pane to split
(`rex.rs`). Rex names the pane that a program runs in in `REX_BLOCK`,
which is also how terdown knows that it runs in Rex. The `rex` it runs
is the one in `REX_BIN_DIR`, which goes with the server that runs the
pane. Rex puts that folder first on `PATH` too, but a shell's startup
files can change that. It passes `--autostart=false`, so that a `rex`
that can't reach the server says so instead of starting another one.

The new terdown starts in terdown's own folder, from the path that
started this one, made absolute but with symbolic links left alone, so
that terkit picks terdown again by the link's name (`rex::program`). It
gets the file by its full path, and `--anchor` for a heading. A link to
a heading in the same document opens that document in the pane.

`rex` runs in the background, since it waits for the server, and its
first line of errors comes back to the bar (`Next::Failed`). Outside
Rex, Ctrl+click follows the link in place.

A link with a scheme other than `file:`, such as a web page, goes to
`rex open`, which opens it on the computer that shows Rex, in its
browser. That works over SSH, where the machine terdown runs on may
have no browser at all. Outside Rex, the bar says it can't open the
link.

## The terminal's tab and resuming

The title is `terdown: ` and the name of the file or folder, unless
`terminal_title` is off. In a terminal that supports the Program Resume
Protocol, terdown reports the command that opens the same file again,
by its full path (`resuming.md`), or the folder while the tree is on
screen. A document from standard input can't
come back, so it reports `clear` in its place. terdown reports no
program status, since it is never busy.

## Tests

- The unit tests in `src/ui/markdown.rs` check each difference of the
  document flavor, the blocks of the lines, the headings and their
  anchors, and where links are drawn, and `any_text_draws` runs
  documents too.
- The unit tests in `src/terdown/mod.rs` check scrolling and its
  limits, the jumps between headings, sideways scrolling, wrapping to
  the text width, and keeping the place across new widths, settings
  and text. They also type searches: following the first match,
  cancelling, `n` and `N` in both directions, and the current match
  across a new width. They go through links with Tab, follow them to
  headings and to other files, and go back. `src/terdown/draw.rs`
  checks a drawn frame, its bar, a search's marks and prompt, the link
  Tab went to, the one under the mouse, and the selection. Clicks follow
  links, with Ctrl and Shift too, the wheel scrolls, and drags select
  text and copy it.
- The unit tests in `src/terdown/link.rs` check where links go, and
  the files they open. Those in `src/terdown/select.rs` check what a
  selection copies and the columns it marks. Those in `src/rex.rs`
  check the commands it runs, which `rex` it picks, and what the bar
  says when `rex` fails.
- The unit tests in `src/terdown/search.rs` check matches across
  wraps, case, what's left out, wide letters, and where `n` goes from.
  A property test checks that the width doesn't change the matches.
- The unit tests in `src/terdown/tree.rs` check the order of the rows,
  folding, the filter, scrolling, and what's selected as files come and
  go. Those in `src/terdown/find.rs` find files in plain folders,
  repositories, submodules and ignored folders, and watch for new ones.
  Those in `src/terdown/mod.rs` and `draw.rs` also go from the tree to
  documents and back, click in it, and draw it.
- `tests/terdown.rs` runs the executable on a pseudo-terminal: it
  draws the file, takes the mouse and gives it back, shows the file
  again after it's replaced, searches it, follows a link to another
  file and back, with keys and with a click, watching and reporting
  each file, copies what a drag selects, and reports the file by its
  full path. With a fake `rex` and Rex's variables, it checks the
  commands that Ctrl+click and a click on a web link run, and shows
  why one failed. It opens a file from a folder's tree, comes back, and
  shows a new file. Into a pipe, it prints plain text, or a folder's
  files.

## Known gaps

- Links open Markdown files and headings, and in Rex, web pages.
  Other files, such as pictures or source code, don't open. There is
  no stack to go forward again after going back.
- Search takes plain text, not regular expressions, and keeps no
  history of what was searched for.
- Images show their text and address, and HTML other than comments
  shows as written.
- Footnotes, math and definition lists aren't parsed, so they show as
  written.
- Tables don't wrap. A wide one scrolls sideways with everything else.
- A file deleted while terdown shows it stays on screen as it was.
- A document opened from the tree is reported to the terminal on its
  own, so after the terminal restarts, there's no tree to go back to.
- A file that appears in a folder that had no Markdown in it shows in
  the tree only when the files are listed again, by `r` or by coming
  back to the tree. So does a change to what git ignores.
