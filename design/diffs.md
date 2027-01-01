# Diffs and the detail pane

The detail pane on the right shows either a commit, with its message and
full diff, or the working directory, with its staged, unstaged,
untracked and conflicted files. This document explains where the diffs
come from, how the pane turns them into rows, and how word marks and
syntax colors are added.

The diff model and the parser for git's diffs are in
`src/git/diff.rs`. Commit diffs are in `src/git/commit.rs`, word marks in
`src/git/words.rs`, and syntax highlighting in `src/highlight/`. The
rows are built in `src/app/doc.rs` and drawn by `draw_doc` in
`src/ui/draw.rs`. How the working directory is loaded is in
`staging.md`.

## One model for both kinds of diff

Commit diffs and working directory diffs end up in the same types:

- A `FileDiff` is one file. It has the old and new path, either of which
  is `None` when the file was added or deleted. It also has the status,
  the modes and blob ids, and flags for binary files and diffs that were
  too large to show.
- A `Hunk` has the line ranges from its header, the section name git
  prints after the second `@@`, and its lines.
- A `DiffLine` is context, added or removed. It has its line numbers on
  each side, and a flag for a last line without a newline.

A `DiffLine` holds its text for display, with bad UTF-8 replaced. If the
line wasn't valid UTF-8, it also keeps the original bytes in `raw`. Line
staging needs those to build a patch that matches the file.

## Commit diffs

`commit::load` diffs a commit against its first parent, or against the
empty tree for a root commit. It asks two git processes that keep
running between loads:

1. `git diff-tree --stdin` gets a commit id on a line, and prints the
   commit's parents, author, committer and message, followed by the
   files that changed, three times over. `--raw` lists them with their
   modes, blob ids, and renames and copies. `--numstat` counts their
   lines, with `-` for a file that git calls binary. `-p` prints the
   patch, from which `parse_unified` reads the hunks.
2. `git cat-file --batch` gets the id of the old side of every text
   file and prints the blobs. The new side is the old one with the
   hunks applied (`file_texts`), as in the working directory (see
   "Syntax highlighting").

So the hunks are git's, as `git show` shows them, and a file's diff
reads the same in a commit as it did while it was staged. Both follow
the user's `diff.algorithm` and the `diff` attribute (see "Some files
aren't diffed" below), and neither runs textconv drivers (`PLUMBING`
in `staging.md`). Moving through the history loads a commit for
every row the user passes, so this has to be quick. Starting git takes
a few milliseconds, more on macOS and in repositories with many packs,
and once took up most of the time of a small commit. With the processes
already running, a small commit takes well under a millisecond on
Linux. Only the newest request is loaded (see below), so a slow disk
makes the pane lag behind, but never queues up work.

### The running git processes

`Git::start_process` starts a process like these, and `Git` keeps one
of each kind while it waits for the next request. A load takes it with
`take_process`, or starts one if there is none, and hands it back with
`put_process` only once it has read every answer in full. A load that
is dropped halfway, because a newer request came in, drops its process
too, which kills git. The next load then starts a new one. So no load
ever reads what was left of an earlier answer. Two loads at the same
time, such as the detail worker and "Show anyway", each get their own
process, and only one is kept afterwards.

`git cat-file --batch` starts each answer with the object's size, so we
know where it ends. `git diff-tree` doesn't mark the end of its file
list, and it prints nothing at all for a commit that isn't there. So
after each request, `diff_tree` sends the line `tergi`. Git prints
lines that don't start with an object id back as they are, and that
line marks the end of the answer. `read_answer` reads the answer by its
structure: the fields of the format, then the `--raw` entries, which
start with `:`, then the `--numstat` entries, which start with a digit
or `-`, then the patch, which starts with `diff --git` and goes on to
the end line. Anything else must be the end line, so a path that
contains `tergi` can't be mistaken for it. No line of a patch can be the
end line either: each line in a hunk starts with a space, `+`, `-` or
`\`, and the headers start with other words. A `--numstat` entry is the
two counts and the path, each followed by a tab, but a rename or copy
has no path there, and its two paths follow as fields of their own. A
path can end with a tab too, so only an empty path means a rename.

The requests take some care:

- A request with only the commit gives its parents as git sees them.
  A request that also names a commit to diff against makes git print
  that commit as the only parent. The commit object can list parents
  that git ignores, such as in a shallow clone, where the oldest commit
  is a root, so we never read the parents from the object.
- Git doesn't diff a merge against anything unless it is asked, so the
  first request gives a merge's parents and no files. A second request
  asks for the diff against the first parent.
- A request that names a commit to diff against grafts it onto the
  commit in git's memory, until git stops. A later request with only
  the commit then gets that parent too, and the diff against it. So
  `diff_against` sends those requests to a second `diff-tree`, kept
  under another name, where every request names the parent. The first
  one, which `diff_alone` asks, only ever gets bare commits. A
  comparison asks both at once, and so does a merge, whose stash
  parts are bare commits.
- With `--always`, git prints a commit even when it changed nothing.
  With `--root`, it diffs a root commit against the empty tree.

Git reads the config once, when it starts. It also reads the mailmap
and the replace refs only once. `App::refresh` calls `stop_processes`,
which stops the waiting processes and makes sure the busy ones aren't
kept. The next load starts new ones. Every change in the repository
or the working tree leads to a refresh, and so does the terminal
getting focus, which covers the user's global config. Moving through
the history doesn't refresh, so that's when the processes get reused.
Objects that appear while git runs aren't a problem. When git can't
find an object, it looks for new packs.

A process's pipes belong to the Tokio runtime that started it. The app
has only one runtime. Tests that aren't async share one too, from
`common::runtime`, so a `Git` never moves between runtimes.

Each process collects its stderr in the background, because git can
write to it at any time, such as a warning about the rename limit, and
would block once the pipe is full. When an answer doesn't come as
expected, `Process::error` kills git and puts the end of its stderr in
the error.

We use `git diff-tree` rather than `git diff`, because only it can keep
running and answer one request after another. It reads
`diff.renameLimit` from the config, but not `diff.renames`,
`diff.algorithm` or `diff.indentHeuristic`. So `start_diff_tree` reads
those with `diff::Settings` and passes them on, the way `git diff` would
use them, as the working directory's diffs do (`staging.md`). Renames,
copies and hunks then come out as `git show` shows them. Splitting a
commit needs each file to have one path, so `commit::load_plain`, which
loads `Source::Split`, asks two more `diff-tree`s, kept under their own
names (`Names`), which always get `--no-renames`. `diff-tree` doesn't
read `diff.relative`, `diff.ignoreSubmodules` or `diff.orderFile`
either, which is what we want.

We still need `--raw` next to the patch. The patch gives a file's ids
and modes in its `index` line, which a rename or copy without changes
doesn't have, nor does a change of mode alone, and splitting a commit
needs the ids and modes of whole files (`rewriting-history.md`). The
patch also shows a type change, such as a file that became a symbolic
link, as two files: the old one's deletion and the new one's creation.
`--raw` lists it once, as `T`. So `files_of` takes the files from
`--raw` and finds each one's hunks in the patch by its two paths. A
type change takes the deletion's and the creation's, joined into one
hunk that removes every old line and adds every new one.

Some files aren't diffed:

- Git decides which files are binary. The `diff` attribute says so,
  and the `binary` attribute unsets it. Without the attribute, a file
  with a NUL byte in the first 8000 bytes of either side is binary.
  `--numstat` gives `-` for the counts of a binary file, even when the
  patch has no `Binary files` line for it, such as for a rename without
  changes.
- A diff over 20,000 lines (`DEFAULT_LINE_LIMIT`) is marked too large.
  The user can ask for it anyway with Enter on the notice, which loads
  the commit again without the limit. Blobs of any size are diffed, so
  a big file with few lines, such as minified code, is shown.
- A submodule shows up as `Subproject commit <id>`, as git shows it,
  but has no texts.

A stash made with `--include-untracked` keeps its untracked files in a
third parent, a root commit with only those files. Diffing against the
first parent would leave them out. So when a commit has three parents,
the second request also asks about the second and third parents.
`is_stash` recognizes such a stash by their parents and the third
parent's message, and `load` adds the third parent's files as
untracked, with status `?`.

Files are sorted by path. The text of both sides is kept in
`FileTexts`, for syntax highlighting. terdiff compares files outside
any repository, so it diffs them itself, with imara-diff
(`terdiff.md`).

### Comparing two commits

While several commits are selected in the history, the pane shows the
changes between the two ends of the selection, from the commit lowest
down in the list to the one at the top. The commits in between don't
matter, so a selection with gaps shows the same as a range. The source is then
`Source::Compare`. `commit::compare` loads the upper commit with `base`
set to the lower one, and diffs their trees instead of diffing against
the parent. The two commits needn't be related, so this is how the
user compares branches. Sublime Merge does the same when two commits
are selected. The lower commit's own changes aren't in the diff, which
can surprise someone who selected a run of commits on one branch.

`App::show_selected` works out what the pane should show from the
history's selection. While exactly one commit is selected, it shows
that commit, even when the selected row has moved away from it.
Everything that changes the selection goes through it. `on_history`
calls it again when a walk ends without one of the selected commits,
since those are no longer selected then. It also does so while the pane
shows a comparison, because the ends may have swapped places.

### Loading commits one at a time

Moving quickly through the history asks for a lot of commits, and only
the last one matters. `request_commit` sends each request over a Tokio
watch channel, which only keeps the newest value. `detail_worker` loads
one commit at a time. When a new request comes in during a load, it
drops that load, which kills its git, and starts on the new one. The
diffing on the blocking thread can't be stopped, so it finishes, and
its result is thrown away. Requests only come when the selection or
the context setting changes, so a slow commit can't be stopped over and
over by refreshes.

Each request has a number. When a result comes back, the app checks the
number and the source against what the pane shows now, and drops the
result if either differs.

### Waiting for a commit

Most commits load in a few milliseconds. If the pane showed "Loading…"
as soon as the selection moved, it would flash that for a frame or two
on almost every move. So drawing keeps showing what the pane showed
before, until the new commit arrives or `DETAIL_GRACE` (150 ms) passes.
After that, the old contents stay but fade, which says they are out of
date. The working directory is the same at startup, before its first
load.

This only happens on screen. `keep_detail_picture` in `ui/draw.rs`
copies the pane's cells after each frame where the pane isn't waiting,
and draws them back over the pane while it waits. The rows and hits
already belong to the new commit, so clicks and keys can't act on the
old one. `App::update_detail_wait` notes when the wait started, and it
sends a tick when the grace period ends, so the fade shows up on time
even if nothing else happens. If the pane has moved or changed size
since the copy was made, the copy is no use. The pane then stays empty
during the grace period and shows "Loading…" after it.

## Reading git's diffs

The staged and unstaged diffs come from `git diff-index --cached` and
`git diff-files` (see "Loading the working directory" in `staging.md`),
and a commit's from `git diff-tree -p`. `parse_unified` reads them all.
The parser works on bytes, because git prints file contents and file
names as they are. A `FileDiff` keeps its paths as bytes too (see
`running-git.md`).

The parser relies on the line counts in each hunk header to know where
a hunk ends. A file can contain a line that starts with `diff --git`, so
guessing from the text would split the file in the wrong place. When a
line inside a hunk doesn't start with `+`, `-`, a space or `\`, the diff
is malformed. The parser then ends the hunk early and skips that line.

Combined diffs, which git prints for conflicted files, have one column
per parent. A removed `- item` then reads `--- item` and would look like
a file header. The parser skips everything in a combined diff until the
next `diff --git`.

Paths in `diff --git a/x b/y` lines are ambiguous when they contain
spaces and aren't quoted. `split_git_paths` assumes both sides have the
same length when the file isn't renamed, which is what git does too.
The `---`, `+++` and rename lines then fill in the real paths. Quoted
paths are unquoted with git's C-style rules.

## Lining up indented lines

A line diff only matches lines that are the same byte for byte. When
code is indented further, as when it's wrapped in a block, the indented
lines don't match their old selves, but a blank line or a lone `}`
among them still matches another copy of itself. That can split one
change into runs that don't line up, and an indented line then ends up
in another run than the line it came from, where it can't be paired
with it (see below). Wrapping a block that starts with a blank line in
a call does this, for instance:

```
 
-  lock.wait()
-  defer lock.post()
+  critical_section(lock) <| fun():
+    let x = get()
+    guard x
 
-  let x = get()
-  guard x
-
-  set(x)
-  x
+    set(x)
+    x
```

Here the new `let` and `guard` lines can't be paired with the old ones.
`realign` turns this into the removed `lock.wait()`, `defer lock.post()`
and blank line, the added `critical_section` line, then `let` and
`guard` removed and added again with more spaces, the blank line as
context, and `set` and `x` the same way. The test
`indented_lines_go_with_their_old_selves` checks this.

So every diff goes through `realign` in `src/git/align.rs`, hunk by
hunk, in `parse_unified` or terdiff's `diff_texts`. It diffs the lines
from a hunk's first changed line to its last once more, with each line
compared without its spaces (the words in it are kept apart, so `a b`
and `ab` still differ), much like `git diff -w`. Lines that match that
way but differ in their spaces become a run of removed lines with the
added lines after it. The hunk takes the new lines only when they put
at least one such line next to its old self, change no more lines than
git's did, and still start and end with a changed line, so that the
context around them is git's. Most hunks have no added line that
matches a removed one without its spaces, and those are left alone
without a second diff.

The new lines are the same lines on each side, in the same order, so a
hunk still applies as it is, and staging builds patches from it as from
git's. Its header doesn't change. The counts of added and removed lines
are of the lines the pane shows, so they can be lower than git's.

## Rows

The pane can show thousands of lines, and it has to scroll and redraw
quickly. So `Detail::rebuild` flattens everything into a list of `Row`s
once, and drawing only looks at the rows on screen. A row refers to its
file, hunk and line by index. It doesn't copy any text.

The kinds of row are:

- `MessageBox`: the working directory's message box, which is always
  the first row there. See "The commit message" below.
- `Meta`: a line of the commit header, such as the subject, author or
  parents. Some of them can be clicked, for example to copy the hash or
  jump to a parent.
- `Section`: a heading such as "Staged changes".
- `File`: a file header.
- `Notice`: a line in place of a diff, such as "Binary file". A file
  whose contents didn't change (`FileDiff::same_contents`) says how it
  changed instead, such as "Renamed without changes", even when it's
  binary.
- `Hunk` and `Line`: a hunk header and one diff line.
- `HunkEnd`: a thin bar under each hunk, which the user drags to move
  the hunk's bottom edge. It isn't a stop for j and k, but a click puts
  the cursor there, and then it counts as part of the hunk.
- `Split`: a row with a line on each side. The side-by-side view puts
  every line on one of these. The unified view uses them for a removed
  line and the added line it was changed into, when it shows the two as
  one line because words were only added or only removed (see "One line
  for a pair" below).
- `Blank` and `Empty`: spacing, and placeholders such as "Loading…".

`push_rows` builds the rows of a hunk's lines in both views. In the
side-by-side view, it puts each removed line next to the added line
that the word marks paired it with (see below). The other lines of a
run go next to each other in order, between those pairs. Context lines
appear on both sides. In the unified view, each pair that can be shown
as one line gets one `Split` row, and the other lines of the run get a
row each, the removed ones first, before the pair that follows them.
So the lines of a run aren't always in git's order there.

### Folding

Files can be folded with Space. Folds are kept by section and path in
`Detail::collapsed`, so they survive a reload. Everything that folds or
unfolds a file goes through `App::set_folded`, which also saves the
change in the same database as the hidden branches (`src/state.rs`,
and "Saving them" in `history.md`). So folds survive a restart too.

Each commit has its own folds. A file folded in one commit isn't folded
in the other commits that touch it. `set_source` forgets the folds of
the old commit, and the new commit's folds arrive with the commit. The
detail worker reads them from the store right after it loads the
commit, so the files never show up unfolded first. A comparison of two
commits is kept under both ids.

A commit with more than 40 files starts with all of them folded, and
other commits start with none (`doc::default_folds`). Large diffs
aren't folded, however long they are. The store only keeps a commit
while its folds differ from the ones it starts with. Otherwise every
commit the user looked at would stay in it. It keeps the whole set for
the commit in one row, because an empty set ("the user unfolded
everything") has to be told apart from no row at all.

The store saves in the background, so it may not have written a
commit's folds yet when the user comes back to that commit a moment
later. `App::commit_folds` keeps every set saved in this run, and it
wins over what the store reads.

In the working directory, each section has its own folds, so a file
can be folded in its unstaged changes and not in its staged ones. These
are read once at startup and saved one change at a time. When a file is
staged as a whole, with its file, its section or "Stage all", its
staged changes take the fold that its unstaged changes had, and the
unstaged changes are unfolded. Unstaging works the other way around.
The operation does this when it succeeds, through `After::MoveFolds`.
An unstaged file can end up in the unstaged or the untracked section,
so it gets the fold in both. Staging single hunks or lines leaves the
folds alone.

After each load of the working directory, `drop_stale_folds` unfolds
the files that are no longer in their section. A change that comes back
later starts out unfolded, and the store doesn't fill up with files
that were committed long ago. A load that started before an operation
finished may still show the files where they were before it, which
would drop the folds that `MoveFolds` just moved. So the app counts
finished operations, and only a load that started with no operation
running, and none finishing since, drops folds.

### Keeping the cursor in place

After a reload, the files may be in a different order, and the indexes
in the rows may point somewhere else. Before it rebuilds, `rebuild`
works out a `RowKey` for the cursor's row, which names the file by path.
After the rebuild it looks for the row with the same key. If that line
is gone, it tries the same hunk, then the hunk before it, then the file.
So staging a hunk leaves the cursor near where it was, and not at the
top of the list.

The same lookup keeps the cursor in place when the user switches
between the unified and the side-by-side view. A row of the side-by-side
view can show a removed and an added line, and it matches the key of
either one.

The other end of a line selection, `Detail::anchor`, is a row index too.
`rebuild` finds its row again by key, the same way. If that row is gone,
the selection is dropped, because keeping the index would select other
lines than the ones the user picked.

### The header at the top

When the pane is scrolled into a file, past its header, the header
stays on the top row, so the lines below it still say which file they
are from. `Detail::sticky_header` finds it: the header of the file that
the top row belongs to, unless that row is the header itself. A pane
one row tall has no room for anything below the header, so it shows
the row that is there instead.

`draw_doc` draws the header in place of the top row, as the header's
row in every way. It records the hit for the header's row, and lights
it up when the cursor is on the header. The row it covers gets no hit.
So a click on it does what a click on the header does: it selects the
file and folds it. Shift and the wheel over it scroll the file
sideways, as they do over any of the file's rows.

The covered row can't show the cursor. When the cursor would end up
there, `ensure_doc_visible` scrolls one row further up. The header then
covers the row above the cursor, which is the header itself or another
row of the file. A drag that selects lines treats the header as the
pane's top edge. With the mouse on it, the pane scrolls up, as it does
above the pane, and the cursor stays on the row below it.

Folding a file from one of its lines, or with a click on the header at
the top, leaves its header above the rows on screen. `toggle_fold` then
scrolls to the header, so it stays at the top, with the next file under
it.

### Levels

The keyboard moves through the pane at one of three levels, which
`Depth` names. At the top, j and k stop on files, section headers, the
commit's subject and the lines of its details that do something on
Enter. One level in, they stop on hunks and on the notices of files
without hunks. At the bottom, they stop on lines, and go on into the
next or previous hunk, in any file. While there is a line selection,
or Shift is starting one, they stay in the cursor's hunk. g and G go
to the first and last line of the hunk.

The level isn't stored anywhere. `Detail::depth` works it out from the
kind of row the cursor is on. So a click on any row puts the keyboard
at that row's level, and a rebuild that moves the cursor to a nearby
row keeps the level that row has. `level_target` finds where a move
ends up at the cursor's level, and `first_inside` and `parent_row`
find the rows that `l` and `h` go to.

The right and left arrows go in and out as `l` and `h` do, so that the
arrows lead out of the pane to the history as they lead into it from
there. With Shift, they scroll the file or message at the cursor
sideways instead, as Shift with the wheel scrolls the one under the
pointer (`Detail::hscroll_by`).

Moving by hunks or lines with j and k unfolds folded files on the
way, so that it can read a whole diff hunk by hunk or line by line.
`App::step_level` does this. When the search for the next stop meets a
folded file, it unfolds it and rebuilds the rows. The rebuild keeps the
cursor on its row, so the next search starts from the same place and
finds the rows that just appeared. Paging at the line level doesn't
unfold anything, and skips folded files.

### The commit message

The commit message is one stop at the file level, so the keys can
select it and act on it (`App::message_actions`): `.y` and `.Y` copy
its first line or all of it, and `.a` and `.i` edit it with the cursor
at its end or its start. `Detail::on_message` says whether the cursor
is on it.

A commit's message is several `Meta` rows, the subject and the body,
which `Detail::message_rows` lists. The cursor stops on the subject,
and the pane then draws all of them as selected. A click on any of
them puts the cursor on the subject (`Detail::message_stop`).

#### Drawing the message as Markdown

`src/ui/markdown.rs` draws the message as Markdown, with
pulldown-cmark: paragraphs are joined and wrapped again to the
narrower of the text width (`text_width`) and the pane, lists and
quotes get markers and indents, code gets the color of strings
(`Theme::code`, which names in dialogs get too), and fenced code that
names a language we lex gets syntax colors. Code blocks, tables and
HTML keep their lines, and those scroll sideways (`Scrolls::Message`).
Copying (`.y`, `.Y`) and editing use the message as it was written. So
does the editor for a reword or squash, which takes the place of the
drawn message (`Detail::hide_message`).

The subject is git's: the first paragraph, its lines joined by spaces
(`markdown::split_message`). It only gets the inline parts of Markdown,
such as code spans and emphasis. A subject that Markdown would read as
something else, such as `1. Fix` as a list or `# 123` as a heading, is
drawn as it is. The history, the planner and the header of a split
draw it the same way on one line (`markdown::summary`).

Commit messages are text first, and many aren't written as Markdown,
so a few things differ from what Markdown would show:

- Blocks are apart where the message had a blank line, and nowhere
  else. Markdown would put space after every paragraph and none
  between the items of a tight list, but a list right under the line
  that introduces it should stay there.
- Trailers, such as `Signed-off-by:` lines, keep their lines. They're
  the last paragraph when every line in it is `Token: value`, or goes
  on from the line before by starting with a blank, much as `git
  interpret-trailers` reads them.
- A list item with nothing in it shows its marker on a line of its own
  (`Renderer::end_item`).
- Link reference definitions show as written, where they were, since
  Markdown would hide them. A reference link keeps its label in
  brackets to go with its definition, and an inline link is followed
  by its address.
- Strikethrough is off, because GitHub's single tildes would strike
  through the text between `~/a` and `~/b`.

The wrapping depends on the width of the pane, which only drawing
knows. `Detail::wrap` holds the width the rows were built for, and
`layout` rebuilds them when the pane's width or the text width
changes. The number of
message rows changes with it, so `row_key` counts the header's other
rows from the end of the message, and the cursor stays on the hash
or a parent across a resize.

The working directory's message box isn't drawn in the rows. It sits
above them, and doesn't scroll. So its row, `MessageBox`, comes first,
and the pane never scrolls up to it: `App::doc_top` is the first row
the pane draws, and layout keeps the scroll there. With the cursor on
the row, the box is drawn as selected instead. When the pane is too
short for the box, layout leaves it out, the pane can scroll up to its
row, and the row shows the message's first line. The working directory
starts with the cursor after the row, so that Space stages the first
section right away.

After a keyboard move, `App::ensure_doc_visible` scrolls as little as
it takes to show the cursor. When the cursor lands on a file's header,
it shows the whole file, and when the file is taller than the pane, it
puts the header at the top. A click doesn't scroll, so the row under
the mouse stays where it is.

### Moving the edges of hunks

The user can move the top and bottom edges of a hunk, to show the
unchanged lines around it or to hide its context lines. `K` and `J`
move the top edge, and Ctrl+J and Ctrl+K move the bottom edge. With
the mouse, the user drags the hunk's header or its `HunkEnd` row. When
two hunks meet, the pane shows them as one.

This only changes what the pane shows. The diffs in the pane's data
stay as git gave them. Each hunk the pane shows is a run of whole hunks
of git's, and staging it stages those as they are. So a mistake here
can show the wrong lines, but it can't stage the wrong thing.

`view` in `src/git/context.rs` works out what the pane shows. It walks
the whole file in order. Changed lines always show up. The context
lines in git's diff show up unless the user hid them, and the lines
between git's hunks show up if the user chose them. Each run of lines
that show up and has a change in it becomes a `Group`, which is one
hunk in the pane. A group lists its lines as `Shown` values, which are
either a line of one of git's hunks or a line from the texts.

To keep git's hunks whole, the context lines between the first and last
change of a hunk always show up. A context line further out only
belongs to its hunk if every line between it and the hunk's changes
shows up too. Otherwise `view` treats it like a line from the texts,
so that it can join the next hunk instead.

The lines between git's hunks come from the full texts, which we load
for syntax highlighting anyway. The new side is the old one with the
hunks applied (see "Syntax highlighting"), so a line between hunks is
the same on both sides, and `view` takes it from the old side. Without
the texts, an edge can still move in, but it can only move out as far
as git's context went. A group takes the section name of its first hunk
of git's.

The choices are kept in `Detail::shown_lines`, by section and path
like folds, as a map from line numbers to shown or hidden. A line is
named by its number on the side of the diff that staging leaves alone.
That's the new side for unstaged changes and commits, and the old side
for staged changes. So staging one hunk of a file doesn't move the
choices for its other hunks. Untracked and conflicted files show every
line as added, so they have no edges to move. A file that leaves its
section loses its choices, and so does a commit when the pane moves to
another one.

Each rebuild of the rows works out the view of each file with choices
again and keeps it in `Detail::views`. Other files have no view, and
the pane shows their hunks as git gave them. The rows of a group look
like this:

- `Hunk`, `HunkEnd` and `Extra` rows name the group by its first hunk of
  git's. `Detail::hunk_at` gives that name for any row, and
  `Detail::shown_hunks` gives the range of git's hunks in a group.
- `Line` and `Split` rows still name one of git's hunks and a line in
  it. So line staging, word marks and syntax colors work as before.
- An `Extra` row is a line from the texts, by its index in
  `View::extra`. In the side-by-side view it fills both sides.

The highlighter gets a file's extra lines as one more hunk after git's,
so their colors come back at that index. When an edge moves, the syntax
colors of the file are dropped, because the extra lines changed. Word
marks stay, since they only cover git's lines. The rebuild keeps the
cursor on its row as usual. If the row went away, the cursor goes to
the header of the group that now holds its hunk of git's.

While the mouse drags the top edge, the pane scrolls by one row for
each line shown or hidden. The lines of the hunk then stay where they
are on the screen, and the header follows the mouse. A drag ends when
its hunk joins another one, because the edge it held is gone.

## Word marks

Inside a changed line, the words that changed get a stronger background.
`hunk_marks` in `src/git/words.rs` takes each run of removed lines and
the run of added lines after it, and diffs their words as a whole,
rather than line by line. Words are runs of letters, digits and `_`,
and single punctuation characters. Spaces and the ends of lines are
left out, so a word that moved to the next line when a paragraph was
rewrapped still matches, and isn't marked. Imara-diff's histogram
algorithm does the diffing. When an added or removed word has a copy
of itself next to it, either copy could be the changed one, and we
pick the one that puts the edges of the change at the ends of lines.

Diffing words finds many small matches by chance, such as a space, a
comma or a `the` between two rewritten words, which would split one
mark into pieces. `absorb` counts such a match as changed when it's
at most half as long as the changes on both sides of it, and those
changes are on one line on at least one side. This is like the
semantic cleanup of diff-match-patch, which works on characters and
absorbs more. A match isn't absorbed when that would leave more
brackets in the changed words without their partners. So
`alignof(α)` changed into `α.byte_align` is one change, rather than
`alignof(` and `)` removed around an unchanged `α`. But when
`let [a, body] = f(x)` becomes `let [a, body :~ Expr]:`, the `]`
stays unchanged between the added `:~ Expr` and the replaced
`= f(x)`, rather than being removed with one and added with the
other.

The words that two lines share decide which removed line goes with
which added line. Two lines are alike when their shared words make
up at least 40% of the bytes of both that aren't whitespace, and
neither line shares more with the other lines of the run than with
this one. Without that, a long line split into several would go with
the piece that is most of a short line, and the unified view would
show the two as one line with most of the long one removed. Of those
pairs, `pick_pairs` takes the ones that share the most in total
without crossing, which is quick because the shared words come in
order on both sides. The side-by-side view uses the same pairs. So a
line that was added among edited ones doesn't shift the pairs after
it.

Everything that changed is marked. Put another way, the text of the
paired lines that has no marks is the same on both sides, except for
where the lines end. The property test `marks_and_pairs_are_sound`
checks this. Three things follow from it:

- A line without a partner was added or removed as a whole, and both
  views draw all of its text on the stronger background (`line_marks`
  in `src/ui/draw.rs`). A word that matches one on such a line is
  marked too. So when `recur f(xs = [],` is split into `recur f(` and
  `xs = [],`, and goes with the second, `recur f(` is marked on the
  old line.
- The diff of the whole run sometimes takes a pair's words from
  another line, when the same words are on both. Each pair is also
  diffed on its own, and if that matches more, its matches replace all
  of those that the pair's lines had. The words of other lines that
  lose their match are then marked.
- Spaces are compared after the words. Between two matched words,
  `mark_between` marks everything on either side but the whitespace
  that both sides start or end with. It treats the ends of two paired
  lines as a match too, so that a change at the end of one pair
  doesn't mark the indentation of the next. So a line indented further
  has its new spaces marked, and when a paragraph is rewrapped, so is
  each space that took the place of a line break, though the words
  that moved aren't.

Lines over 2000 bytes are one word each, and runs over 100,000 bytes
get no pairs, so all of their lines are marked as a whole.

Marks are computed when the rows are built, and kept per file until the
files change.

### One line for a pair

When words were only added to a line, or only removed from it, the
unified view shows the pair as one line, with the added pieces on the
stronger green background or the removed ones on the stronger red,
instead of the removed line followed by the added line. `inline` in
`src/git/words.rs` works out those pieces (`Piece`) when it pairs the
lines, and `Marks::inline` gives them by the removed line. Each piece is
removed, added or unchanged, and names a byte range of the removed
line, or of the added line for the other two. The removed and unchanged
pieces make up the removed line, and the added and unchanged ones the
added line.

A pair where words were both removed and added is always shown as two
lines, the removed one and then the added one, each with its marks. One
line showing old and new words next to each other, as in
`let x = foobar(1);` for `foo` changed into `bar`, is hard to read,
since it's neither the old line nor the new one.

The marks can't be used for this as they are. They may come from the
diff of the whole run, which can match a word of one line with the
same word on another line. One line has to
show both texts exactly, so `inline` diffs the two lines again on
their own, spaces included, and `absorb` cleans that up as it does
the marks. In this diff, each whitespace character is a word of its
own, so that a line indented further shows only the new spaces as
added, rather than the old run of spaces removed and a longer one
added. This is also the diff that decides whether words were both
removed and added: a tab replaced by four spaces counts as both, while
a line indented further only gained spaces. Nor is a pair shown as one
line when nothing in it changed, when more than 60% of it did, when one of its lines is longer than
2000 bytes, or when its lines end differently: with and without a
carriage return, or with and without a newline at the end of the file.
The one line couldn't show those last two, so the lines are shown
apart.

Nor is a pair shown as one line when the diff of the whole run explains
it better than its own diff, and matched more than a quarter as much of
either line with other lines as with the partner. The one line would
show those words as removed or added, though they only moved to or
from another line. So when `edges.retain(|e| cond);` is split into
`edges.retain(|e| {`, `cond` and `});`, the old line still goes with
`cond` in the side-by-side view, but the unified view shows the lines
apart, rather than one line with `edges.retain(|e|` and `);` removed,
though only words were removed.
Text rewrapped into lines of another width is shown apart too.

Line staging works on rows, so selecting the row of a pair selects
both of its lines. To stage one of them on its own, switch to the
side-by-side view, where they are on two sides of the row.

## Syntax highlighting

Highlighting a large file takes too long to do while drawing. So large
files go to a worker in the background, which `Highlighter::new`
returns. Small files are lexed while drawing, so that their code never
shows plain for a frame.

Each language has its own lexer, written with Logos and kept in
`src/highlight/`, one file per language: `c.rs` for C and C++,
`cmake.rs` for CMake, `groovy.rs` for Groovy, `html.rs` for HTML, `java.rs` for Java, `javascript.rs` for JavaScript, HipHop.js and TypeScript, `json.rs` for
JSON, `kotlin.rs` for Kotlin, `python.rs` for Python, `rust.rs` for Rust, `scala.rs` for Scala, `swift.rs` for Swift, `racket.rs` for
Racket and Scribble, `shrubbery.rs` for Rhombus, `elisp.rs` for Emacs
Lisp, `sh.rs` for shell
scripts, `fish.rs` for fish scripts, `dockerfile.rs` for Dockerfiles, `toml.rs` for TOML, `yaml.rs` for YAML, `zig.rs` for Zig,
`llvm.rs` for LLVM IR, `lua.rs` for Lua, `makefile.rs` for Makefiles, `verilog.rs` for Verilog and SystemVerilog,
`vhdl.rs` for VHDL, `xml.rs` for XML and XML DTDs, `tex.rs` for TeX and
LaTeX, `markdown.rs` for Markdown, and `gitignore.rs` for `.gitignore` files.
A lexer turns text into `Tokens`: byte ranges, each with a `Kind` such as `Comment`,
`Keyword` or `Escape`. Plain text has no token. An identifier that gets
no other color is an `Identifier` token, which gets a color from its
name unless the user turns off rainbow identifiers (see below). The theme maps kinds to
colors when the line is drawn, so switching themes doesn't need to lex
anything again.

Some editors start a file with a byte order mark. `Language::lex` takes
it off before a lexer sees the text, so that the first line gets the
same colors as in a file without one. Shells and fish read the mark as
part of the first word, so their lexers do see it.

Logos turns a pattern into a state machine over bytes, with a function
for each state. A Unicode class such as `\p{XID_Start}` makes hundreds
of those, tens of kilobytes of code for each lexer that has one. So the
patterns only match the ASCII part of a name, or one character that
isn't ASCII, and a callback goes on from there. It looks characters up
in a table that all lexers share (`unicode.rs`). `build.rs` makes the
table from the data in `regex-syntax`, the crate that Logos reads its
patterns with. A lexer that needs another class adds it to `CLASSES`
there.

Only files that appear on screen are highlighted.
`request_visible_highlights` runs while drawing, after the layout and
before anything is drawn. It asks for every file with a row on screen
that hasn't been asked for yet. Each job carries the file's hunks and
the full text of each side that we have. Drawing does the jobs itself
until it has lexed `DRAW_LEX_BYTES` (1 MiB) of text in that frame,
which takes about 4 ms, and sends the rest to the worker. A file's
colors are dropped whenever the pane gets new contents (see "Dropping
stale results" below). If every job went to the worker, the code would
show plain for a frame or two after each reload, after each commit
loads and when a file scrolls into view, until the worker answered.
Each file whose colors come from the worker still does.

The highlighter always lexes the whole text of a side, never a hunk on
its own. Then `highlight_job` picks out the lines the diff shows by
their line numbers and splits up the tokens on them. That way a line in
the middle of a multi-line string or comment gets the right colors. It
also means that a lexer may look ahead across lines to decide what
something is, such as where a construct that started on an earlier line
ends. A line's colors may depend on the lines after it. Lexing is fast
enough that files of any size are lexed whole. Context lines take the
new side's colors when it has them, and the old side's otherwise. A
line of a side whose text we don't have gets no colors.

We have the full text of both sides of almost every text diff. The old
side is a blob. In a commit, it's in the parent, or in the commit that
the user compares it with. In the working directory, the old side of a
staged file is in HEAD, and the old side of an unstaged file is in the
index. `commit::load` and `Workdir::load` each read those with their
`read_blobs`, which runs `git cat-file --batch`. They skip files that
git calls binary. They ask for blobs by their ids, from `--raw` or from
the diff's `index` lines, which `--full-index` makes complete. Asking by
path wouldn't work for every name. `git cat-file` reads one name per
line, and a path like `1:x` names a stage of the index.

The new side is the old side with the diff's hunks applied
(`file_texts`). The diff has every line that changed, and the old side
has the rest. For an unstaged file, that's the file on disk as git
sees it, after its clean filters and conversions, such as
`core.autocrlf`, the `ident` and `working-tree-encoding` attributes and
git-lfs. Its lines have to match the diff's, so the file as it is on
disk wouldn't do, and only git can apply those conversions. For a
symlink, the new side is the path it points to, which is what git
stores. `git hash-object -w` would give the new side too, but it writes
a blob for each changed file on every load, and a load shouldn't write
to the repository. Running the diff again with more context than any
file has would give both sides, but git would read and convert every
changed file again.

An untracked or conflicted file has only a new side. Its old side is
empty, so the new side is the added lines of its diff. Git diffs those
files as new ones, through the same filters (see "Untracked and
conflicted files" in `staging.md`).

A side of a text file can still be without its text, and then its
lines are plain:

- If `git cat-file` fails while loading the working directory, no
  staged or unstaged file has texts. A commit diff reads its blobs as
  part of loading, so if that fails, the whole load fails and the pane
  shows the error. An untracked or conflicted file that git couldn't
  diff shows no lines at all.
- A submodule has no texts. Its id names a commit in the submodule,
  which git usually reports as missing, and its lines are git's
  `Subproject commit` lines, which rarely have a language anyway.
- A diff that is too large has no hunks, so its file gets texts only
  when the user asks for it with Enter. "Show anyway" loads the texts
  with the diff. Untracked files after the first 200 aren't diffed, and
  Enter diffs them the same way.
- If the diff's lines don't match the old side, or aren't where their
  hunk's header puts them, neither side has a text. That would be a bug
  in reading git's output.

So when a file has texts, they have every line of its diff, at the
line's number. `file_texts` checks that while it applies the hunks,
and nothing that reads the texts compares them with the diff again.
`Lexed::colors` takes a line's colors from the text by its number
alone. terdiff's texts are the files it diffed, so they have the lines
of its diffs too.

The language is chosen by the file's extension, in
`Language::for_path`. Scripts often have no extension, so when the
name doesn't give a language, `Language::for_shebang` looks for a `#!`
line that runs Python, a shell in the sh family, Node, Groovy, Java,
Kotlin, Scala, Racket, Emacs or make.
Examples are `#!/usr/bin/env python3`,
`#!/usr/bin/env -S uv run --script`, `#!/bin/sh`, `#!/usr/bin/env node`
and `#!/usr/bin/env racket`. We check the first line of the text of
each side we have. Files in other languages aren't highlighted.
`highlight::language_of` makes the choice, and tess uses it for the
files it shows (`tess.md`).

Colors come from lexing alone. There is no parser, so the lexers can't
tell which names are functions, types, macros or constants. In Rust,
every name that isn't a keyword or part of an attribute's path is an
identifier, and gets a color from its name.

An attribute is colored from `#[` up to the end of its path, such as
`#[rustfmt::skip`, and so is the `]` that ends it. What's between them,
such as `(Debug)` in `#[derive(Debug)]`, is colored like any other code.
Brackets always pair up in Rust, so the lexer finds that `]` by
remembering for each open `[` whether it starts an attribute. The path
follows the reference's simple paths, so it can start with `::`, and
`crate`, `self`, `super` and `$crate` are segments of it. A macro's
`$name` there is colored as a segment too. In `#[unsafe(no_mangle)]`,
`unsafe` keeps the keyword color and the path inside it is the
attribute's. rustc allows whitespace and comments between `#`, `!` and
`[`, so the lexer looks past them from each `#`. A doc comment there
ends the attribute, because rustc reads it as an attribute of its own.

The Rust lexer follows rustc's own lexer, `rustc_lexer`, even where
rustc only reads something so that it can report an error. So `'ab'`
is a character, `2b` is a number with the suffix `b`, and `"a"x` is a
string with the suffix `x`. An emoji joins the names around it into
one invalid name, which gets no color. Reading mistakes the way rustc
does keeps them from changing the colors of the code after them. A
shebang line at the top is a comment. Escapes are read the way rustc
reads them, and one that it rejects, such as `\q`, is plain string.

The Racket lexer follows Racket's reader with the default readtable. It
was written from the reader's source in `racket/src/expander/read`
rather than the reference manual, which leaves out some details. For
example, a `;` comment only ends at a linefeed. Symbols are
identifiers, even `define` and `lambda`, because only the expander
knows what they mean.
Keywords such as `#:when` get the keyword color. A `#;` comment covers
the datum after it, so the lexer counts parentheses to find where that
datum ends.

Whether an atom such as `1/2`, `+i` or `1e5x` is a number or a symbol
depends on Racket's long number syntax. `is_number` in `racket.rs`
follows `string->number` from the reader's `number.rkt`, with about one
state for each function there, but it only checks the syntax.

A `#lang` line at the top of a Racket file chooses the reader for the
rest. Only Racket comments can come before it. A `#!` line such as
`#!/usr/bin/env racket` is one of those comments. A script that starts
with one is Racket even without an extension, and a `#lang` line after
it still chooses the reader. With `#lang at-exp`, the lexer also reads @-forms such as `@foo[1]{text}`. With a Scribble
language such as `#lang scribble/manual`, the whole file is text with
@-forms in it. A `.scrbl` file is Scribble text even without a `#lang`
line, and so is a Markdown code block marked `scribble`.

`default_reader` in `racket.rs` lists languages that we know use the
default reader, such as `racket/base` and `typed/racket`. A language
that isn't on that list, and doesn't use shrubbery notation, Scribble or
`at-exp`, could have a reader of its own. So we read the file the way
its name suggests. A `.scrbl` file is Scribble text, a `.rhm` file is
shrubbery, and anything else gets the default reader.

The @-reader is `scribble/reader.rkt` in the `at-exp-lib` package, and
the lexer follows its source. An @-form mixes Racket data and text,
and each can hold the other, so the lexer keeps a stack of `Frame`s for
what it's inside of. The `@` and a command that is a name, as in
`@title`, get the keyword color, and the brackets and braces around the
parts get the punctuation color. Text is plain. An `@;` comment gets the
comment color, including its text in braces. The reader has a few
surprises that the lexer copies:

- The command is read with a readtable where `|` ends a symbol, so
  `@foo|{text}|` has text after `foo`. That readtable only applies to
  the outermost datum of the command. But escapes such as `@|x|` use it
  for everything inside them. In `#lang at-exp`, so do data in brackets
  inside an escape. The Scribble languages read those with the usual
  readtable.
- The data in `@foo[...]` and `@|...|` are read with
  `read-syntax/recursive`, which returns comments instead of skipping
  them. So a `#;` there takes the next comment as its datum, as in
  `@foo[#; ; c` followed by a line with `1`, where `1` is not commented
  out. Inside parentheses, or after a prefix such as `'`, a `#;` skips
  comments as usual.
- Outside of text, `@|{x}|` is text in other delimiters. Inside text,
  it's an escape holding the list `{x}`.

A `#;` or `@;{` comment can cover several lines. One that the text
doesn't finish is an error, and it goes on to the end of the file, like
an unfinished `#|` comment.

### Rhombus

Rhombus and its relatives, such as Shplait, are written in shrubbery
notation. `shrubbery.rs` follows the lexer that DrRacket colors them
with, in `lex.rkt` from the `shrubbery-lib` package. A `#lang` line
for one of these languages makes the Racket lexer hand the rest of the
file to it, so the language decides and not the file's name. So does a
`#lang` line in a `.rhm` file for a language we don't know. A `.rhm`
file without a `#lang` line is shrubbery, and so is a Markdown code
block marked `rhombus`. The Rhombus Scribble languages, such as
`rhombus/scribble/manual`, read the whole file as text with @-forms in
it. Their files are `.scrbl` files like Racket's Scribble documents.
Without a `#lang` line, we read a `.scrbl` file as Racket Scribble.

Identifiers get no color of their own, like Racket's symbols, and
neither do `fun` and `def`, which are bound like any other name. Keywords such as `~into`
get the keyword color, and so do the `@` of an @-form and the names in
its command, as in `@rhombus` or `@foo.bar`. The operators get the
operator color. `:`, `|`, `\`, `,` and `;` mean something to the parser,
so they get the punctuation color, like brackets and `'` quotes.

Some rules of the lexer are surprising:

- After a term, a `+`, `-` or `.` doesn't start a number, so `x-1` is
  `x`, `-` and `1`. After a string it does.
- An operator can't end with `/` or `:`, unless it's all colons. But a
  `/` right after an operator joins it, unless a `/` or `*` follows,
  so `+/` is one operator and `+:` is two tokens.
- A string can't hold a line break. A string that isn't finished, or
  has a bad escape, is an error that runs to its closing quote or the
  end of the line. We color it as a string anyway. An unfinished `/*`
  comment gets the comment color, for the same reason as in Racket.
- An identifier can contain emoji, but a single emoji character like
  `©` that isn't shown as an emoji by default is an operator. The
  lexer has a list of emoji sequences from an older version of the
  Unicode standard. We use Unicode's emoji properties instead. They
  mostly agree, but can differ on newer emoji and unusual sequences.
- `#{...}` holds Racket data, which the Racket lexer reads up to the
  `}`. In `~#{...}`, only a symbol right after the brace gets a color.

A `#//` comments out the group after it, which can go on over several
lines. Finding where that group ends takes the parser, so DrRacket
guesses from the indentation and the brackets, in `lex-comment.rkt`.
`Groups` does the same. That code keeps its own count of lines and
columns, and it doesn't count lines inside `#{...}` or a tab inside a
token. We copy that, so that the colors are the same as DrRacket's.

DrRacket's full shrubbery lexer adds `lex-open-close.rkt` on top. That
layer reports the invisible parentheses that indentation makes, and it
doesn't change any colors, so we leave it out.

### Emacs Lisp

`elisp.rs` follows `read0` in Emacs's `src/lread.c`, the reader that
`load` and `read` use, as of Emacs 31.1. Files ending in `.el` are
Emacs Lisp, and so are `.emacs`, `.gnus`, and the `Cask` and `Eask`
files that build packages. So are scripts that start with a line such
as `#!/usr/bin/env -S emacs --script`, and Markdown code blocks marked
`elisp` or `emacs-lisp`.

The reader is simple, and it has no state that lasts from one datum to
the next. Only strings go on to the next line, so the lexer needs no
stack. A `;` comment ends at a linefeed. A `#!` skips the rest of its
line wherever it is, not only at the top of a script. Compiled files
use `#@NUMBER` to skip that many bytes, and `#@00` to skip the rest of
the file. The lexer colors what they skip as a comment, though they
hardly ever come up outside `.elc` files. The reader skips every
control character as whitespace, and the no-break space too.

Symbols are identifiers, even `defun` and `let`, since they're data
until something evaluates them. The exceptions are `nil` and `t`, which
get the constant color, and keywords such as `:type`, which get the
keyword color. The reader takes these from the symbol's name after it
drops the backslashes that quote its characters, so `ni\l` is `nil` and
`\:a` is a keyword. An uninterned symbol such as `#:nil` is neither,
and stays an identifier.

The reader reads a symbol up to whitespace or one of ``"';#()[]`,`` and
reads it as a number if `string_to_number` takes all of it. That takes
an optional sign, digits, a `.`, more digits and an exponent, and
needs digits before or after the `.`. So `1.` is an integer, `.5` and
`1.e5` are floats, `1.0e+INF` and `0.0e+NaN` are floats, and `1+`,
`.e5` and `1e` are symbols. A backslash anywhere makes the atom a
symbol. `#x1F`, `#o17`, `#b101` and `#24r1k` are integers, and the
reader takes any letters and digits after the radix, so `#xg` is a
number that it rejects. A `.` that the next character makes a dot gets
the punctuation color, but before `)` or `]` it's the symbol `.`.

A character starts with `?` at the start of a datum, so `a?b` is one
symbol. `?a`, `?\n`, `?\C-x`, `?\^?`, `?\M-\C-a`, `?\N{U+41}` and the
other characters get the constant color, as Racket's do. An escape
reads modifiers such as `C-`, `^` and `M-`, each followed by a
character or another escape. `\x` takes any number of hex digits, and
`\u` and `\U` take four and eight. In a string, `\s` is a space even
before a `-`, and a backslash before a space or a linefeed stands for
nothing. A backslash before any other character stands for that
character, so it gets the escape color too, as in the `\(` that doc
strings use to keep a parenthesis out of the first column. Racket
leaves those plain because its reader rejects them, but Emacs's reads
every one.

The reader rejects `?ab`, since a character must end where a symbol
would, but the lexer still reads `?a` and then a symbol `b`. Errors
like that, and syntax after `#` that the reader doesn't know, only
change the colors of that token.

Brackets, the openers `#s(`, `#[`, `#(`, `#^[` and `#^^[`, a bool
vector's `#&5` and the dot get the punctuation color. Quotes, `#'`,
`,`, `,@`, and the labels `#1=` and `#1#` get the operator color.
`#$`, the name of the file being loaded, gets the constant color.

`dev/reference/elisp` checks the lexer against the reader of Emacs
31.1. It reads the Lisp files in Emacs's source and tests, random
texts, and lines of random atoms. Each symbol that
`read-positioning-symbols` finds must start a token of the right kind,
and the tokens must read as what their kinds say. The escapes in each
string must read as the string does, and everything outside the tokens
must be whitespace. When we wrote the lexer, it agreed with the reader
on all 2,352 files that the check reads, 1,686 random texts and 12,804
lines of atoms. The check skips 13 files that aren't UTF-8, and
`edebug-test-code.el`, where `read-positioning-symbols` fails on
`'(#1=a . #1#)` though `read` doesn't.

### C and C++

`c.rs` lexes both C and C++. They differ in their keywords, and only
C++ has raw strings. Files ending in `.c` are C. Headers ending in `.h`
are read as C++, as Sublime Text does. A C++ header read as C would
lose the colors of `class`, `template` and `namespace`. A C header read
as C++ only colors the odd name, such as a variable called `new`.

The lexer follows the translation phases of the C and C++ standards.
A backslash at the end of a line joins it to the next, before anything
else is read. So a `//` comment or a directive goes on to the next line
when its line ends in a backslash. C++23 and the compilers allow spaces
between the backslash and the line break, and so do we. Because
splices come before escapes, a string with `\\` at the end of a line
goes on to the next line too.

A `#` at the start of a line begins a directive, even after a comment.
The lexer keeps track of which directive a line is in, because some
tokens read differently there:

- After `#include`, `<stdio.h>` is a header name and gets the string
  color. Backslashes in `"..."` are part of the path, not escapes.
- The message of `#error` and `#warning` is text, which may hold a
  lone quote, so all of it gets the string color.
- In `#if` and `#elif`, `defined` is a keyword.

The code between `#if 0` and its `#else`, `#elif` or `#endif` gets the
comment color, as it does in most editors. Only a condition that is
just `0` counts. The preprocessor still splits skipped code into
tokens, so the lexer reads it as usual, and a `/*` in it can hide the
`#endif`. It counts the conditionals inside to find the one that
matches. The lexer colors the skipped lines once it finds the end. If
there is no end, the rest of the file is skipped.

A number is a preprocessing number, as the standard defines it. It
takes in letters, dots, digit separators, and signs after `e` or `p`,
so `0x1e+1` and `12_km` are each one number, as they are for the
compiler. A raw string such as `R"x(...)x"` ends at the first `)x"`.
Its delimiter can't hold spaces, parentheses or backslashes, and we
also leave out quotes. In C, which has no raw strings, the `R` is a
name and the quote starts an ordinary string. Without quotes in the
delimiter, that string can't end inside the token that Logos matched.

The `[[` and `]]` around an attribute such as `[[nodiscard]]` get the
attribute color, and what's between them is colored like any other code.
Only an attribute can start with two `[` in a row, but `a[b[0]]` also
ends with two `]`. So the lexer remembers for each open `[` whether it
starts an attribute, and gives its `]` the same color.

### TOML

`toml.rs` follows TOML 1.1, which adds the `\e` and `\xHH` escapes and
allows line breaks, comments and a final comma inside inline tables.
Files ending in `.toml` are TOML, and so are `Cargo.lock`, `Pipfile`,
`poetry.lock` and `uv.lock`.

A word can be a key or a value depending on where it is. `true = 1`,
`123 = 1` and `2024-01-01 = 1` all have bare keys. So the lexer keeps a
stack of the arrays and inline tables it's inside of, and it remembers
whether a key or a value comes next. A key comes first on a line
outside of brackets, and after `{` or a comma in an inline table. A
value comes after `=`, and after `[` or a comma in an array. A line
break outside of brackets starts a new key. Each part of a key is an
identifier, so it gets a color from its name (see "Rainbow
identifiers"). The quotes of a quoted part are plain and aren't part
of its name, so `"name"` and `name` get the same color. The dots
between parts get the punctuation color.

Since the lexer always sees the whole file, where a word is decides
whether it's a key, as TOML's grammar does. A value at the start of a
line in a multi-line array is a value, because the lexer knows that
the array is open. A word or quoted string where a key goes is a key
even without an `=` after it, which only happens in a broken file.

A `[` where a key would start, outside of brackets, starts a table
header. The whole header, such as `[server]` or `[[bin]]`, gets the
attribute color, so that the sections of a file stand out. A `]` or
`}` that closes nothing is an error in the file. It's punctuation and
changes nothing, so the brackets that are open stay open, and a
header after it still reads as a header.

Basic and literal strings can't go on to the next line, so one without
its closing quote ends with its line. Multi-line strings end at three
quotes, but up to two more quotes just before them belong to the
string, so `'''a'''''` is one string. Numbers, dates and times, `inf`
and `nan` get the number color, and `true` and `false` get the
constant color. A date and a time can be separated by a space, so the
lexer reads `1979-05-27 07:32:00` as one token. Anything else that
isn't a space or a bracket is one plain word, so that `xtrue` isn't
partly colored.

### gitignore

`gitignore.rs` reads `.gitignore` files the way git does. In git's
source, `add_patterns_from_buffer` and `parse_path_pattern` in `dir.c`
split the file into lines and find comments and negated patterns.
`dowild` in `wildmatch.c` reads each pattern. Templates such as
`Rust.gitignore` are gitignore files too.

A `#` starts a comment only at the very start of a line. A `!` there
negates the pattern and gets the keyword color. `*`, `**` and `?` get
the operator color, and `/` gets the punctuation color. A backslash and
the character it escapes get the escape color.

In a bracket expression such as `[a-z]`, the brackets get the
punctuation color. A `!` or `^` that negates it, and the `-` of a
range, get the operator color. A class such as `[:alpha:]` gets the
constant color. `dowild` has a few rules that the lexer copies:

- It reads one item before it looks for the closing `]`, so `[]]`
  holds a `]`.
- A `-` makes a range only between two items. At the start or the end
  it's plain, and so is a `-` right after a range or a class.
- A `[:` without a `:]` to end it is just a `[` and a `:`. So `[[:]`
  holds `[` and `:`.

git gives up on a pattern when a bracket expression isn't closed or
names a class that doesn't exist. The pattern then matches nothing, so
the rest of its line stays plain. A backslash at the end of a pattern
also makes it match nothing, and it stays plain too.

### CMake

`cmake.rs` follows CMake's own source. `cmListFileLexer.in.l` splits
the file into comments, brackets such as `[==[text]==]`, quoted
arguments and unquoted arguments. The parser in `cmListFileCache.cxx`
finds command names. `ExpandVariablesInStringImpl` in `cmMakefile.cxx`
reads escapes and variable references. Files named `CMakeLists.txt`,
and files ending in `.cmake` or `.cmake.in`, are CMake.

A command name can only come at the start of a line, before a `(` on
the same line. Most command names are identifiers, like function calls
in other languages. So are arguments that are only a name. The flow control commands, such as `if`, `foreach`
and `endfunction`, get the keyword color, because CMake doesn't let a
script define them again. Command names are case insensitive, so `IF`
is a keyword too. Inside `if`, `elseif` and `while`, an unquoted word
such as `AND`, `NOT` or `STREQUAL` gets the operator color. Those words
are case sensitive, and they mean nothing when quoted.

A `#` starts a comment anywhere outside of quotes, even in the middle
of an argument, and `#[[` starts a bracket comment. Brackets and quoted
arguments get the string color. They can go on over several lines, and
one that never closes goes on to the end of the file. A `[` in the
middle of an unquoted argument doesn't start a bracket.

For compatibility with old versions, an unquoted argument can hold text
in quotes, as in `-DA="b c"`, and `$(NAME)`. The quotes there hold
spaces and don't end the argument, and they get the string color. A
quote at the start of an argument starts a quoted argument instead.

In quoted and unquoted arguments, escapes such as `\n` and `\;` get
the escape color. A backslash before a letter or digit other than `t`,
`n` or `r` is an error, and it stays plain. A variable reference such
as `${NAME}`, `$ENV{NAME}` or `$CACHE{NAME}` gets the attribute color
as a whole, so that it stands out inside a string. A name can hold
escapes and other references, as in `${a_${b}}`. A reference with
another character in its name, or one that doesn't close, is an error,
and it stays plain. CMake only escapes the first byte of the character
after a backslash, so in a name, `\é` is an error too.

The `$<` and `>` of a generator expression get the punctuation color.
CMake reads generator expressions later, and only in some commands,
but the lexer can't tell which, so it colors them in every argument.
A `$<` only gets a color when its `>` comes later in the same argument.

In a quoted argument, a variable reference or generator expression
can go on over several lines. A backslash at the end of a line joins
the lines there. CMake drops it before it reads references, so it can
even split the `${` of one.

### YAML

`yaml.rs` follows YAML 1.2.2. It reads a file the way the scanner of
saphyr-parser does. That scanner is a port of libyaml's, fixed to pass
the YAML test suite. Files ending in `.yaml` or `.yml` are YAML, and so
are `.clang-format` and `.clang-tidy`.

Like the scanner, the lexer keeps a stack of the block collections it's
inside of, each with the column it starts in, and a stack of the flow
collections. It needs the block columns for two things. A plain scalar
goes on to the next line only if that line is indented more than the
collection the scalar is in. And a block scalar such as `run: |` holds
the lines that are indented more than its parent. Its first line that
isn't empty sets how far, unless the header gives a number, as in `|2`.
At the top level, saphyr-parser and libyaml count that number from
column 0, and so do we. The spec counts it from column -1.

A plain scalar or a quoted one is a key when a `:` follows it. Outside
of flow collections, the `:` has to be on the same line, within 1024
characters. Inside one, it can come any number of lines later. The
scanner finds keys the same way. It remembers where a key could start,
and when a `:` comes, it marks what came after that place as a key. A
`:` is only a value indicator when a space or the end of the line
follows it, except inside a flow collection, where a flow indicator
can follow it too. There, a `:` can also come right after a quoted
scalar or a closing bracket, as in `{"a":1}`. The first node of each
entry in a flow mapping is a key even without a `:`, and so is the node
after a `?`.

Keys are identifiers, as in TOML, and the quotes of a quoted key are
plain. A plain key that goes on over several lines is an identifier on
each line. A quoted one gets the string color instead, since its name
would be split over several tokens. Values get the color of their type
in YAML 1.2's core schema. So `1.5`, `0x1F` and `.inf` get the number
color, `true`, `null` and `~` get the constant color, and other plain
scalars get the string color. A plain scalar that goes on over several
lines is always a string, since its value joins the lines with spaces.
So in `a: 1` followed by an indented `b`, the `1` is a string.
Quoted scalars and the lines of block scalars get the string color,
and escapes such as `\n` in double quotes and `''` in single quotes get
the escape color. Indicators such as `-`, `:`, brackets, block scalar
headers and the document markers `---` and `...` get the punctuation
color. Anchors and aliases get the attribute color, tags get the type
color, and the names of directives such as `%YAML` get the keyword
color.

A quoted scalar that never closes goes on to the end of the file, or
to the next document marker.

### Markdown

`markdown.rs` follows CommonMark 0.31.2, along with the tables and task
lists of GitHub Flavored Markdown. Files ending in `.md`, `.markdown`,
`.mdown`, `.mkd`, `.mkdn` and `.mdwn` are Markdown.

Blocks are read a line at a time, the way `incorporateLine` in
commonmark.js, the reference parser, reads them. That includes its
column counting, where a tab stops every four columns and a container
can use up part of one. Headings, both the `#` kind and the setext
kind with its underline, get the keyword color. Code spans and code blocks
get the string color. The markers of block quotes and list items,
thematic breaks, fences, task markers and the pipes of tables get the
punctuation color. A fenced code block whose info string names a
language we have a lexer for, such as `rust` or `toml`, is lexed in
that language once the block ends. Its info string gets the attribute
color, and so do link destinations. HTML gets colors of its own, with
tag names as keywords, attribute names as attributes, values as
strings and comments as comments. Emphasis is plain, since colors
can't show it.

A paragraph keeps its lines until it ends, so that its text can be
read as a whole. Code spans, links, raw HTML and link reference
definitions can go on over several lines of a paragraph, and they get
their colors on each line they cover. Whether a backtick starts a code
span depends on whether a closing one comes later, and the lexer can
look there. In the same way, the text of a setext heading gets the
keyword color once its underline shows up. When a delimiter row turns
the last line of a paragraph into a table's header row, the lines
before it are lexed as a paragraph and the header as a row.

Whether `[text][label]`, `[label][]` or `[label]` is a link depends on
whether the document defines `label`, maybe further down. So the
lexer colors the definitions at the start of each paragraph when the
paragraph ends, but keeps the rest of its text, and the text of each
table cell, until the end of the document. By then it knows every
label. Labels match as CommonMark says, without regard to case or to
how much space they hold.

A backtick or a `<!--` that never closes would make the lexer read the
rest of the paragraph to look for its end. Many of them in a long
paragraph would take time that grows with the square of its length. So
the lexer remembers each closing text it didn't find and doesn't look
for it again.

### JavaScript

`javascript.rs` follows the ECMAScript standard. Files ending in `.js`,
`.mjs` and `.cjs` are JavaScript, and so are scripts that start with
a `#!` line that runs `node`.

A `/` can start a regular expression or divide, and only a parser can
tell which. The lexer guesses from the token before it. After a name,
a literal or a `]`, a `/` divides. After an operator or most keywords,
or where a statement starts, it starts a regular expression. `++` and
`--` don't change the guess, because they come right after an operand
or right before one. Two closing brackets need more care:

- A `)` ends an operand, except after the condition of `if`, `while`,
  `for` or `with`. A statement comes after that one, so
  `if (x) /a/.test(y)` holds a regular expression.
- A `}` that closes a block is followed by a statement, and one that
  closes an object literal ends an operand. A `{` starts an object
  literal after an operator or a keyword such as `return`, and a block
  anywhere else. After a `:`, it starts a block when the `:` ends a
  label or a case. We guess that from whether we're inside an object
  literal or other brackets.

So the lexer keeps a stack of the brackets it's inside of. The same
stack holds the `${` of each template literal, and the `}` that closes
one goes back to the template's text. A `)` or `]` never closes a
`${`. A closing bracket that matches nothing changes nothing. Only a
file with mismatched brackets has one, and the brackets around it
still count for the code after it.

The reserved words get the keyword color, and so do `let`, `static`,
`async` and `await`. Any word after `.` or `?.` names a property, and
so does a word followed by `:` or `(` where a property starts in an
object literal. Those are identifiers, so `x.default` and `{new: 1}`
don't have keywords in them. `as` and `from` are keywords only in
`import` and `export` declarations, and `of` only after the variable
in the parentheses of `for`. `true`, `false` and `null` get the
constant color. So do `undefined`, `NaN` and `Infinity`, which are
really global variables, because Sublime Text colors them that way.
Private names such as `#x` are identifiers. The `@` of a decorator and
the name after it, as in `@a.b`, get the attribute color.

A string can't go on to the next line unless a backslash comes before
the line break, so one without its closing quote ends with its line.
In strings and template literals, a backslash and the character after
it are an escape, except for a `\x` or `\u` without the hex digits it
needs. Old octal escapes such as `\012` count too. A regular expression
gets the string color, and a backslash and the character after it get
the escape color. A `/` inside a class such as `[/]` doesn't end it.
One without its closing `/` ends with its line. A `#!` line at the
very start of a file is a comment.

### HipHop.js

[HipHop.js](https://github.com/manuel-serrano/hiphop) adds
synchronous reactive statements to JavaScript. Files ending in
`.hh.js` and `.hh.mjs` are HipHop.js, and so are fenced code blocks
in Markdown marked `hiphop`. `javascript.rs` lexes them, with the
HipHop statements turned on.

HipHop code starts at the word `hiphop` and runs to the end of that
statement, as in `const prg = hiphop module() { ... }`. `hiphop` only
starts one before a word or a `{`, so `hiphop.x` and `hiphop(x)` are
names. Without a parser we have to guess where the statement ends. It
ends at a `;` or a `,` at its own level, or at a bracket that closes
around it. It also ends at a `}` that closes one of its blocks,
unless the next word goes on with the statement, such as `par` in
`fork { ... } par { ... }` or `every` in `do { ... } every (R.now)`.
A `module` or an `interface` always ends with its body, and a `,`
before the body belongs to its header, as in `implements A, B`.

Inside the statement and its blocks, HipHop's words are keywords
where its grammar puts them, and are names everywhere else. A signal
can be called `suspend`, and `let count = 0` is a JavaScript
declaration. So the lexer looks at the token before each word:

- Statements such as `fork`, `loop`, `emit`, `signal`, `in` and
  `out` are keywords where a statement starts. The word after `emit`,
  `sustain`, `run`, `break`, `signal`, `in`, `out`, `inout`, `module`
  and `interface` is a name.
- `par`, `when`, `every`, `from` and `toggle` are keywords after the
  `}` of a block. So are `kill`, `suspend` and `resume` after the `}`
  of an `async`, where they start its handlers.
- `immediate` and `count` are keywords in a delay, after a word such
  as `await` or `when`. `to` is a keyword after the delay that
  follows `from`.
- `combine`, `transient`, `as`, `from` and `to` are keywords after a
  name or a value, as in `out O = 0 combine f` and
  `run M() { a as b }`. `implements`, `extends` and `mirror` are
  keywords in the header of a module or an interface.

Parentheses hold JavaScript expressions, and so do the blocks after
`pragma`, `host`, `hop`, `async` and its handlers. HipHop's words
are names there. The signal fields `now`, `pre`, `nowval`, `preval`
and `signame`, as in `S.now`, are keywords anywhere in a HipHop
statement, unless a `(` comes after them. That way `Date.now()`
stays a call. `${` holds JavaScript that makes HipHop code, as in
`fork ${branches}`. Inside it, another `hiphop` can start a nested
statement.

The `/` rules of JavaScript apply too. A `{` after a HipHop word such
as `fork` or `abort` starts a block, and so does a `{` after the `)`
of a delay or of `emit S(...)`.

### TypeScript

TypeScript is JavaScript with types, and its tokens are JavaScript's.
Files ending in `.ts`, `.mts` and `.cts` are TypeScript, which takes in
declaration files such as `index.d.ts`. So are scripts that start with
a `#!` line that runs `ts-node`, `tsx` or `deno`, and fenced code
blocks in Markdown marked `ts` or `typescript`. `javascript.rs` lexes
them with TypeScript's rules turned on. `.tsx` files hold JSX, which
the lexer doesn't read, so they get no colors.

TypeScript's own words, such as `type`, `interface`, `readonly` and
`as`, aren't reserved. Code can use them as names, as in `node.type`
or `const type = 1`, and a lot of it does. The parser decides from
where a word is, and the lexer follows its rules as far as it can
without a parser:

- `type`, `interface`, `namespace`, `module` and `global` start
  declarations. They're keywords only where a declaration can start,
  and only before what they declare, on the same line, as in
  `type A = B`. A declaration can start where a statement can, after
  `export`, `default` and `declare`, and at the start of a block. It
  can also start on the line after an operand, after a `>` and after
  `void`, where JavaScript inserts a `;`. So in
  `for (const type of xs)` and `(type as T)`, `type` is a name.
  `import type` and `export type` are keywords before `{`, `*` or a
  name, except in `import type from "a"`, which imports the default
  export as `type`.
- Modifiers such as `private`, `readonly`, `declare` and `abstract`
  are keywords before a property name or a type on the same line, as
  in `private readonly x` or `readonly string[]`. Before a `:`, `?`
  or `=`, or a `(` right after them, as in `{ readonly: true }` or
  `get readonly()`, they're names.
- `as`, `satisfies` and the `is` of `x is string` are keywords after
  an operand on the same line and before a type. The type can start on
  the next line, or with the `|` of a union. In a mapped type,
  `[K in keyof T as U]`, `as` can also start a line. In `import` and
  `export`, the word after `as` is always a name, even a reserved one,
  as in `export { a as default }`.
- `keyof`, `infer`, `asserts`, `implements` and `unique symbol` are
  keywords before a name, and `keyof` also before a type in brackets.

The names of TypeScript's types, such as `string` and `number`, are
identifiers, as `u8` and `str` are in Rust. They get a color from
their names.

A few tokens change what a `/` or `{` after them means. A `!` right
after an operand asserts that it isn't null, as in `x!.y` or `x! / 2`,
so it ends the operand. In JavaScript, a `!` can't come there. A `{`
after a `>` opens a block, because the `>` closes type arguments, as in
`function f(): Promise<T> { ... }`. No expression compares something
with an object literal. A `void` before something that can't follow
the operator, such as `{` or `;`, is a type and ends an operand, so
the `{` in `function f(): void {` opens a block.

### Java

`java.rs` follows javac's tokenizer, `JavaTokenizer.java`, and the
parts of its parser, `JavacParser.java`, that decide where a
contextual keyword is a keyword. Files ending in `.java` are Java, and
so are Markdown code blocks marked `java`. The `java` launcher runs a
source file that starts with a `#!` line, so a script whose `#!` line
runs `java` is Java too, and that line gets the comment color.

Comments start with `//`, or go from `/*` to `*/`, and don't nest. A
string or a character literal ends with its line, even after a
backslash. A text block starts with `"""`, whitespace and a line
break, and ends at the next `"""` that no backslash escapes. When
something else follows the opening `"""` on its line, javac reports an
error there, and only the `"""` and the spaces after it get the string
color. Escapes such as `\n`, `\s`, `\0` and `\377` get the escape
color, and so do Unicode escapes such as `\u00e9`. In a text block, a
backslash at the end of a line joins the lines, and it gets the escape
color too. A backslash before anything else is plain string.

Numbers follow javac's `scanNumber`, which reads as far as a number
could go on and leaves the errors for later. So `0b12` and `1e` are
each one number. A suffix such as `f` ends a number, so `1.foo` is the
number `1.f` and the name `oo`. Names are made of the characters that
`Character.isJavaIdentifierPart` takes, such as letters, digits, `$`
and `_`.

The reserved words get the keyword color. They take in `_`, the
primitive types such as `int`, and `goto` and `const`, which mean
nothing. `true`, `false` and `null` get the constant color. Unlike in
JavaScript, a reserved word after a `.` is still a keyword, as in
`String.class` or `Outer.this`. Brackets, `.`, `,`, `;`, `:`, `::` and
`...` get the punctuation color. Other symbols, such as `->`, `?` and
`>>>=`, get the operator color. The `@` of an annotation and its name,
as in `@java.lang.Override`, get the attribute color, and a keyword
ends the name. In `@interface`, which declares an annotation type,
both parts get the keyword color.

Java's contextual keywords, such as `var`, `record` and `yield`, are
names to the tokenizer. The parser decides from the tokens around them
whether they are keywords. Code uses some of them as names a lot, as in
`Thread.yield()` or `List<Record> records`, so the lexer collects the
tokens first, and then looks at the tokens around each word the way
javac does. A contextual word after a `.` is always a name. Otherwise:

- `var`, `record` and `permits` are keywords before a name, as in
  `var x = 1`, `record Point(int x, int y)` and `permits A, B`. None of
  them can name a type, so a name never follows them otherwise.
- `sealed` and `non-sealed` are keywords before another modifier,
  `class`, `interface`, `enum` or an annotation. javac reads
  `non-sealed` as `non`, `-` and `sealed`, and only as a keyword when
  nothing is between them, so `non - sealed` subtracts.
- `yield` is a keyword at the start of a statement, before something
  that can start an expression, as javac's `blockStatement` decides.
  So `yield x;` and `yield (x);` have keywords, and `yield = 1;`,
  `yield++;` and `yield(a, b);` don't. A statement starts after `;`,
  `{`, `}`, `else` and `do`, after the `)` around the condition of
  `if`, `while` or `for`, and after the `:` of a `case`, of `default`
  or of a label.
- `when` is a keyword in a `case` label, after the name that a pattern
  binds or the `)` of a record pattern, as in
  `case Point(var x, var y) when x > y ->`. Before the `->` or `:`, as
  in `case Foo when ->`, it's the name that the pattern binds.
- `module` is a keyword before the name and the `{` of a module
  declaration, which is only at the top level, and so is an `open`
  before it. Inside the module's braces, `requires`, `exports`,
  `opens`, `uses` and `provides` are keywords at the start of a
  directive. So are `transitive` after `requires`, unless `;` or `.`
  follows it, `to` after the package's name in `exports` and `opens`,
  and `with` after the service's name in `provides`. In
  `import module java.base;`, `module` is a keyword before the
  module's name.

### Groovy

`groovy.rs` follows the lexer of Parrot, the parser of Groovy 6.0,
which is written with ANTLR in `GroovyLexer.g4`, and the parts of its
grammar, `GroovyParser.g4`, that decide where a keyword is a name.
Files ending in `.groovy`, `.gvy`, `.gy` and `.gsh` are Groovy, and so
are Gradle's build scripts in `.gradle` files, Jenkins pipelines in
files called `Jenkinsfile`, `Jenkinsfile.*` or `*.Jenkinsfile`, scripts
whose `#!` line runs `groovy`, and Markdown code blocks marked `groovy`
or `gradle`. Gradle's Kotlin scripts end in `.gradle.kts`, so they
aren't Groovy. The `#!` lines at the top of a script get the comment
color.

Comments start with `//`, or go from `/*` to `*/`, and don't nest. A
string between `'`s or `"`s ends with its line, unless a backslash at
the end of the line joins it to the next. A string between three `'`s
or `"`s can go on for lines, and in a run of up to five quotes, the
last three end it. ANTLR takes the longest match for a token, so three
quotes without an end are an empty string and a quote, unless an
interpolation follows them. Escapes such as `\n`, `\$`, `\377` and
`\u00e9` get the escape color, and so does a backslash at the end of a
line. Groovy rejects a backslash before anything else, which stays
plain string.

Strings between `"`s, or three of them, are GStrings. In those, a `$`
starts an interpolation: code between braces, as in `${a.b()}`, or a
name and a path of names after `.`s, as in `$a.b.c`. The path stops
before a `.` that no name follows, as Groovy's `RollBackOne` rule
does. The lexer keeps a stack of modes, as Groovy's does, so strings
and braces nest in the code of an interpolation, as in
`"a ${f("b${c}")} d"`. As in Groovy, any closing bracket leaves the
mode that the last opening bracket entered, so a stray `)` ends an
interpolation. The `$` and the braces around the code get the
punctuation color, and the code between them is lexed like the rest of
the file. The names in a path are identifiers, even ones such as
`class`.

A `/` divides after a value: a name, a number, a string, `true`,
`false`, `null`, `this`, `)`, `]`, `}`, `++` or `--`, which are the
tokens that Groovy's `isRegexAllowed` looks for. Anywhere else, even
after a line break or a keyword such as `return`, it starts a slashy
string such as `/\d+/`, if a `/` comes later to end it, even lines
later. Without one, it divides after all. So in `x = a\n/ 2 /`, the
second line holds a string. In a slashy string, only `\/` is an
escape, and a `$` starts an interpolation before a letter, `_` or `{`,
and is text before anything else. A dollar-slashy string goes from
`$/` to `/$`, has the escapes `$$`, `$/` and `$/$`, and interpolations
too. One without its end, or with nothing in it, is the name `$` and a
`/`. Because of the longest match, a slashy string without its end
ends at the `/` of its last `\/`, and a dollar-slashy one at the `/$`
of its last `$/$`, or it starts an interpolation at the second `$` of
its last `$$` before a name. Groovy 6.0.1, which isn't out yet, changes
the rule for `/` so that it divides after more words, such as `class`
in `a.class / 2`. We follow 6.0.0.

Numbers follow Java's, with the suffixes `G` and `g` for `BigInteger`
and `BigDecimal`, and `I` and `i` for `Integer`. A `.` needs digits
after it, so `1..2` is a range, and `1.e5` is `1`, `.` and `e5`. As
ANTLR does, a number takes the longest of the forms that match, and a
name can follow it, so `1e` is `1` and `e`, and `0x` is `0` and `x`. An
underscore at the end of a number is an error, but it's still part of
the number.

Names are made of letters, digits, `$` and `_`, as in Java, but
without the characters that Java ignores in names. Brackets, `.`, `,`,
`;`, `:`, `::` and `...` get the punctuation color. Other symbols, such
as `?.`, `*.`, `??.`, `.&`, `?:`, `?=`, `<=>`, `=~`, `==~`, `**`,
`===`, `==>`, `..<`, `<..<` and `->`, get the operator color. Before
white space, `!in` and `!instanceof` are operators, and so is `!in`
before an opening bracket. Their `!` gets the operator color and their
word the keyword color. In `a?[0]`, the
`?` gets the operator color and the `[` the punctuation color. The `@`
of an annotation and its name, as in `@groovy.transform.Field`, get
the attribute color, and `@interface` the keyword color. In `a.@b`,
which reads a field rather than a property, the `@` is an operator.

The lexer reserves all of Groovy's keywords: Java's, `def`, `in`, `as`,
`trait` and `threadsafe`, and Groovy 6's `val`, `async`, `await`,
`defer` and `module`. `true`, `false` and `null` get the constant
color. The parser takes keywords as names in some places, though, so
the lexer collects the tokens first and then looks at the tokens
around each word:

- After `.`, `?.`, `*.`, `??.`, `.&`, `::` or `.@`, any word names a
  member, as in `a.class` or `System.in`, even after line breaks. So
  does a word after type arguments there, as in `a.<T>for()`. Only the
  `new` of `outer.new Inner()` stays a keyword.
- A keyword is a name as the key of a map entry or a named argument:
  before a `:` after `[`, `(` or `,`, as in `[in: 1]` and
  `f(class: x)`, or right after the name of a command, as in
  `f default: 1`. But not in a `case` label, as in `case 1, null:`.
  Before an `=` in the arguments of an annotation, as in `@A(if = 1)`,
  it names an element.
- The first name in `package` and `import` can be `def`, `in`, `as` or
  `trait`.
- The parser's `identifier` rule takes `as`, `in`, `trait`, `record`,
  `sealed`, `permits`, `module`, `var`, `val`, `yield`, `async`,
  `await` and `defer` as names. They're keywords only where its other
  rules read them as such:
  - `in` between a value and the start of an expression, as in
    `for (x in xs)`, and `as` between a value and a type, as in
    `x as String`. So in `{ in -> in.read() }`, `in` is a name.
  - `var` and `val` before a name, a modifier, a primitive type or an
    annotation, or before names in parentheses and an `=`, as in
    `var (a, b) = c`. In `val in xs` and `val as T`, `val` is a name.
  - `trait` and `record` before a name, but not after a value, as in
    `Record record`. `sealed` before a modifier, a word that starts a
    class, or an annotation. `permits` after the name or the type
    parameters of a class, and before a name. `module` between
    `import` and a name.
  - `yield` at the start of a statement in the body of a switch
    expression, before an expression, and before `return`. A `switch`
    that doesn't start a statement is an expression, and so is one
    whose labels end with `->` or list values with commas, which a
    switch statement can't have.
  - `async` before `{`, or before parameters and `->`. `await` before
    an expression, as in `await(t)`, but not after the parentheses of
    a cast, as in `(T) await(t)`. `defer` at the start of a statement
    in the body of an async closure, before an expression.

Statements start after the line breaks that Groovy's parser sees,
which are the ones outside of `(` and `[`, after `;`, `{`, `}` and
`->`, and after the `:` of a `case` or a label.

### JSON

`json.rs` follows RFC 8259. Files ending in `.json`, `.jsonc`,
`.jsonl`, `.ndjson`, `.geojson`, `.ipynb` and `.webmanifest` are JSON,
and so are `composer.lock`, `flake.lock` and `Pipfile.lock`. Many
files that end in `.json`, such as `tsconfig.json` and VS Code's
settings, have `//` and `/* */` comments, so the lexer reads those in
every JSON file. Nothing else in JSON can start with a `/`.

Keys are identifiers, as in TOML and YAML, and their quotes are plain.
In JSON every key is quoted, so coloring keys as strings would color
most of the file the same. The lexer keeps a stack of the objects and
arrays it's inside of. A string is a key when it comes right after a
`{`, or after a comma in an object, with only whitespace and comments
before it. Its `:` can come on a later line. A `}` or `]` that doesn't
close the innermost bracket is an error in the file. It closes
everything back to the innermost bracket of its own kind, so that the
keys after it are still keys. When no bracket of its kind is open, it
changes nothing.

Strings get the string color, and escapes such as `\n` and `\u00e9`
get the escape color. A backslash before any other character is plain
string. A string can't go on to the next line, so one without its
closing quote ends with its line. Numbers get the number color, and
`true`, `false` and `null` get the constant color. Anything else that
isn't a space, a bracket or a quote is one plain word, so `truex` and
`01` aren't partly colored. That includes the extra values of JSON5,
such as `NaN` and `0x1F`.

### Kotlin

`kotlin.rs` follows the lexer of the Kotlin 2.4.21 compiler,
`Kotlin.flex`, and its parser, `KotlinParsing` and
`KotlinExpressionParsing`, for the soft keywords. Files ending in
`.kt` and `.kts` are Kotlin, so Gradle's `build.gradle.kts` is too. So
are scripts whose `#!` line runs `kotlin`, `kotlinc` or `kscript`, and
Markdown code blocks marked `kotlin`, `kt` or `kts`.

Comments start with `//`, or go from `/*` to `*/`, and block comments
nest, so `/* a /* b */ c */` is one comment. One without its end runs
on to the end of the text. A `#!` line at the very start is a comment
too, but only when a line break follows it. The lexer checks that the
line starts the text through `zzCurrentPos`, which JFlex moves to the
end of the text when the line runs on to it. The compiler reads `\r`
as a line break, as it reads files with their line breaks turned into
`\n`, and so do we.

A string between single `"`s ends with its line. A raw string starts
with `"""`, has no escapes, and ends at the last three quotes of the
next run of three or more. Templates work in both. A `$` and a name, as
in `$x` or `` $`a b` ``, puts the name in the string, and `${` starts
an expression that `}` ends, which can hold strings of its own and go
on over lines. The lexer keeps a stack of states for that, and so do
we. After `$$"` or `$$"""`, which Kotlin 2.1 added, it takes that many `$`s to
start a template, and the ones before them are text, so in `$$"$$$x"`
the first `$` is text. The `$`, `${` and `}` of a template get the
punctuation color, and the code in it is lexed like the rest of the
file. The `$`s before a string get the string color. Escapes such as
`\n`, `\$` and `\u00e9` get the escape color, in strings and in
character literals. The lexer reads a backslash and any character after
it as an escape, and the compiler rejects those it doesn't know later,
so `\q` gets the string color. A character literal ends with its line,
and the lexer reads up to the next `'` as one, so `'ab'` is one token.

Numbers follow `INTEGER_LITERAL` and `DOUBLE_LITERAL`, as the longest
that matches. A float needs a digit after its point, so `1.foo` is `1`,
`.` and `foo`, and `1..2` is a range. `1e` is one number, since the
exponent's digits may be missing, and so is `.5`, even in `x.5`.
Integers can end with `u`, `L` or both, as in `1uL`, and floats with
`f`. Names are made of letters, digits and `_`, which are Unicode's L
and Nd, as JFlex's `[:letter:]` and `[:digit:]` are, or anything but a
line break between backquotes. A `$` and a name outside of a string is
a name too, which old versions of Kotlin used for backing fields. A
backquote without its pair puts the lexer in a state of its own, which
reads code as the first state does and never ends, so a `}` after it
doesn't end the template it's in.

The hard keywords, such as `fun`, `val` and `when`, get the keyword
color, and so do `!in`, `!is` and `as?`. `true`, `false` and `null` get
the constant color. Brackets, `.`, `,`, `;`, `:` and `::` get the
punctuation color, and the other symbols the operator color. The parser
joins `?` and `.`, or `?` and `:`, where they touch, into `?.` and
`?:`, and then both get the operator color, but in a receiver type, as
in `fun A?.f()`, the `.` is punctuation. The `@` of an annotation, its
use-site target with its `:`, and its name get the attribute color, as
in `@file:JvmName` or `@a.b.C`. A label and its `@` get the lifetime
color, which Rust's labels get too, as in `loop@` and `break@loop`.

Most of Kotlin's keywords are soft: `data`, `get`, `by`, `constructor`
and 46 others are names to the lexer, and the parser turns a name
into a keyword where it reads it as one. It does that as it goes, even
while it looks ahead, and when it backs up to try another way, the
keyword stays until some later step reads the word as a name again.
So whether a word ends up a keyword depends on the order in which the
parser tries things, which the tokens around it don't tell. `Parser`
follows the compiler's parser step by step instead, as a port that
builds no tree. It keeps the type of each token in an array that it
changes as the compiler's `PsiBuilder` does, and it backs up the same
way. It records which tokens belong to the head of an annotation or to
a label, and drops those records when it backs up past them, as the
compiler drops the tree it built. The parser's rules put modifiers
such as `override` and `vararg` before declarations, parameters and
type parameters, `in` and `out` in type arguments, `suspend` and
`dynamic` in types, `get`, `set` and `field` after a property, `by`
after a property's type or a supertype, `where`, `constructor`, `init`,
`catch`, `finally`, `import`, `context` and the use-site targets of
annotations. Everywhere else, such as in `x.data`, `fun f(data: Int)`
or `a by b`, the words are names.

The compiler parses a `.kt` file as a list of declarations and a
`.kts` file as a script, whose top level holds statements too. The
lexer doesn't know which it has, so it reads every file as a script,
which reads a valid file's declarations the same way. The one
difference we know of is context receivers, as in
`context(A) fun f()`. The parser reports them as a failed list of
context parameters, since they are types, and a script's top level
gives up on such a list and reads it as a call. There we only give up
on a list that doesn't end at its `)`, as a call such as
`context(C::class) { }` doesn't. A script stops at a `}` that closes
nothing, and the compiler reads the rest as errors. We go on after it,
so that a stray `}` in code that is being edited leaves the rest of the
file its colors. The parser gives up when the code nests more than a
thousand levels deep, or after many more steps than the file has
tokens, so that no text can make it slow or run out of stack. The
words after that point are names.

### Zig

`zig.rs` follows the tokenizer in Zig's standard library,
`lib/std/zig/tokenizer.zig`. Files ending in `.zig` are Zig, and so
are `.zon` files such as `build.zig.zon`, which hold Zig values.

Zig is easy to lex. It has no block comments, and no string can go on
to the next line. A multiline string is a run of lines that each start
with `\\`, and each of those lines gets the string color on its own.

Comments, including doc comments that start with `///` or `//!`, get
the comment color. Strings and characters get the string color, and
escapes such as `\n`, `\x7f` and `\u{1F600}` get the escape color. A
backslash before any other character is plain string. A string without
its closing quote ends with its line, as it does in the tokenizer.

Keywords and builtins such as `@import` get the keyword color. Nobody
can define a builtin, so they are part of the language like keywords.
`true`, `false`, `null` and `undefined` are identifiers to the
tokenizer, but no declaration can have those names, so they get the
constant color. Every other name is an identifier, including types
such as `u8` and quoted names such as `@"with spaces"`. Identifiers are
ASCII only in Zig. Older versions of Zig had `async`, `await` and
`usingnamespace` as keywords, but they are names now. The `Io`
interface has methods called `async` and `await`, so they stay plain.

The tokenizer reads a number loosely and leaves checking it to the
compiler. After the first digit it takes any letters, digits and
underscores, a sign right after `e`, `E`, `p` or `P`, and one period
that has a letter or digit after it. The lexer reads numbers the same
way, so `0x1.8p+3` is one number, and `0..2` is `0`, `..` and `2`.
Brackets, `,`, `;`, `:` and `.` get the punctuation color. Other
symbols, such as `.*`, `?` and `+%=`, get the operator color. To the
tokenizer, `.?` is a `.` and a `?`, so it gets both colors.

### LLVM IR

`llvm.rs` follows LLVM's own lexer, `llvm/lib/AsmParser/LLLexer.cpp`.
Files ending in `.ll` are LLVM IR, and so are Markdown code blocks
marked `llvm`.

Names of values start with a sigil. Local values and basic blocks have
`%`, globals have `@`, comdats `$`, metadata `!`, attribute groups `#`
and summary entries `^`. These names are identifiers, and so are
numbered ones such as `%0` and `!12`. To LLVM, `!12` is a `!` followed
by a number, but it names a node the way `!foo` does. The `%` of a
local value isn't part of its identifier. A basic block's label leaves
out the `%`, as in `entry:`, so the label gets the same color as the
`%entry` in a branch to it. A name such as `!DILocation` right before
a `(` is a kind of node that only LLVM can define, so it gets the
keyword color.

Every bare word is a keyword, a type or a constant. LLVM has hundreds
of keywords, mostly attributes and calling conventions, and adds more
in most releases. A bare word that isn't one is an error, so we don't
list them. Types are words such as `ptr`, `float` and `i32`. Constants
are `true`, `false`, `null`, `none`, `undef`, `poison` and
`zeroinitializer`, and the values of enums in debug info, such as
`DW_TAG_member` and `DIFlagPrototyped`. Like LLVM, the lexer ends an
integer type at its last digit, so `i32x` is `i32` and `x`. It reads
`cc10` as the keyword `cc` and the number `10`.

To LLVM, any run of letters, digits, `-`, `$`, `.` and `_` followed by
a colon is a label. That includes the names of fields, as in
`!DILocation(line: 3)`. In `memory(argmem: read)` and a few other
attributes, the parser tells LLVM's lexer to read the name as a word
instead. We can't tell these apart the way the parser does, so we look
at where the label is. A label at the start of its line is a basic
block, unless it's inside parentheses. That's how a field looks in a
node that goes on over several lines. Any other label is a field, and
its name gets the colors it would have without the colon. So `line` and
`argmem` get the keyword color, and the `float` in
`denormal_fpenv(float: ieee)` gets the type color.

Comments start with `;`, or go between `/*` and `*/`. A string reads
up to the next quote, even on another line, and a backslash doesn't
stop a quote from ending it. The only escapes are `\\` and a backslash
followed by two hex digits, such as `\0A`. Quoted names such as
`@"a b"` are identifiers.

Numbers include floats written as their bits in hexadecimal, such as
`0x3FF0000000000000`. A letter after the `0x` gives the type, as in
`0xK4000C000000000000000`. Integers can be in hexadecimal too, as in
`u0xFF`, and floats can be `+inf`, `-qnan` or `+nan(0x8)`. Like LLVM,
the lexer reads a NaN's payload up to the `)`, even on another line. A
quoted label can go on over lines too.

`=`, `*` and `|` get the operator color. Other symbols get the
punctuation color.

### Lua

`lua.rs` follows the lexer of Lua 5.5, `src/llex.c`. Files ending in
`.lua` are Lua, and so are LuaRocks' `.rockspec` files, Luacheck's
`.luacheckrc`, scripts that start with a `#!` line that runs `lua` or
`luajit`, and Markdown code blocks marked `lua`. Like `luaL_loadfile`,
the lexer reads a first line that starts with `#`, as in
`#!/usr/bin/env lua`, as a comment.

Comments start with `--` and end with their line, unless a long
bracket such as `[[` or `[==[` comes right after the `--`. Then the
comment goes on to the closing bracket of the same level, such as
`]==]`, on whatever line that is. Long strings use the same brackets.
They have no escapes, so they get the string color all the way
through. A long string or comment without its closing bracket goes on
to the end of the file.

Short strings get the string color, and escapes get the escape color.
These are `\n` and the other letters, `\x` with two hex digits, up to
three decimal digits for a byte, `\u{...}` up to `7FFFFFFF`, an escaped
line break, and `\z`, which skips the spaces and line breaks after it.
The escape takes in what it skips, so a string can go on over lines
through `\z` or an escaped line break. A backslash before anything
else is plain string, and so are a decimal escape above 255 and a `\u`
escape above `7FFFFFFF`. Lua rejects those. Otherwise a string without
its closing quote ends with its line.

Lua reads a number loosely and checks it afterwards. It takes digits,
hexadecimal letters, periods, and a sign right after the exponent's
letter, which is `p` after `0x` and `e` otherwise. So `0x1e+2` is
`0x1e`, `+` and `2`, and `1..2` is one number that Lua rejects. Lua
stops with an error when a letter comes right after a number. The
lexer takes the rest of the name as part of the number instead, so
LuaJIT's `1ULL`, `0x10LL` and `12i` are numbers.

Keywords get the keyword color. `true`, `false`, `nil` and `...`, the
arguments of a function that takes any number of them, get the
constant color. Brackets, `;`, `:`, `::`, `,` and `.` get the
punctuation color, and other symbols the operator color. Names are
identifiers. Lua only takes ASCII letters in them, but LuaJIT and Lua
built with `LUA_UCID` take other characters too, and so does the
lexer, so `éfor` is one name rather than a byte and `for`.

Two things depend on more than the token itself. Lua 5.5 has a
`global` declaration, but it only reserves the word when it's built
without `LUA_COMPAT_GLOBAL`, which is on by default, so that older code
that uses `global` as a name still works. Instead, the parser reads a
`global` where a statement starts as a declaration when a name, `<`,
`*` or `function` comes after it, and as a name everywhere else, as in
`global.x` or `f(global)`. The lexer does the same. Lua has nothing
that ends a statement, so one can start after any token that can end
an expression, such as a name, a string or a `)`, and after the
keywords that start a block, such as `do` and `then`. A `global` after
an operator, a `(`, a `,`, a `.` or a keyword that needs an expression
or a name after it, such as `return`, `if` or `local`, is a name. So is
the name that `global global` declares.

Attributes such as `<const>` and `<close>` go before the names of a
`local` or `global` declaration, as in `local <const> x, y`, or after
one of them, as in `local f <close> = io.open(p)`. The lexer follows
the names of each declaration, and gives the `<`, the name and the `>`
of each attribute the attribute color. Elsewhere, `<` and `>` are
comparisons.

### Python

`python.rs` follows CPython's tokenizer, `Parser/lexer/lexer.c`. Files
ending in `.py`, `.pyi` and `.pyw` are Python, and so are scripts that
start with a `#!` line that runs Python, and Markdown code blocks marked
`py`, `python` or `python3`.

Comments start with `#`. Strings can have a prefix such as `r`, `b` or
`rb`. Escapes such as `\n`, `\x7f` and `\N{DASH}` get the escape
color, except in raw strings. `\N`, `\u` and `\U` don't work in bytes,
so they are plain string there. A backslash before any other character
is plain string too. A string that isn't triple-quoted ends with its
line, unless a backslash joins the next line to it.

Since Python 3.12, the tokenizer splits the fields of an f-string into
tokens like any other code. A field can hold strings with the same
quotes as the f-string around it, and comments and line breaks, even
in an f-string that isn't triple-quoted. So the lexer keeps a stack of
the brackets and fields it's inside of, as the JavaScript lexer does
for template literals. The text of an f-string gets the string color,
and doubled braces such as `{{` get the escape color. The braces
around a field get the punctuation color, and the code in it gets the
usual colors. A `:` in a field, outside of any brackets, starts the
format spec, as in `{x:>10}`. That's true even in `{x:=5}`, where the
spec is `=5`. The spec is text, except that a `{` in it starts another
field. A conversion such as `!r` gets the operator color. T-strings,
which start with `t`, are lexed the same way.

`True`, `False` and `None` get the constant color. So do `...`,
`NotImplemented`, `Ellipsis` and `__debug__`, because Sublime Text
colors them that way. Other keywords get the keyword color. Every
other name is an identifier, including `self` and built-in functions
such as `print`. A name after `.` is always an identifier.

`match`, `case`, `type` and `lazy` are soft keywords. They are keywords
in some statements and names everywhere else. The lexer guesses which
from the other tokens in the statement. A statement goes on over
several lines when brackets or a backslash join them, and the lexer
looks at all of them.

- `match` and `case` are keywords at the start of a statement, when
  what follows them can start an expression or a pattern. That's a
  name, a literal, a bracket, `-`, `*` or `not`. Then the statement
  must end with a `:` outside of brackets, for `match`, or have one,
  for `case`, since a `case` can have its body on the same line. So
  `match x:` and `match(x):` have keywords, and `match = 1`,
  `match.group()` and `match(x)` don't.
- `type X = int` makes a type alias. Two names in a row are an error
  anywhere else, so `type` is a keyword when a name follows it.
- `lazy` is a keyword when `import` or `from` follows it, as in
  `lazy import json`. Python 3.15 added these lazy imports.

A decorator is a `@` at the start of a statement. The `@` and the
dotted name after it, as in `@functools.cache`, get the attribute
color. A decorator can be any expression, so a keyword ends the name,
as in `@False or f`. Any other `@` multiplies matrices and gets the
operator color.

The tokenizer stops a number where it can't go on, and so does the
lexer. So `1if` is the number `1` and the keyword `if`, and `0x1for`
is `0x1f` and `or`. Brackets, `,`, `;`, `:` and `.` get the punctuation
color. Other symbols, such as `->`, `:=` and `**=`, get the operator
color.

### Shell scripts

`sh.rs` follows the parser of bash 5.3, mostly `read_token`,
`read_token_word` and `parse_matched_pair` in `parse.y`. Files ending
in `.sh` and `.bash` are shell scripts, and so are bash's startup files
such as `.bashrc` and `.profile`, and the `PKGBUILD` and `APKBUILD`
files of Arch Linux and Alpine. So are scripts that start with a `#!`
line that runs sh, bash, dash, ash, ksh, mksh or zsh, and Markdown code
blocks marked `sh`, `bash` or `shell`. Scripts for POSIX sh, dash and ksh mostly use
a part of bash's syntax, so they get the same colors.

Whether a word is a reserved word, such as `if` or `done`, depends on
the tokens before it. So `echo if` has no keyword, and `case x in`
has two. Bash decides from the last two tokens and a few flags, such
as whether it's reading the patterns of a `case`, in
`special_case_tokens` and `CHECK_FOR_RESERVED_WORD`. `State` keeps the
same tokens and flags. A word with a quote, a backslash or a `$` in
it is never a reserved word. `{`, `}` and `!` are reserved words too,
but they get the punctuation and operator colors.

The name of a command, such as `grep` or `./configure`, is an
identifier when it's a plain word, like a function call in other
languages. Its arguments are plain. A parameter's name is an
identifier, with the `$` before it as punctuation. So are the names
in assignments such as `x=1` and `a[i]+=2`, the variable of a `for`
loop, and names in arithmetic. So `x` gets the same color in `x=1`,
`$x`, `${x:-y}` and `$((x + 1))`. Bash reads assignments before the
name of a command, and as arguments of builtins such as `local` and
`export`. The arguments of `local`, `export`, `declare`, `readonly`
and `typeset` that are names are identifiers too.

Quoted strings get the string color. In double quotes, a backslash
before `$`, `` ` ``, `"`, `\` or a line break is an escape, and other
backslashes are plain string. Outside of quotes, a backslash and the
character after it are an escape. In `$'...'`, escapes such as `\n`,
`\x41` and `\cA` get the escape color, as `ansicstr` in
`lib/sh/strtrans.c` reads them. Expansions inside double quotes keep
their colors. `$(...)`, backquotes and `<(...)` hold commands, which
are lexed like the rest of the file. Numbers only get a color in
arithmetic, and in redirections such as `2>&1`. Redirections and the
operators between commands, such as `|` and `&&`, get the operator
color, and `;`, `;;` and parentheses get the punctuation color.

The delimiter of a here-document and the line that ends its body get
the attribute color. The body gets the string color. If no part of
the delimiter is quoted, the body's expansions keep their colors, and
`\$`, `` \` `` and `\\` are escapes.

In `[[ ... ]]`, words such as `-f`, `==` and `=~` get the operator
color where `cond_term` expects an operator. So in `[[ -f == ]]`, the
`==` is the operand of `-f`. A regular expression after `=~` can hold
`(` and `|`.

Bash has some surprises that the lexer copies:

- `((` starts an arithmetic command, unless the `)` that matches the
  second `(` has no `)` right after it. Then it's a subshell inside a
  subshell. Bash reads that second `)` without removing a line
  continuation before it. When there's no `)` at all, which bash
  rejects, we read `((` as arithmetic.
- Where a command starts, brackets after a name belong to the word
  even when no `=` follows, so `a[1 2]` is one word. The brackets can
  go on to later lines.
- The first `}` ends `${...}` unless it's quoted or in another
  expansion, so `${x:-{a}}` is `${x:-{a}` followed by a `}`. Inside
  `${...}`, `$'...'` is read even in double quotes.
- In `$((...))` and `$[...]`, bash only nests quotes and `$(...)`, so a
  `)` inside a `${...}` can end the expression. We read the `${` and
  `}` there as tokens of their own. In an extended pattern such as
  `@(a|b)`, and in the parentheses of a regular expression, only
  quotes nest.
- A here-document that is still open when its `$(...)` ends starts on
  the line after the `)`, before the here-documents outside. Inside
  `$(...)`, a line that starts with the delimiter and has a `)` later
  on it ends the body, as in `EOF)`. Bash keeps that for old scripts.
- Extended patterns such as `@(a|b)` are part of a word. Bash only
  reads them with the `extglob` option, and without it they're an
  error, so we always read them. The exception is `!(` where a command
  starts, which without `extglob` is a `!` before a subshell.

Bash removes each line continuation, a `\` before a line break, as it
reads the text. So a word or an operator can go on on the next line.
`the\` followed by a line that starts with `n` is the reserved word
`then`, and `>\` followed by `&2` is `>&2`. Bash doesn't remove a
continuation after another `\`, in single quotes or `$'...'`, in a
comment, or in the body of a here-document whose delimiter is quoted.
`Joined` in `sh.rs` makes a copy of the text without the continuations
that bash removes. The lexer reads that copy, and reads quotes, comments
and those bodies from the text itself. A continuation gets the escape
color, and a token that goes on over one gets its color on both sides.
A comment can end at a continuation, and then the line ends there too.
In the body of a here-document with an unquoted delimiter, a
continuation joins two lines before bash compares them with the
delimiter. So whether a line such as `EOF\` ends the body depends on
the line after it.

Expansions and quotes can nest, and each level takes some stack, so
beyond 64 levels the lexer reads them as plain text.

### Dockerfiles

`dockerfile.rs` follows BuildKit's Dockerfile parser in
`frontend/dockerfile/parser`, and the way BuildKit then reads the
arguments of each instruction. Files named `Dockerfile` or
`Containerfile`, variants such as `Dockerfile.dev` and `dev.Dockerfile`,
and files ending in `.dockerfile` or `.containerfile` are Dockerfiles.
So are Markdown code blocks marked `dockerfile`, `containerfile` or
`docker`.

A line that ends with the escape character goes on on the next one.
BuildKit skips comment lines and blank lines inside such an
instruction, even inside quotes. So the lexer first gathers the lines
of an instruction, colors its comment lines, and joins the rest with
nothing between them, as BuildKit does, so a word can go on on the
next line. Then it lexes the joined text, and maps the colors back to
the lines they came from. A token that goes on over a line gets its
color on both lines. The escape character is `\` unless an
`escape` directive at the top of the file makes it `` ` ``. BuildKit
only takes it as a line continuation when something other than the
escape character comes before it, so a line that ends in `\\` doesn't
go on. It also removes all carriage returns from the end of a line, and
all whitespace, even U+00A0, from the ends of an instruction.

Instructions such as `FROM` and `RUN` get the keyword color, and so do
`AS` in `FROM`, and `CMD` and `NONE` in `HEALTHCHECK`. Instructions
that BuildKit doesn't know are plain. Flags such as `--mount=...` get
the attribute color. The names that `ARG`, `ENV` and `LABEL` set are
identifiers, and so are variables such as `$x` and `${x:-y}`, so a
variable gets the same color where it's set, where the Dockerfile uses
it and where a shell command uses it. Images and stage names in `FROM`
and `--from` are identifiers too, so a stage gets the same color where
it's named and where it's used. Quotes, escapes and variables are read
the way BuildKit's `shell` package reads them, and ports in `EXPOSE`
get the number color. Parser directives such as
`# syntax=docker/dockerfile:1` get the attribute color, and only count
at the top of the file, before any other line.

`RUN`, `CMD`, `ENTRYPOINT` and `HEALTHCHECK CMD` hold commands. In the
shell form, they're lexed with the shell lexer. We give it the joined
text, which is what BuildKit gives the shell. A command in the JSON
form, such as `CMD ["a", "b"]`, is lexed as JSON. BuildKit takes the
arguments as JSON when they read as a JSON array of strings, and as a
shell command otherwise, as in `RUN [ -f a ] && b`.
A `SHELL` instruction that names a shell outside the sh family, such as
`powershell` or `cmd`, makes the commands after it plain until the next
`FROM`. We can't tell whether an image is for Windows, where the shell
is `cmd`. But Dockerfiles for Windows almost always make `` ` `` the
escape character, so with that, commands are plain until a `SHELL`
names a shell in the sh family.

`RUN`, `COPY` and `ADD` can read here-documents. BuildKit splits the
whole instruction into words with its `shell` package, and takes each
word that starts with `<<`, such as `<<EOF`, `<<-EOF` or `<<"EOF"`, as
one. The package keeps the spaces after `<<` in the word, so
`cat << EOF` has a here-document, but `cat<<EOF` doesn't. Two quirks of
the package matter here, and we follow both. When it can't read the
instruction, for example because a quote isn't closed, BuildKit finds
no here-documents at all, and neither do we. And at a `${` with an
operator, as in `<<EOF${x:-y}`, the package forgets the part of the
word before it, so that word doesn't start with `<<` any more.

The bodies start on the line after the instruction. They are colored as
follows:

- When a `RUN` is just one here-document, BuildKit runs its body as a
  script. We lex it as shell code, or in the language that its `#!`
  line names, such as Python. The command isn't shell code then, so
  its word gets the colors it gets in a `COPY`.
- Otherwise the shell reads the bodies of a `RUN`'s here-documents, so
  the shell lexer gets them along with the command, and colors them as
  it does in a script.
- The bodies in a `COPY` or an `ADD` are the contents of files.
  BuildKit splits the arguments at blanks, and only copies a body for
  a word that is a here-document on its own. So in `COPY << EOF /x`,
  the body is lost, and `<<` and `EOF` are the names of files, which is
  how we color them. When there's one body, and the name of the file
  it goes to says what language it's in, as in
  `COPY <<EOF /app/main.py`, the body is lexed in that language.
  Otherwise it gets the string color. When the delimiter isn't quoted,
  BuildKit expands the variables in the body and removes the `\` from
  escapes such as `\$`, but leaves quotes alone. So the variables and
  escapes get their own colors.

The line that ends a body gets the attribute color, as in a shell
script. After `<<-`, BuildKit removes the tabs at the start of each
line of a body, and so do we before we lex it in another language.

### fish scripts

`fish.rs` follows fish 4.9: its tokenizer in `src/tokenizer.rs`, its
parser in `src/ast.rs`, and the way it expands words. Files ending in
`.fish` are fish scripts, and so are scripts with a `#!` line that runs
fish, and Markdown code blocks marked `fish`.

The tokenizer finds where a word ends by counting the parentheses,
braces and brackets in it, and by skipping its quotes. Inside them,
blanks, line feeds and operators don't end the word. So `(a; b)c` and
`{a, b}` are one word each. One that never closes takes the word to the
end of the text, as it does in fish. A `{` where a command starts opens
a block instead, as in `{ echo a; }`. The tokenizer decides where that
is, and it doesn't always agree with the parser, so we follow it.

Whether a word is a keyword depends on where the parser is, which
`Parser` keeps. `end`, `else` and `case` end a list of jobs, `and` and
`or` start a job, `time` starts a pipeline, and `not` and `!` start a
statement. `command`, `builtin` and `exec` decorate the command after
them. Fish reads a keyword without its quotes and escapes, so `'if'` is
the keyword `if`. Some keywords also depend on the token after them.
Before `-h` or `--help`, or at the end of the text, `if`, `while`,
`begin`, `function` and `switch` run the builtin of that name, which
prints its help. `for`, `not` and `!` do that before any word that
starts with `-`. `command`, `builtin` and `exec` only decorate a word
that doesn't start with `-`, and an assignment such as `a=1` needs a
word after it. `!` gets the operator color, and the other keywords the
keyword color.

The name of a command is an identifier when it's a plain word, as in
the shell lexer, and so is a variable's name after its `$`. The names
in assignments, the variable of `for`, the name of a function, the
variable that `set` sets and the names after `function -a` are
identifiers too. So `x` gets the same color in `set x 1`, `for x in`,
`$x` and `$x[1]`. The `$` and the brackets of a slice get the
punctuation color, and in the slice, numbers get the number color and
`..` the operator color.

In single quotes, only `\\` and `\'` are escapes. In double quotes,
`\\`, `\"`, `\$` and a backslash before a line feed are, and variables
and `$(...)` keep their colors. Outside of quotes, every backslash
escapes the character after it, and escapes such as `\x41`, `\u00e9`
and `\cA` are read the way fish's `unescape_one` reads them.
`(...)` and `$(...)` hold commands, which are lexed like the rest of the
file. In double quotes, a `$(...)` ends the string for a while, and the
string goes on after its `)`. The braces of a brace expansion and the
commas between its items get the punctuation color, but fish only
expands braces with a `,` or a variable right inside them, so `{}` and
`{a}` are plain. Redirections such as `2>`, `>?`, `&>` and `>&2`, and
pipes such as `|`, `&|` and `2>|`, get the operator color, with the
number of a file descriptor in the number color. With the
`ampersand-nobg-in-token` feature, which fish turns on by default, a
`&` right before more of a word is part of the word, as in `a&b`.

Fish has some surprises that the lexer copies:

- A `)` that closes nothing, or a `)` or `}` that closes the wrong
  bracket, is an error. Fish drops the part of the word before it, so
  that part is plain. Inside an unclosed `(` or `[`, the word can go
  on for several lines before the error, and all of it is dropped.
- Inside braces and brackets, a word can have blanks in it. Fish skips
  a comment after one when it looks for the end of the word and for
  command substitutions. But the comment is still part of the word, so
  its quotes and variables expand. A `}` in it without its `{` makes
  fish's count of braces drop below zero, and the braces after it in
  the word don't expand.
- Fish removes line continuations before it expands variables. So
  `$`, a backslash and a line feed, and then `x` on the next line is
  the variable `x`. A continuation can also split a name, or come
  between a name and its slice.
- Fish reads a keyword without its line continuations too. So `i` and
  a backslash on one line, and `f` on the next, is the keyword `if`.
- After a line continuation, a comment line doesn't end the command.
  The words after it are still its arguments. When the parser looks at
  the token after a word, it skips those lines too.
- The tokenizer stops at a null character, so nothing after one gets a
  color.

Command substitutions can nest, and each level takes some stack, so
beyond 64 levels the lexer reads them as plain text.

### Scala

`scala.rs` follows the scanner of the Scala 3.10 compiler,
`Scanners.scala`, and the parts of its parser, `Parsers.scala`, that
decide where a soft keyword is a keyword. It reads Scala 2 code too,
as Scala 3 does. Files ending in `.scala` are Scala, and so are sbt
builds in `.sbt` files, Mill builds in `.mill` files, and worksheets
and scripts in `.sc` files, which older Mill builds use too.
SuperCollider's classes are in `.sc` files as well, but we read those
as Scala. Scripts whose `#!` line runs `scala`, `scala-cli` or `amm`
are Scala, and so are Markdown code blocks marked `scala`, `sbt`, `sc`
or `mill`. scala-cli and Ammonite leave out a `#!` line at the top, and it
gets the comment color.

Comments nest. A string between `"`s ends with its line, but a
backslash takes in the character after it, even a line break, as the
scanner does to report it. Escapes such as `\n`, `\s` and `\u00e9` get
the escape color. Octal escapes, which Scala 3 rejects, and other
backslashes are plain string. A string between `"""`s can go on over
several lines and has no escapes, and its closing quotes take in any
more quotes right after them, so `""""` ends with a quote in the
string.

A name right before a `"` is an interpolator, as in `s"..."` or
`sql"..."`, unless it's reserved, and it gets the color of a name. In
the string, `$x` and `${...}` hold code, which nests, so the braces
can hold strings of their own. The `$` and the braces get the
punctuation color, and `$$` and `$"`, which stand for `$` and `"`, get
the escape color. What escapes mean is up to the interpolator. Most of
them read escapes as `s` does, so escapes get the escape color, even
between `"""`s, but not after `raw`. On one line, a backslash keeps a
`"` after it from ending the string, as the scanner reads it. The
scanner reads a name before a single `'` as an interpolator too, which
the parser then rejects, and so do we.

A `'` starts a character literal, such as `'a'` or `'\n'`, unless a
name or an operator follows that the next character doesn't close. So
`'x` and `'+` quote a name in a macro, or were symbol literals in Scala
2, and `'{` and `'[` quote code and types. The `'` gets the keyword
color, and so does the `$` of a splice such as `${x}`. Three or more
`'`s start a dedented string, which an experimental language feature
adds. They're an error without it, so we always read them that way.

Numbers follow `getNumber`, with `0x` and `0b`, `_` between digits, a
suffix `L`, and a fraction, an exponent or a suffix `f` or `d`. Letters
after an integer start a name, so `1.toString` is a number, a `.` and
a name, and so is `1.` before a name, but `1.5` is one number.

Names start with a letter, `$` or `_`, and go on with letters, digits,
`$` and `_`. After a `_`, operator characters end a name, as in
`foo_+` and `x_=`. Operators are runs of symbols, including math and
other symbols such as `≤`, but a `/` that starts a comment ends one.
Names in backquotes are identifiers. Reserved words get the keyword
color, and `true`, `false` and `null` get the constant color. Reserved
symbols such as `=>`, `<-`, `<:` and `#`, and operators, get the
operator color. `:` gets the punctuation color, as brackets, `,`, `;`
and `.` do, and `_` gets the keyword color.

A `<` after white space, `{`, `(` or `>`, and before a letter, `_`,
`!` or `?`, starts an XML literal, as the scanner decides. The lexer
reads it as the compiler's `MarkupParsers` does: tags and their
attributes, text, comments, `<![CDATA[...]]>`, entities such as
`&amp;`, and Scala code in braces, which `{{` and `}}` don't start or
end. Tags get the colors that Markdown gives HTML, and text is plain.
Another element can follow the first after white space.

Scala 3's soft keywords are names to the scanner, and the parser
decides from the tokens around them whether they're keywords. So
`Words` looks at the tokens around each one, the way the parser does,
as far as it can without a parser. A soft keyword after a `.` names a
member, and one after `def`, `val` and the like names what they
define. Otherwise:

- `inline`, `opaque`, `open`, `transparent`, `infix`, `into`, `erased`
  and `tracked` are modifiers before a reserved modifier or a word that
  starts a definition, maybe after other soft modifiers, as in
  `transparent inline def`, unless a blank line comes between. They are
  at the start of a parameter too, as in `(inline x: Int)` or
  `(tracked val x: Int)`. `inline` is a keyword before an expression,
  as in `inline if` and `inline x match`, unless an operand comes
  before it on its line, as in `a inline b`, or it's in a pattern.
- `using` is a keyword right after the `(` of parameters or arguments,
  as in `(using ctx: Context)` and `f(using ctx)`, unless `)`, `,`, `:`
  or `=` follows it.
- `extension` is a keyword at the start of a statement, before `(` or
  `[`.
- `derives` is a keyword in the header of a class, trait, object or
  enum, between a parent and the type class it derives.
- `as` is a keyword where it renames something in an import or an
  export, as in `import a.{b as c}`, and where it names a context
  bound, in brackets or in a `type` definition, as in
  `[T: Ord as ord]`.
- `end` is a keyword in an end marker, as the scanner's `isEndMarker`
  decides: it starts a line, and a name or one of a few reserved words
  such as `if` or `val` follows it on the same line, which nothing
  follows.

The `@` of an annotation and its name, as in `@main` or `@a.b.C`, get
the attribute color. In a pattern, an `@` after a name binds the name
to a pattern, as in `case x @ Some(_)`, and gets the operator color,
unless it's in a type in the pattern, as in `case x: (T @unchecked)` or
`List[T @unchecked]`. A pattern starts after `case`, `val` and `var`,
and at each generator of a `for`. The pattern of a `case` ends at its
`=>` or `if`. The others end at `=` or `<-`, or with their line.

### Swift

`swift.rs` follows the lexer of swift-syntax 604.0.0, the parser that
the Swift 6.4 compiler uses, in `Sources/SwiftParser/Lexer`. Files
ending in `.swift` are Swift, such as `Package.swift`, and so are
scripts with a `#!` line that runs `swift`, and Markdown code blocks
marked `swift`.

The lexer works in two passes. The first one finds the tokens the way
swift-syntax's lexer does. That lexer has a stack of states for
strings and the interpolations in them, so `"a \(f("b")) c"` nests.
A string between single `"`s ends with its line, and so do the
interpolations in it. A raw string such as `#"a\n"#` only has escapes
and interpolations with as many `#`s after the backslash, as in
`\#n` and `\#(x)`. The lexer's check for those `#`s takes one more
than it needs if there is one, so in a string that starts with `#"`,
`\##(` starts an interpolation too, and the closing quote takes all the
`#`s after it. We do the same. In a multi-line string, a backslash at
the end of a line leaves out the line break, and gets the escape color.
Escapes such as `\n` and `\u{1F600}` get the escape color, and ones the
lexer rejects, such as `\q` or `\u{110000}`, are plain string. The
`\(` and `)` of an interpolation get the punctuation color, and the code
between them is lexed like the rest of the file.

A `/` can start a regex literal, and the lexer decides from the token
before it and from whether white space comes before and after it, as
it does for operators. `Lexer::operator_regex` follows
`tryScanOperatorAsRegexLiteral`. A `/` that touches the token before it
divides. One with white space on both sides divides after an operand,
such as a name or a `)`. After an operator or most keywords, it starts
a literal, even one that the lexer has to report. After `(`, `[`, `,`
or `:`, where it can be an operator passed as an argument, as in
`reduce(0, /)`, and wherever the `/` touches the token after it, it
only starts a literal that is valid enough: one without a `)` that
closes no group, a space at its start, or a space right before its
closing `/`. A `/` ends a literal even in a character class such as
`[/]`, as it does in swift-syntax. An extended literal such as `#/a/#` can go on for several
lines. Regex literals get the string color, and a backslash and the
character after it get the escape color.

Operators are any run of operator characters, which include symbols
such as `≥` and `→`. A `.` can only go on with an operator that starts
with one, as in `..<`, and a `//` or `/*` after the first character
starts a comment. A `!` or `?` that touches the token before it is a
postfix operator on its own, so `a!=b` is `a!`, `=` and `b`, as it is
to Swift. Operators get the operator color, and `.` on its own gets the
punctuation color. In a key path such as `\.a!.b`, the parser reads
each `.` of `.!` and `.?` on its own, so those get the punctuation
color too. Numbers take any letters and digits after them, as the
lexer does to report them, so `1abc` is one number, but `1.5x` is a
number and a name. In `x.0.1`, `0` and `1` are numbers on their own.

The second pass, `Words`, decides what each word means. Swift reserves
only a few words, such as `func`, `let` and `self`, which the lexer
always reads as keywords. Most of its keywords are contextual: `get`,
`some`, `override`, `async` and many others are keywords only where the
parser reads them as such, and names elsewhere. So `Words` looks at
the tokens around each word, following the parser's rules as far as it
can without a parser:

- Modifiers such as `override`, `final`, `lazy` and `nonisolated` are
  keywords where a declaration starts, before other modifiers and a
  word that starts a declaration, such as `func` or `var`, as in
  `atStartOfDeclaration`. So in `let lazy = 1` or `open(url)`, they're
  names. A declaration starts at the start of a line or after `{`,
  `}`, `;`, attributes and modifiers, unless the line before ends with
  something that goes on, such as an infix operator or a `,`.
- The braces after a `var` or `let` with a type, or after a
  `subscript`, can hold accessors such as `get`, `set`, `willSet` and
  `didSet`. The parser reads them as accessors as long as each one
  starts with the name of one, after attributes and modifiers such as
  `mutating`. Otherwise the braces hold a getter's body. After an
  initial value, as in `var x = 0 { didSet { } }`, only observers can
  follow, and other braces are a trailing closure.
- `some`, `any`, `each` and specifiers such as `borrowing` and
  `sending` are keywords before a type, where one comes, as after `:`,
  `->`, `as` or `(`. So `case some(Wrapped)` and `f(sending x: Int)`
  have names. `Type` and `Protocol` after a `.` make metatypes in a
  type, as in `x: T.Type`, but in an expression such as `T.Type.self`
  they're names of members.
- `await` is a keyword where an expression can start. `copy`,
  `consume`, `unsafe`, `each`, `yield` and `discard` are keywords before
  an expression on the same line, which `prefixes` checks the way
  `atContextualKeywordPrefixedSyntax` does. `async` is a keyword after
  the `)` of parameters, or before `in`, `throws` or `->`.
- `weak` and `unowned` are keywords in a closure's capture list, as in
  `[weak self]`.
- The words of an availability list, such as `deprecated` and
  `message`, are keywords in `@available` and `#available`, and the
  periods in a version such as `macOS 10.15` get the punctuation color,
  because the parser reads the version as numbers. A few other
  attributes, such as `@_documentation(visibility:)`, have keywords of
  their own, and so do `precedencegroup` declarations.

Reserved words can name things too. After a `.`, a reserved word is the
name of a member, as in `.default`, except for `init`, `self` and
`Self`. An argument label, as in `f(for: x)` or `d[k, default: 0]`, the
label of a trailing closure, as in `} catch: {`, and the name of a
parameter, as in `func f(_ in: Int)`, are names. But the labels of a
compound name, as in `f(for:)`, stay keywords. `true`, `false` and
`nil` get the constant color, and `_` the keyword color.

An attribute gets the attribute color from its `@` to the end of its
name, as in `@objc` or `@Foo.Bar`. A `#` and the name after it get the
keyword color, both for directives such as `#if` and for macros such as
`#selector` and `#Preview`. Nobody can define a directive, and macros
in Swift stand out the way builtins do in Zig. Every other name is an
identifier, including names in backquotes such as `` `class` ``, and
`$0`.

swift-syntax only reads some contextual words with experimental
features turned on, such as `then` and the accessors `read` and
`modify`. We read them as names, as swift-syntax does without those
features.

`Words` keeps the bracket that each token is inside of, and for each
`{`, the declaration before it. Those are found in one pass, so that
long literals don't make the lexer slow.

### Verilog and SystemVerilog

`verilog.rs` follows the lexer of slang, a SystemVerilog compiler, in
`source/parsing/Lexer.cpp`. Files ending in `.sv` and `.svh` are
SystemVerilog, and files ending in `.vh` are Verilog. Coq and Rocq
files end in `.v` too, so a `.v` file is Verilog only when either side
of the diff looks like Verilog: a line starts with `endmodule`,
`endfunction` or the like, or with a directive such as
`` `timescale ``. Markdown code blocks marked `verilog`,
`systemverilog`, `sv`, `svh` or `vh` get colors too.

Verilog and SystemVerilog only differ in their keywords. Verilog gets
those of IEEE 1364-2005, and SystemVerilog those of IEEE 1800-2023, as
Vivado, Quartus and the commercial simulators do when they go by a
file's extension. So `logic`, `bit` and `int` are names in a `.v`
file. `` `begin_keywords "1364-2001" `` chooses the keywords of another
version until its `` `end_keywords ``, and the lexer follows that. The
version is the token after the directive, even on a later line.

slang's preprocessor and parser read some tokens differently than the
lexer does, and so do we:

- The digits of a number with a base, such as `8'hFF`, are tokens of
  their own. Spaces, comments and line breaks can come between the
  size `8`, the base `'h` and the digits. The lexer reads the digits
  `FF` as a name, and `1f` as the number `1` and the name `f`. The
  parser takes the digits from the tokens after the base that could
  be digits and touch each other, so they all get the number color.
  A keyword can't be digits. In `'h 3e+2`, the lexer reads a real
  number, and the parser takes `3e` as the digits and lexes `+2`
  again, so the `+` gets the operator color.
- A string or `<...>` after `` `include `` on the same line is the
  name of a file. It gets the string color, and its backslashes are
  part of the path rather than escapes.
- Attributes, such as `(* full_case, keep = 1 *)`, are made of
  ordinary tokens. Their `(*`, their `*)` and the names they set get
  the attribute color, and their values get their usual colors. A `(`
  and a `*` start an attribute unless a `)` comes next, as in `@(*)`,
  where the statement waits for a change in anything it reads. A `;`
  ends an attribute that has no `*)`.
- In the body of a macro, `` `"...`" `` is a string, which can hold
  the macro's arguments. It gets the string color, apart from escaped
  quotes, `` `\`" ``, and comments, which the lexer still finds there.
  It ends with its closing quote or with the body, which ends with its
  line unless a backslash carries it on to the next one. A string that
  starts with `` `""" `` only ends with `` `""" ``.
- Outside the body of a macro, the preprocessor drops the quotes of
  macro strings and `` `` ``, along with continuations. The parser
  looks past them as it does past spaces. So we do too when we look
  for the digits of a number, the file name of an `` `include ``, the
  version of a `` `begin_keywords `` and the names in an attribute.

Directives such as `` `define `` and `` `ifdef `` get the keyword
color. The use of a macro, such as `` `WIDTH ``, has a backquote with
the operator color and a name, which is an identifier, so it gets the
color of the name in its `` `define ``. The code in each branch of an
`` `ifdef `` gets colors, since we can't know which macros are defined.

Strings get the string color, and escapes such as `\n`, `\101` and
`\x41` get the escape color. A backslash before any other character is
plain string. A string ends with its line, unless a backslash escapes
the line break. A string that starts with three quotes, which
1800-2023 added, ends with three and can go on over several lines.

Integers, reals, times such as `10ns`, `1step` and unbased literals
such as `'1` get the number color. Underscores can go anywhere after
the first digit. Without a period, an `e` with no digits after it isn't
an exponent, so `1e` is a number and a name, as a hexadecimal number
needs. A unit needn't end a word, so `1sx` is the time `1s` and the
name `x`.

System tasks and functions such as `$display` and `$clog2` get the
keyword color, like Zig's builtins. Simulators let users add their
own, but they look like part of the language. `$` alone, as in
`q[$]`, and `null` get the constant color. An escaped identifier such
as `\bus[0]` takes in everything up to the next space. Brackets,
`'{`, `,`, `;`, `:`, `::` and `.` get the punctuation color. Other
symbols, such as `<=`, `|->`, `##` and the `'` of a cast, get the
operator color. `:/` is one token unless a comment starts at its `/`.

### VHDL

`vhdl.rs` follows the scanner of GHDL, a VHDL compiler, in
`src/vhdl/vhdl-scanner.adb`, as it reads VHDL-2019. Files ending in
`.vhd` and `.vhdl` are VHDL, and so are the `.vho` netlists and `.vht`
testbench templates that Quartus writes. Markdown code blocks marked
`vhdl` or `vhd` get colors too.

Keywords are those of VHDL-2019, which added `private` and `view`, and
case doesn't matter, so `ENTITY` and `Entity` are keywords too. Words
such as `and` and `mod` are operators, but they get the keyword color
as the keywords they are. `null` gets the constant color, as in
Verilog. `true`, `false` and the names of types such as `std_logic` are
names that a package declares, so they're identifiers. VHDL-2008 made
PSL's directives and declarations, such as `assert`, `property` and
`vunit`, keywords. Its other words, such as `always` and `next`, are
only keywords in those, and GHDL's parser tells its scanner when it's
in one. We don't follow the parser, so they're names.

VHDL's text is Latin-1. We read each character of a file as Latin-1
where it fits, so `é` is a letter that can be in a name, and a no-break
space is a space. A character past Latin-1, such as `中` or a curly
quote, is a symbol that has no meaning outside strings and comments,
as `×` is.

Comments start with `--` and end with their line, or at a vertical
tab, a form feed or an EOT character, which GHDL takes as ends of
lines too. Comments between `/*` and `*/`, which VHDL-2008 added, don't
nest.

A string ends with its closing quote, and two quotes in a row stand
for one, which gets the escape color. One without its closing quote
ends with its line, or at a tab. Before VHDL-2008, strings and bit
strings could use `%` rather than quotes. GHDL still reads them, and
so do we. A `%` whose string doesn't end on its line is an operator,
since GHDL reads it as `rem`. Character literals such as `'a'` get the
string color too.

Bit strings, such as `x"FF"`, `B"1010_1010"` and VHDL-2008's
`12UX"F"` and `D"255"`, get the number color, as Verilog's `8'hFF`
does. Their base can be `B`, `O`, `X`, `D`, or `U` or `S` before one of
the first three, and a width such as `12` can come before it, as a
number of its own. Since VHDL-2008, any graphic character can be in
one, so a bit string ends with its closing quote, or at a `"` or `%`
for other bases than `D`, or before a control character.

Numbers are integers such as `1_000`, reals such as `1.5e-3`, and
based literals such as `16#FF#` or `2#1.1#e4`, whose `#` can be `:`
when a digit follows it. As GHDL does, we read on through mistakes,
such as an exponent without digits or a digit beyond the base. A
period needs a digit after it, so `1.e5` is the real `1.` and the name
`e5`. Units are names, so `10ns` is a number and a name.

A `'` is a tick after a name or a character literal, as in
`x'length`, and otherwise starts a character literal when the
character after the next one is a `'`. So `t'('a')` holds a tick and
the character literal `'a'`. A tick that a name or a keyword follows
names an attribute, as in `clk'event` or `x'range`, and it and the
name get the attribute color, even with a comment between them. Other
ticks, as in the qualified expression `t'(x)`, get the operator color.

An extended identifier such as `\a b\` is an identifier, and a doubled
backslash in one stands for one. One without its closing backslash
ends before a tab, a line break or a control character.

GHDL only knows the tool directive `` `protect ``, and skips the rest
of the line after a `` ` ``. The name of a directive, such as
`` `if `` in VHDL-2019's conditional analysis, gets the keyword color.
The rest of its line gets the colors of its tokens, but nothing in it,
such as a `/*` comment, goes on past the line, and it doesn't change
how a tick reads. GHDL also skips a line that starts with a Git
conflict marker such as `<<<<<<<`, which gets no color.

Brackets, `,`, `;`, `:` and `.` get the punctuation color. Other
symbols, such as `<=`, `=>`, `?=` and `<<`, get the operator color.
GHDL reads `..`, `!`, `!=`, `==` and `~` as the operators they look
like, though they aren't VHDL, and so do we. Characters that aren't
VHDL, such as `#` and `$`, get no color.

### Makefiles

`makefile.rs` follows GNU make 4.4.1. `eval` in `read.c` reads a
makefile one logical line at a time and decides what each one is: a
line of a recipe, a variable assignment, a directive such as `include`
or `ifeq`, or a rule. The lexer goes over the lines the same way, with
the state that `eval` keeps for that, and with ports of the functions
it calls, such as `readline`, `collapse_continuations`,
`find_map_unquote`, `parse_variable_definition` and `get_next_mword`.
`variable_expand_string` in `expand.c` and `handle_function` in
`function.c` find where references and calls end, and the lexer
follows them. Files named `Makefile`, `makefile`, `GNUmakefile` and
`Kbuild`, and files ending in `.mk`, `.mak` or `.make`, are Makefiles.
So are fragments such as `Makefile.common` and Automake's
`Makefile.am`, unless their extension names another language, as in
cargo-make's `Makefile.toml`, and scripts whose `#!` line runs make.
Markdown code blocks marked `make`, `makefile` or `mk` get colors too.

A line that ends with an odd number of backslashes goes on to the
next, even a comment. Make takes a carriage return before a line feed
out, so CRLF files read as the same lines. Outside of recipes, make
replaces each line continuation and the blanks around it with one
space, and it keeps half of the backslashes before the line break. The
ones it takes out get the escape color.

What a line is depends on what comes first:

- A line that starts with the recipe prefix, which is a tab unless
  `.RECIPEPREFIX` sets another, is a line of a recipe when a rule came
  before it. Blank lines, comment lines and conditionals don't end a
  rule's recipe, but other lines do. So a tab before a conditional or
  an assignment in a recipe makes it part of the recipe.
- Otherwise make cuts the line at the first `#` that no backslash
  quotes and that isn't in a reference. The rest is a comment.
- A variable assignment comes next, so a variable can be named
  `ifeq` or `export`. The operators are `=`, `:=`, `::=`, `:::=`,
  `+=`, `?=` and `!=`, and the name can't have a space in it.
  `export`, `unexport`, `override` and `private` can come before it,
  and `define` and `undefine`.
- Then conditionals, `export` and `unexport` on their own, `vpath`,
  `include`, `-include`, `sinclude`, `load` and `-load`. A directive's
  word must have a space or the end of the line after it, so
  `ifeq(a,b)` is not a conditional.
- Anything else is a rule. Its targets end at the first colon outside
  of references that no backslash quotes, and `::`, `&:` and `&::` are
  the other separators. After the colon, a variable assignment makes
  it a target-specific variable, whose value goes on past a `;`, even
  with a `#` after it. Otherwise the prerequisites follow, where a `|`
  starts the order-only ones and a second colon makes a static pattern
  rule. A `;` starts the recipe, and the `#` after it is the shell's.

Directives, the modifiers before an assignment, `define` and `endef`,
conditionals, and the special targets such as `.PHONY` and `.ONESHELL`
get the keyword color, and so does `.WAIT` among prerequisites. The
operators of assignments and the colons and `|` of rules get the
operator color. The names of variables are identifiers, where they're
assigned and where they're used, and so are targets and prerequisites
without references in them, so a target has the same color as the
prerequisites that name it. The parentheses and commas of `ifeq (a,b)`
get the punctuation color, and the strings of `ifeq "a" "b"` the
string color.

Make expands the references in some lines before it knows what they
are, such as the targets of a rule, and their values can change what a
line means. We can't know the values, so we read each reference as a
plain word. We also read every branch of a conditional, where make
skips the branches it doesn't take.

A reference such as `$(a)`, `${a}` or `$a` gets the punctuation color
for its `$(`, `$` and `)`, and the name is an identifier. `$$` gets
the escape color. A substitution reference such as `$(a:.c=.o)` gets
the operator color for its `:` and `=`. A call such as
`$(patsubst %.c,%.o,$(a))` gets the keyword color for the function's
name, which needs a space after it, and the commas between its
arguments get the punctuation color. After the most arguments a
function takes, the rest is one argument, commas and all. The names in
the arguments of `foreach`, `let`, `call`, `value`, `origin` and
`flavor` are identifiers. Make has a few surprises here that the lexer
copies:

- Without a `$` before it, the first `)` ends a reference, even after
  another `(`. So `$(a(b))` names the variable `a(b`, and the second
  `)` is text.
- When a reference's parentheses don't match, make doesn't expand its
  name, and the reference takes the rest of the text. So in
  `$(a $(b) c`, `$(b)` is not a reference.
- A call counts only the kind of parenthesis it uses, so in
  `${if a,{b,c},d}` the comma between the braces splits arguments.
- `find_map_unquote` takes the backslash out of `\;` in a rule's
  line, and make later looks for a `;` in the expanded words. So a
  `\;` among the prerequisites starts the recipe after all, and one
  among the targets ends the line.

The body of a `define` is a value, and we only color the references in
it. A reference there can go on to the next line. Make counts the
`define` lines in the body that start with the word, and the `endef`
that ends it can have a comment after it.

Recipes are shell commands, and so are the values of `!=` assignments
and the argument of `$(shell ...)`. Make expands them before it runs
them, so we give the shell lexer a copy of each in which `$$` is `$`
and each reference is a word, and we put the colors of the references
back in. A `$$` there gets the shell's colors, as in `$$HOME`. The
flags `@`, `-` and `+` at the start of a line of a recipe get the
operator color. A line continuation in a recipe is the shell's, and
make takes the recipe prefix out after it. Make runs each line of a
recipe in a shell of its own, so we lex each line on its own. With
`.ONESHELL`, make runs the whole recipe in one shell, and we lex it as
one script, without the flags at the start of each line. Inside a
reference in a recipe, make joins the lines at a line continuation
before it expands the line, and so do we.

The shell that runs recipes is the one that `SHELL` names. When the
makefile sets `SHELL` to a program in another language that tergi
knows, such as `python3`, its recipes are lexed in that language. When
every `SHELL` names a program that tergi doesn't know, such as
`cmd.exe`, recipes only get the colors of their references.

### XML

`xml.rs` follows the grammar of XML 1.0 (Fifth Edition). Files ending
in `.xml` are XML, and so are the many formats built on it, such as
schemas in `.xsd` and `.rng` files, XSLT in `.xsl` and `.xslt` files,
SVG, XHTML in `.xhtml` files, RSS and Atom feeds, WSDL, Apple's
property lists, storyboards and xibs, XAML, MSBuild's projects, props
and targets, NuGet's specs, .NET's `.resx` resources, XLIFF, KML, GPX,
XUL, the `.ui` files of Qt Designer and GtkBuilder, Glade's files,
IntelliJ's modules and Maven's `.pom` files. `Language::for_path` lists
the rest. .NET's `App.config`, `Web.config`, `packages.config` and
`NuGet.config` are XML too, and so are templates such as
`phpunit.xml.dist`. A DTD in a `.dtd` file is read as the external
subset of a document, and so are the sets of entities that DTDs such as
DocBook's and XHTML's read from `.ent` files. Markdown code blocks
marked `dtd` are DTDs, and blocks marked with one of the extensions of
XML, such as `xml` or `svg`, are XML.

Tags get the colors that Markdown gives raw HTML, and that Scala gives
its XML literals. `<`, `</`, `>`, `/>` and `=` get the punctuation
color, the name of an element the keyword color, and the names of its
attributes the attribute color, `xmlns` and `xmlns:p` among them.
Namespaces change none of that, since a qualified name such as
`xsl:template` is one name, prefix and all. A value gets the string
color, quotes included, and the character and entity references in it,
such as `&#x41;` and `&amp;`, get the escape color, as they do in text.
Text is plain, and so is a `&` that doesn't start a whole reference.
Comments get the comment color, and CDATA sections the string color,
from `<![CDATA[` to `]]>`. Names follow the fifth edition's
`NameStartChar` and `NameChar`, which take most characters past ASCII,
even outside the BMP. The names of earlier editions are a subset of
those.

The `<?` and `?>` of a processing instruction get the punctuation color
and its target the keyword color. What comes between them is up to the
program that reads them, so it's plain, even where it looks like
attributes, as in `<?xml-stylesheet href="a.xsl"?>`. The XML
declaration and the text declaration at the top of an external entity,
`<?xml ...?>`, have a grammar of their own, and their pseudo-attributes,
such as `version="1.0"`, get the colors of attributes.

A DTD, in a DOCTYPE's internal subset or in a file of its own, is all
markup, so coloring its names as keywords, as in tags, would color
most of it the same. Instead, its keywords, such as `DOCTYPE`,
`ELEMENT`, `SYSTEM`, `CDATA`, `NDATA`, `#PCDATA` and `#REQUIRED`, get
the keyword color, and the names that a declaration declares or refers
to are identifiers. These are the names of the root element, elements,
attributes, entities and notations, and the values of an enumerated
type. So an element's name has the same color in each declaration that
uses it. The lexer follows the grammar of each declaration to tell a
keyword from a name, since an attribute can be called `ID` or `CDATA`
too. `<!`, `>`, brackets, parentheses, `|`, `,` and the `%` of a
parameter entity's declaration get the punctuation color, and `?`, `*`
and `+` in a content model the operator color. Literals get the string
color. In an entity's value, character, entity and parameter-entity
references get the escape color, and in an attribute's default,
character and entity references do. A system or public identifier is a
URI or a name, so a `&` or `%` in one is plain. A parameter-entity
reference such as `%draft;`, between declarations or in one, gets the
escape color too. A conditional section's `<![`, `[` and `]]>` get the
punctuation color and its `INCLUDE` or `IGNORE` the keyword color, and
an ignored section's contents, which nest, get the comment color.

The lexer doesn't expand parameter entities. In a declaration, it
guesses what a reference stands for. One where the declaration names
what it declares, as in XHTML's `<!ELEMENT %br.qname; EMPTY>`, stands
for that name. One where an attribute's name or type goes, followed by
a type, as in `<!ATTLIST a %name; CDATA #IMPLIED>`, stands for the
attribute's name. Anywhere else, the lexer reads on as if the reference
weren't there, which fits the many entities that hold whole
attributes, such as DocBook's `%common.attrib;`, or a type, as in
`href %URI; #IMPLIED`. Which conditional sections are ignored matters
more, because an ignored one is colored as a comment. So for a section
such as `<![%draft;[`, the lexer looks up the value of `draft` among
the parameter entities that the text declares before it. The first
declaration of an entity counts, as in XML, and references in the value
are replaced by the values they name. A section whose entity we can't
find, such as one that another file declares, is most likely
included.

Diffs often show files that aren't well-formed, so the lexer keeps a
mistake from changing the colors of much more than the markup it's in.
A value can't hold a `<`, so a value ends before one, even without its
closing quote, and so does its tag. A declaration ends at a `<` that
isn't in a literal. Then the `<` starts new markup, and a missing quote
or `>` doesn't swap the colors of names and values in the tags after
it. A tag can't be in a DTD, so one ends an internal subset that hasn't
ended, and a `.ent` file that holds content reads as content from its
first tag. Comments, CDATA sections, processing instructions and
literals in declarations without their ends go on to the end of the
text.

### HTML

`html.rs` follows the tokenizer of the WHATWG HTML Living Standard,
section 13.2.5, with a state for each of the standard's. Files ending
in `.html` and `.htm` are HTML, and so are `.shtml` files, whose
server-side includes are in HTML comments. Markdown code blocks marked
`html` or `htm` get colors too.

The `<`, `</`, `>` and `/>` of a tag and the `=` of an attribute get
the punctuation color. Tag names get the keyword color, attribute
names the attribute color, and values the string color, along with
their quotes. Character references, in text and in values, get the
escape color. Comments, and the bogus comments that the tokenizer makes
of `<!x>`, `</ x>` and the like, get the comment color, and so does
`</>`, which the tokenizer drops. In a DOCTYPE, `<!` gets the
punctuation color, `DOCTYPE`, the name and the keywords `PUBLIC` and
`SYSTEM` get the keyword color, and the quoted identifiers the string
color. What the bogus DOCTYPE state skips, after something it doesn't
expect, is plain. Text is plain.

The lexer reads tags as the tokenizer does, so a tag name takes
everything up to white space, `/` or `>`, as in `<a<b>`, and an
attribute name can start with `=` and hold quotes and `<`. A `/`
that doesn't come right before the `>` is nothing, and plain. A comment
ends where the comment states end it, so `<!-->` and `<!--->` are
whole comments, and so is `<!-- a --!>`. A tag, comment or DOCTYPE
that the text ends gets its colors up to the end, although the
tokenizer drops a tag there.

A character reference takes the longest name in the standard's table
of 2,231, as the named character reference state does, so `&notit;`
is `&not` and the text `it;`. The old names without a `;`, such as
`&amp`, match too, except in an attribute value when a letter, a digit
or `=` follows, as in `?a=1&amp=2`. Numeric references such as `&#65;`
and `&#x41` need a digit. An `&` that starts no reference is text.

The standard now reads `<?` as the start of a processing
instruction, whose `<?` and `?>` get the punctuation color and whose
target gets the keyword color. It ends at the first `>`, as the bogus
comment did that the tokenizer read there before. A target that is
`xml` or `xml-stylesheet`, or that has a character other than a
letter, a digit, `-` or `_` in it, still makes a bogus comment, so
`<?xml version="1.0"?>` is a comment.

The tree builder decides when the tokenizer switches to its other
states: a `title` or `textarea` start tag starts RCDATA, which has
character references but no tags, and `style`, `xmp`, `iframe`,
`noembed`, `noframes` and `noscript` start RAWTEXT, which has neither.
`noscript` holds raw text because scripting is on, as it is in
browsers. `script` starts script data, where `<!--` and `<script`
can hide a `</script>`, and `plaintext` makes the rest of the file
text. Only an appropriate end tag, with the element's name, ends the
text. None of these switches happen in foreign content, so in
`<svg><style>`, the style element holds tags. The tree builder can
also drop the start tag, as it drops every tag but `noframes` in a
frameset, and then the tokenizer doesn't switch either. A
`<![CDATA[` starts a CDATA section, which gets the string color, only
where the current node isn't an HTML element, and a bogus comment
anywhere else.

To know all that, `Tree` follows the tree builder of section 13.2.6.
It keeps the stack of open elements with the namespace of each, the
list of active formatting elements with its markers, the insertion
modes, the stack of template insertion modes, the frameset-ok flag and
the head and form element pointers, and it runs the rules of each
insertion mode as far as they push and pop elements, including the
adoption agency algorithm and the reconstruction of active formatting
elements. It builds no tree. Foreign content starts with `svg` and
`math`, and ends with the end tags that close it, the start tags that
break out of it, such as `p` and `div`, and the end tags of the HTML
elements around it. Start tags at an integration point, such as SVG's
`foreignObject`, `desc` and `title`, MathML's `mi` and `mtext`, and
`annotation-xml` with an `encoding` of `text/html`, are read as HTML.
A `select` no longer has insertion modes of its own in the standard,
so the tags in it are read as they are anywhere else. The
tree builder reads every document in no-quirks mode, which only
changes whether a `table` start tag closes a `p`.

The contents of a `script` element are lexed on their own, like the
recipes of a Makefile, in the language its type says, as the standard
decides what kind of script it is. Without a `type` or `language`
attribute, or with an empty one, with a JavaScript MIME type such as
`text/javascript`, which can't have parameters, or with `module`, it
is JavaScript. Import maps, speculation rules and data blocks with a
JSON type, such as `application/ld+json`, are JSON. Other data blocks,
such as `text/template`, get no colors. A script in SVG is markup,
read in the data state, and its text is plain.

The value of an event handler attribute, whose name is `on` and
lowercase letters, as in `onclick`, is lexed as JavaScript, and its
quotes keep the string color. A value with a character reference in it
isn't what the script sees, so it's colored as any other value. The
tokenizer drops the second attribute with the same name, so only the
first `onclick` of a tag is a handler.

### TeX and LaTeX

`tex.rs` reads a file the way TeX does, following the tokenizer of
LuaTeX 1.18, `get_next` in `textoken.c`. Files ending in `.tex`,
`.ltx`, `.latex` or docstrip's `.ins` are LaTeX documents, and plain
TeX reads the same way. Files ending in `.sty`, `.cls`, `.clo` or
`.fd` are LaTeX's packages, classes, class options and font
definitions, which LaTeX reads with `@` as a letter. Markdown code
blocks marked `latex` or `tex` get colors too.

TeX reads a line at a time. A line ends at a line feed, a carriage
return or both, as in web2c's `input_line`. TeX takes the spaces off
its end, but not tabs, and puts the end-of-line character in their
place, which is a carriage return unless `\endlinechar` says
otherwise. Then it turns the characters into tokens by their
categories, which `\catcode` sets:

- A `\` starts a control sequence. A control word, a run of letters
  such as `\section`, gets the keyword color. A control symbol, one
  other character such as `\%` or `\\`, gets the escape color, and so
  does an active character, such as `~`. A `\` at the end of a line is
  a control symbol for the end-of-line character.
- `{` and `}` get the punctuation color, and `$`, `&`, `^` and `_` the
  operator color. `#` gets the lifetime color, with the digit or `#`
  after it, as in `#1` and `##`.
- `%` starts a comment, which runs to the end of the line. An
  end-of-line character in the middle of a line ends it there, and TeX
  skips the rest, which gets the comment color too.
- `^^` and a character or two hex digits stand for another character,
  as in `^^M` and `^^5c`, and `^^^^` and `^^^^^^` take four and six.
  The character has its own category, so `^^5cfoo` is a control word
  and `^^25` starts a comment. Otherwise a character written this way
  gets the escape color. In a control sequence's name, TeX replaces
  the sequence with its character and reads the name again, so
  `\caf^^^^00e9` is one word. A `^^` at the end of a line takes the
  end-of-line character and makes an `M`.
- Letters, other characters and spaces get no color. Spaces and ends
  of lines after a control word, at the start of a line and after
  another space are skipped, and an empty line is a `\par`.

The categories are LuaLaTeX's. Most control characters are invalid,
the form feed and the soft hyphen are active, and the byte order mark
is ignored. LuaLaTeX and XeLaTeX make Unicode's letters and marks
letters, and `char::is_alphabetic` is close to that.

The categories change as TeX reads, and the rest of a file reads
differently after they do. The lexer can't run TeX's macros, but
documents and packages mostly change the categories in a few ways that
it follows:

- An assignment to `\catcode`, as in ``\catcode`\@=11`` or
  `\catcode 37=12`. The number can be a character, as in `` `\@ ``,
  decimal, octal after `'`, hex after `"`, or one of LaTeX's
  constants, such as `\active` and `\@ne`. TeX reads the tokens of a
  number up to the first one that isn't a digit, before it makes the
  assignment, so the `%` in ``\catcode`\%=12%`` is still a comment.
  Where the number comes from a macro or a register, we can't know it,
  and nothing changes. `\endlinechar` and `\@makeother` are followed
  the same way.
- `\makeatletter` and `\makeatother`, and expl3's `\ExplSyntaxOn` and
  `\ExplSyntaxOff`. expl3's syntax ignores spaces, tabs and the ends
  of lines, makes `_` and `:` letters and makes `~` a space.
  `\ProvidesExplPackage`, `\ProvidesExplClass` and `\ProvidesExplFile`
  turn it on after their four arguments.
- The end of a group undoes the changes made in it, unless they were
  `\global`. A group is a pair of braces, `\bgroup` and `\egroup`,
  `\begingroup` and `\endgroup`, or an environment's `\begin` and
  `\end`. expl3's syntax is local too.

A definition is in braces, but the assignments in it only happen when
the macro runs, and the lexer can't tell a definition from a group.
Most of what an assignment in a definition does stops at its `}`, so
that is mostly harmless. But one that makes a brace or an escape
something else, as in ``\def\x{\catcode`\{=12 }``, changes what the
`}` is and the rest of the file with it. So inside braces, assignments
that make a character an escape or a brace, or stop it from being one,
change nothing. A control sequence that `\def`, `\let`,
`\newcommand`, expl3's `\cs_new:Npn` and the like name isn't run
either, so `\def\verb` doesn't start verbatim text.

TeX skips the text after an `\iffalse` up to its `\fi` or `\else`,
reading it without running it. An `\iffalse` that starts a line, as in
a block of text that is commented out, makes the lexer do the same: it
colors the text as usual, but doesn't follow the commands in it, and
braces there don't make groups. Like TeX, it counts the conditionals in
between, so that a `\fi` ends the right one. Those are TeX's own, such
as `\ifx` and `\ifnum`, and LaTeX's internal ones from `\newif`, which
have an `@` in their names, but not other names that start with `if`,
which can be macros, such as `\ifthenelse`. An `\iffalse` elsewhere on
a line is mostly in a definition, or a trick with braces such as
`\iffalse{\fi`, so the lexer doesn't skip anything after it. Nor can it
tell which other conditionals are false.

LaTeX reads some text verbatim, where every character is an other
character, so it can hold `\`, `%` and braces. That text gets the
string color, and so do its delimiters. Each command and environment
decides where the text starts and ends, and the lexer follows them:

- `\verb` takes the first character after it, after any spaces, as its
  delimiter, unless it's a `*`, which makes `\verb*`. The text ends at
  the next one or at the end of the line. A `\verb` at the end of a
  line takes the end of the line as its delimiter, and the whole next
  line as its text.
- The kernel's `verbatim` and `verbatim*` start right after the
  `\begin{...}`, and end at the first `\end{verbatim}`, in the middle of
  a line too. The rest of that line is read as usual.
- listings reads the options of `lstlisting` in brackets only on the
  line of the `\begin`, and drops the rest of that line. The body ends
  at the first `\end{lstlisting}` from the next line on. Looking for
  the `[` of the options, LaTeX reads the token after `\begin{...}`
  with the usual categories, but the end of the line active. listings
  reads one more token that way after the options, and it reads them
  and the options with `@` as a letter. Those tokens keep their colors,
  though listings drops them. A comment there takes the
  end of the line, so the token comes from the next line, and listings
  drops the rest of that line too.
- fancyvrb's `Verbatim`, `BVerbatim` and `LVerbatim` read their options
  the same way, but for the token after them. The body ends at a line
  whose first `\end{` ends the environment, and the text before and
  after it on that line is dropped. minted's `minted` reads its
  options and language as usual, and its body the same way.
- The comment package drops the rest of the line of
  `\begin{comment}`, and the body ends at a line that holds
  `\end{comment}` and nothing else. The body gets the comment color.
- `filecontents` and `filecontents*` read their options and the file's
  name as usual, and drop the rest of the line. The body ends at the
  first `\end{filecontents}` in a line, and the rest of that line is
  dropped.
- hyperref reads the URL of `\url`, `\nolinkurl` and `\href` with `%`,
  `#`, `_` and the end of the line active, and `&` and `:` other
  characters, so that a URL can hold them. Braces still nest, and `\`
  still starts a control sequence. The URL gets the attribute color,
  as a link's destination does in Markdown. The text of `\href` is
  read as usual.
- `\lstinline`, `\mintinline` and `\mint` take their code between two
  of the same character or in braces, and it ends at the end of the
  line.
- shortvrb's and fancyvrb's `\MakeShortVerb{\|}` and `\DefineShortVerb`
  make a character active and start `\verb` with it, so that `|...|`
  is verbatim text, until `\DeleteShortVerb` and
  `\UndefineShortVerb` give the character its category back.

Dropped text gets the comment color. The code of `lstlisting` and
`\lstinline` with a `language` option that tergi knows, such as
`language=Python`, and of `minted`, `\mintinline` and `\mint` in a
language that tergi knows, is lexed in that language. Its delimiters
then get the punctuation color.

Names of environments in `\begin{...}` and `\end{...}` are
identifiers, so an environment's `\begin` and `\end` have the same
color.

### Rainbow identifiers

With `rainbow_identifiers` on, which is the default, each `Identifier`
token gets a color
picked from its name, so every use of a name has the same color and
different names usually don't. Drawing hashes the token's text and
uses the hash to pick one of the colors in `Theme::identifiers`.
The lexers only mark identifiers that get no other color, so keywords,
and words such as `AND` in a CMake `if`, keep their usual colors.

The C, C++, CMake, Groovy, Java, JavaScript, HipHop.js, TypeScript, Kotlin, Python, Rust, Scala, Swift, shell, fish, Zig, LLVM IR,
Lua, Verilog, SystemVerilog, VHDL, Racket, Scribble, Rhombus and Emacs Lisp lexers mark identifiers. The XML lexer
marks the names in the declarations of DTDs, but not in tags. The Dockerfile
lexer marks variables, the names that `ARG`, `ENV` and `LABEL` set,
and images and stages. The TeX lexer marks the names of LaTeX's
environments. The TOML, YAML and JSON
lexers mark the names in keys, so each key in a config file has the
same color everywhere it appears. Markdown and gitignore have nothing
that is really a name, so their lexers don't mark anything.

We make the colors in Oklab, where the distance between
two colors matches how different they look much better than in sRGB.
A name's color should be easy to tell apart from keywords, strings and
the other syntax colors, and from plain text. The colors should also
look alike apart from their hue. When some are brighter or more vivid
than others, those names catch the eye more, and the muted ones look
like text in the wrong color.

So `identifier_colors` gives them all the same lightness and chroma.
The lightness is the average of the theme's string, number, keyword,
type and function colors, so that the colors look like they belong to
the theme. The chroma is 80% of their average, so identifiers stand
out a little less than other tokens, but at least 0.08. Nord's colors
are so muted that its hues would be hard to tell apart without that
floor. Identifiers are most of the text in code. So if some of the
colors would be harder to read than the text, they all move toward
the text's lightness together until they are about as easy to read.

There are 16 hues, spread evenly around the color wheel. Some of them
always land near a hue the theme already uses, so we leave out every
color within 0.04 of a syntax color or the text color. We turn the
wheel to the angle that leaves out the fewest. A theme ends up with
between 11 and 16 colors. Catppuccin, which uses almost every hue for
something, has the fewest.

Finding the colors takes a lot of arithmetic, so the compiler does it.
`identifier_colors` and everything it calls are `const fn`s, and the
static `IDENTIFIERS` holds the colors for each palette. The standard
library can't take square roots, powers or sines in a `const fn` yet,
so `theme.rs` has its own. It converts between sRGB and linear values
with tables, because the compiler runs const code slowly. Even so,
working out the colors adds over a second to a build after `theme.rs`
changes. The compiler also refuses to spend more than about two
million steps on one constant, so each palette gets its own `const`
block.

The hash is FNV-1a followed by the final mixing step of MurmurHash3.
FNV-1a on its own leaves the low bits of the hash depending only on
the low bits of each byte, and the color comes from the low bits.

### Dropping stale results

Highlights are keyed by section and file index, and those indexes mean
something else after a reload. So `Detail` has a `Generation` that the
highlighter shares. It moves on whenever the files change. Jobs from an older generation are skipped before the worker
starts them, and results from one are dropped when they arrive.

## Drawing a line

`draw_code` draws a diff line one grapheme at a time through
`text::draw` (see `text-width.md`). It takes the line's background from
whether it's added, removed or context, the foreground from the syntax
colors, and the stronger background from the word marks. The color of
an identifier depends on its text, so `draw_code` finds it once for each
token rather than for each cell. A trailing
carriage return is left out, so CRLF files don't show a stray symbol.
Selected lines get the selection background instead.
`LineCx::no_eol` puts `⏎̸` after a last line without a newline, in both
views.

In the unified view, an added or removed line without a partner has
its whole text on the stronger background, as if it were one mark.
Otherwise the removed pieces of a pair shown as one line, on the
stronger red, would look more removed than the removed lines next to
them, on the weaker red. The rest of the row keeps the weaker color,
so the line's end still shows. The side-by-side view doesn't need
this, since a line without a partner is next to a blank side there.

In the unified view, a bar in the column between the line numbers and
the code marks added and removed lines, in green or red. Context lines
leave that column blank.

`LineCx::inline` draws the row of a pair that the unified view shows as
one line. The row has the background of a context line, both line
numbers, and a bar in the accent color, which marks a modified file in
the file headers. It joins the pieces into one text with `inline_text`
and draws that, coloring each cell by the piece it's in. A removed
piece takes its syntax colors from the removed line, and the other
pieces from the added line. `SpanColors` in `src/theme.rs` looks those up for both lines
as the cells go by, and `draw_code` uses it too.

## Tests

- `src/git/diff.rs` has examples for the parser, including content that
  looks like a header, combined diffs, the line limit and quoted paths.
  Property tests check that parsing never panics on diff-like input,
  that quoting round-trips, and that `diff --git` paths split correctly.
- `src/terdiff/diff.rs` checks that terdiff's `diff_texts` matches
  git's output style, and has the property test
  `hunks_turn_old_into_new`.
- `tests/commit_props.rs` builds random pairs of trees and stashes, and
  checks what `commit::load` gives against `git diff-tree`. It checks
  the files, renames, modes, binary flags and texts, and that the hunks
  turn the old side into the new one, which shows that each file got
  its own hunks and that a type change's were joined right.
- `tests/ops.rs` has `a_stash_shows_its_untracked_files`,
  `an_empty_file_can_be_renamed` and
  `a_shallow_commit_shows_as_a_root`.
  `commit_loads_keep_git_running` checks that the running git sees new
  commits, and sees a config change after `stop_processes`.
  `a_dropped_commit_load_does_not_confuse_the_next` drops loads at
  different points and checks that the loads after them are right.
- `tests/staging.rs` checks the texts that `Workdir::load` reads for
  staged and unstaged files. `commit_diffs_follow_the_diff_attribute`
  checks that a commit's diff calls the same files binary as the staged
  diff did, by the `diff` attribute or a NUL byte. `tests/filters.rs`
  checks that the texts of unstaged files come through git's clean
  filters and conversions: that their lines match the diff, that every
  added line gets colors, and that an edge can move out over them.
  `tests/hunk_edges.rs` does that with the keys, in a file that
  `core.autocrlf` converts.
- `src/git/words.rs` has property tests that the words cover the whole
  line, and that the unmarked text on both sides is the same. They also
  check that the pieces of a pair shown as one line make up both of its
  lines exactly, and examples show the pieces of a few pairs.
- `src/ui/markdown.rs` has examples of how messages are drawn: joined
  and wrapped paragraphs, lists, quotes, code, tables, links and their
  definitions, trailers, and subjects.
  `message_paragraphs_wrap_to_the_text_width_or_the_pane` in
  `tests/ui.rs` checks that the message wraps to the text width in a
  wide pane, to the pane without one, and again when the pane gets
  narrower, and keeps the cursor on the commit's hash.
- `src/app/doc.rs` has property tests that build the rows from random
  commits and working directories, in both views. They check that each
  file shows its notice or its hunks, that every line shows up once
  (and in order, except for the pairs that the unified view shows as
  one line), and that selecting a whole hunk selects exactly its changed
  lines. They also check that the cursor and the line selection stay on
  their rows when the pane is rebuilt, when the view changes, and when
  files change, go away or appear.
- `tests/ui.rs` has
  `the_detail_pane_keeps_its_old_contents_while_a_commit_loads`, which
  checks that the old contents stay during the grace period and fade
  after it.
- `tests/ui.rs` has `the_message_box_can_be_selected` and
  `a_commits_message_can_be_selected`, which select the message with
  the keys and the mouse, copy it and edit it from its start and end.
- `tests/ui.rs` has `folds_do_not_carry_over_to_other_commits`,
  `folds_are_saved_for_each_commit_and_section` and
  `a_large_commit_remembers_the_files_unfolded_in_it`. `src/state.rs`
  checks that the store keeps folds apart by repository, section and
  commit.
- `tests/ui.rs` has
  `file_headers_stay_at_the_top_while_their_files_scroll`,
  `clicking_the_header_at_the_top_folds_its_file_there` and
  `the_header_at_the_top_never_hides_the_cursor`, which also drags a
  line selection up into the header.
- `src/git/context.rs` has examples of hunks that grow, shrink and
  join, and a property test that views from random choices keep git's
  hunks whole and in order, show every change, still turn the old text
  into the new one, and never touch. Without choices, a view shows git's
  hunks as they are.
- `tests/hunk_edges.rs` moves edges with the keys and the mouse in the
  whole app, joins two hunks and stages them, stages a hunk from a line
  the texts gave, and checks that the choices survive a reload and go
  with a reset.
- Each lexer that marks identifiers has a test called
  `marks_plain_identifiers`. The other lexer tests leave identifiers
  out of the tokens they compare, which keeps them readable.
- `src/theme.rs` checks that identifier colors differ from each other,
  from the other syntax colors and from the text color, that they are
  about as easy to read as the text and differ only in hue, and that
  a name always
  gets the same color. `tests/ui.rs` has
  `identifiers_can_get_colors_by_name`.
- `src/highlight/rust.rs` has examples for each kind of Rust token,
  such as nested comments, raw strings, escapes, characters next to
  lifetimes, and characters and escapes that rustc rejects.
  `dev/reference/rust` runs rustc's lexer, as rust-analyzer publishes
  it, over the 39,582 `.rs` files in Rust 1.101.0's source and over
  random texts. It checks the color of each byte, escapes included,
  and where each identifier starts and ends. The lexer agrees with it
  on all of them, and on 600,000 random texts when we added the check.
  The check skips the frontmatter of cargo scripts. Before the check,
  the lexer split floats such as `1.` in two and only knew some
  suffixes, so `1f16` was a number and a name. It also read shebang
  lines as code, and read characters and escapes that rustc rejects
  differently, which could change the colors of the rest of the line.
  The check colors attributes the way tergi means to, so it found
  nothing wrong with them. Attributes wrapped in `unsafe(`, paths
  through `crate` or `$crate`, and a `#` apart from its `[` used to end
  the attribute's color early, which showed up 970 times in the crates
  that tergi depends on once the check knew about them.
- `src/highlight/zig.rs` has examples for each kind of Zig token, such
  as multiline strings, quoted identifiers, escapes, and numbers that
  only the compiler rejects. `dev/reference/zig` runs the tokenizer
  from Zig 0.17.1 over the 887 `.zig` and `.zon` files in its own `lib`
  directory, and checks the color of each byte and where each
  identifier starts and ends. The lexer agrees with it on all of them.
- `src/highlight/lua.rs` has examples for each kind of Lua token, such
  as long brackets of different levels, escapes that go on over lines,
  and numbers that only Lua's checks reject, and of where `global` is
  a keyword and where `<` starts an attribute. `dev/reference/lua`
  builds the lexer and parser of Lua 5.5.1 with hooks that report
  where each token, comment and escape is, which `global`s the parser
  reads as declarations, and which tokens it reads as attributes. It
  runs them over 2,994 Lua files from Lua's tests, Neovim, LuaRocks,
  Penlight, Kong and KOReader, and over 10,000 random texts and 10,000
  random programs, and checks the color of each byte and where each
  identifier starts and ends. The lexer agrees with Lua on all of
  them. Lua stops at its first error, so the check leaves out what
  comes after one. In the corpus, its lexer stops in three files, at
  LuaJIT's `ULL` suffix, and its parser in 51, mostly at loops that
  assign to their variable, which Lua 5.5 forbids. Where the parser
  stopped, either color passes for `global` and for the tokens of an
  attribute. The random programs follow Lua's grammar, so that the
  parser reads them to the end; they check about 75,000 `global` keywords
  and 190,000 tokens of attributes.
- `src/highlight/llvm.rs` has examples for each kind of LLVM IR token,
  such as names, labels, fields, strings and floats in hexadecimal.
  `dev/reference/llvm` builds a program that runs `LLLexer` from LLVM
  23.1.6 over the 44,904 `.ll` files in LLVM's own `test` directory.
  It gives each byte the color that its token calls for, and checks
  that against the lexer's colors and where each identifier starts and
  ends. LLVM's lexer reports errors in 575 of the files, which test
  errors or are templates that the tests fill in. The lexer agrees
  with it on every byte of the other 44,329.
- `src/highlight/verilog.rs` has examples for each kind of Verilog and
  SystemVerilog token, such as numbers with bases, macro strings,
  attributes and `` `begin_keywords ``. `dev/reference/verilog` runs
  the lexer of slang 12.2, through its Python bindings, over the 5,523
  Verilog and SystemVerilog files of sv-tests, Ibex, the UVM library,
  Icarus Verilog's tests and PicoRV32, and over random texts. It
  follows slang's preprocessor and parser where they read tokens
  differently, and takes the keywords after a `` `begin_keywords ``
  from slang's syntax tree. It checks the color of each byte and where
  each identifier starts and ends. The lexer agrees with it on all of
  the files, and on 350,000 random texts, each read as Verilog and as
  SystemVerilog, when we added the check. The files agreed from the
  start. The random texts found which tokens the preprocessor drops
  and which it doesn't, the version of a `` `begin_keywords `` on a
  later line, and two bugs. One lost the base of a hexadecimal number
  after its first token of digits, and the other didn't mark a macro
  whose escaped name is only a backslash.
- `src/highlight/vhdl.rs` has examples for each kind of VHDL token,
  such as bit strings, based literals, character literals and ticks,
  extended identifiers and tool directives. `dev/reference/vhdl` runs
  the scanner of GHDL 5.0.1, from libghdl through ctypes, over the
  11,389 VHDL files of GHDL's tests and libraries, OSVVM, UVVM, VUnit,
  NEORV32 and Open Logic, and over random texts. GHDL reads Latin-1,
  so each file goes to it in Latin-1, with a `¿` for each character
  past Latin-1, and its offsets are mapped back. The check finds the
  comments between GHDL's tokens as its scanner skips them, and lets
  whatever else it skipped, such as a tool directive's line, get any
  color. It checks the color of each byte and where each identifier
  starts and ends. The lexer agrees with it on the 11,328 files that
  are UTF-8, and on 200,000 random texts, when we added the check.
- `src/highlight/makefile.rs` has examples for each kind of line that
  make reads, such as assignments, conditionals, `define`, directives,
  rules, target-specific variables and recipes, and for references,
  calls, shell commands and the quirks of `\;`. `dev/reference/make`
  runs GNU make 4.4.1, patched so that it reports what it makes of each
  line and where each reference and call is, over the 6,725 makefiles
  of Linux 6.12, Buildroot 2024.11, git 2.47.1 and make itself, and
  over random texts. The patched make expands each reference to as many
  bytes as it has, reads every branch of a conditional, and runs
  nothing, so it reads a makefile as the lexer does. The check redoes
  what make does to each line, such as joining its continuations, to
  find where each byte of make's buffers came from, and checks its
  result against the buffers in make's log. Then it checks the color of
  each byte and where each identifier starts and ends. For each recipe,
  `!=` value and call of `shell`, it also writes the command that make
  would run, with each reference as a word, and has tergi's shell
  lexer read it, so it can check those colors too. When we added the
  check, make read all but the two Automake files of make's own source,
  and the lexer agreed on all 6,723 of them, and on the 26,989 of
  100,000 random texts with seed 7 that make read. The random texts
  found how make treats parentheses that don't match in a reference,
  and the `;` that it finds after it takes the backslash out of `\;`.
- `src/highlight/xml.rs` has examples for tags, references,
  comments, CDATA sections, processing instructions, the XML
  declaration, each kind of declaration in a DTD, conditional sections
  and the guesses about parameter entities, and for text that isn't
  well-formed. `dev/reference/xml` builds expat 2.10.0, patched so that
  it reports where each of its tokens is, the role that the grammar of
  its prolog gives each token of a DTD, and where the name and the value
  of each attribute are. The patch also gives it the names of the fifth
  edition, which tergi follows, where expat has the fourth's. From
  those, the check works out the color of each byte and where each
  identifier starts and ends, and compares them with tergi's. It reads
  the W3C's conformance tests, xmlts20130923, the XML of DocBook's DTD
  4.5 and XSL stylesheets 1.79.2, XHTML's DTDs, the SVG icons of
  Bootstrap, Simple Icons and Adwaita, Maven, Ant, MSBuild, Tomcat,
  AntennaPod's Android resources, feedparser's tests and libxml2's
  tests, and random texts, documents and DTDs. expat reads every file
  as UTF-8, as tergi does, expands the parameter entities that a file
  declares, and reads every other file as empty. The patch also has it
  go on storing declarations after a reference to an entity that it
  doesn't read, which XML says a processor must stop doing, so that it
  expands the entities that a file declares after one, as the lexer
  looks them up. When expat finds an error, only what comes before it
  is compared. A reference to a parameter entity that the file doesn't
  declare, inside a declaration, could stand for any part of it, so the
  check leaves out the rest of that declaration. expat 2.10.0 has a bug
  in ignored sections: it doesn't see the `]]>` in `]]]>`, which ends a
  section in XML's grammar, so the check stops comparing a file at a
  section where expat and the grammar disagree. When we added the
  check, expat read 13,290 of the 13,691 files of the projects that
  are UTF-8 to the end, and 2,083 of the 3,130 files of the
  conformance tests, which test errors too. The lexer agreed with it on
  every byte and identifier of all of them, up to expat's first error,
  and on 100,000 random files with seed 11, of which expat read 20,730
  to the end. XHTML's modules showed that the lexer has to replace the
  references in an entity's value to find which sections are ignored,
  and the random files found expat's bug.
- `src/highlight/html.rs` has examples for tags, comments with odd
  ends, bogus comments, processing instructions, DOCTYPEs, character
  references, the text of RCDATA, RAWTEXT and script elements, the
  languages of scripts, event handlers, foreign content and the
  insertion modes that drop tags. `dev/reference/html` parses documents
  with parse5 8.1.1 and hooks its tokenizer to see the state that
  consumes each character, the tokens it emits and where each character
  reference is, while parse5's own tree builder switches its states.
  From that it works out the color of each byte. It writes each script
  and event handler to a file of its own, has tergi's JavaScript or
  JSON lexer read it, and checks those colors and where each
  identifier starts too. parse5 doesn't follow two changes to the
  standard yet. It reads `<?` as a bogus comment, which ends where the
  processing instruction does, so the check colors it as the standard
  reads it, and it still gives `select` insertion modes of its own, so
  the check stops at a tag that parse5 drops in a select. It also reads
  `<![CDATA[` at an integration point as a bogus comment, and the check
  patches it to follow the standard there. The corpus is the inputs of
  html5lib's tokenizer and tree construction tests, WPT's tests of
  HTML's syntax, the source of the HTML standard, and the HTML
  documentation of Python 3.14.0 and Bootstrap 3.4.1, along with
  random texts. When we added the check, the lexer agreed on every
  byte of the 9,699 of those 9,807 files that are UTF-8, up to a tag
  in a select in 10 of them, and of their 8,313 scripts and event
  handlers, and on 500,000 random texts with seed 11. The
  random texts found that the tree builder needs the list of active
  formatting elements: an `i` that a `form` closes opens again around
  an `svg` after it, and `</i>` then ends the SVG.
- `src/highlight/python.rs` has examples for each kind of Python
  token, such as strings with prefixes, f-strings with fields and
  format specs, and soft keywords. `dev/reference/python` runs the
  tokenizer from Python 3.15.2 over 6,657 `.py` files from CPython's
  source, Django, NumPy, pandas, requests and SymPy. It checks whether
  each character is in a comment, a string, a number, a name or an
  operator, and where each name starts and ends. It also checks each
  `match`, `case`, `type` and `lazy` against the statements that
  Python's parser finds. The lexer agrees on all of them, except two
  of CPython's tests of how it handles errors.
- `src/highlight/racket.rs` has examples for each kind of Racket token,
  such as `#;` comments, here strings, characters, and atoms that are
  numbers and atoms that aren't. It also has examples of @-forms in
  Scribble and `#lang at-exp`, with other delimiters, escapes and
  comments.
- `dev/reference/racket` checks the lexer against Racket 9.3's reader,
  and against a copy of the @-reader that marks where each piece of
  text came from. It reads random atoms, random texts in plain Racket,
  `#lang at-exp` and Scribble, and the Scribble, `at-exp` and Racket
  files in Racket's own source. Every number, string, character,
  boolean and keyword must get its color, symbols and text must get
  none, and comments must cover nothing that the reader read. An atom
  must get the number color exactly when Racket reads it as a number.
- `src/highlight/elisp.rs` has examples for each kind of Emacs Lisp
  token, such as escapes with modifiers, characters, atoms that are
  numbers and atoms that aren't, keywords, uninterned symbols, dots,
  and the syntax after `#`.
- `dev/reference/elisp` checks the lexer against the reader of Emacs
  31.1 (see "Emacs Lisp" above). When we wrote the lexer, it agreed
  with the reader on everything that the check reads.
  When we wrote the lexer, this agreed on about 240,000 random atoms
  and 320,000 random texts. The only differences are here strings,
  where Racket counts the linefeed after the terminator and the lexer
  doesn't, which changes no colors.
- `src/highlight/shrubbery.rs` has examples for each kind of shrubbery
  token, such as numbers and operators after a term, group comments,
  quotes, Racket data, @-forms and Rhombus Scribble text.
  `dev/reference/shrubbery` checks each character's color against
  DrRacket's lexer on random texts and on the 1,069 Rhombus files in
  the Rhombus repository, and they agree on all of them. When we wrote
  the lexer, they agreed on about 90,000 random texts. The check
  leaves out random texts that make the real lexer fail, for example
  on a `²` followed by a letter, which no rule of its lexer matches.
- `src/highlight/c.rs` has examples for each kind of C and C++ token,
  such as line splices, raw strings, digit separators, header names
  and `#if 0`. `dev/reference/c` compares it with clang's raw lexer
  (`clang -cc1 -dump-raw-tokens`) on random texts, each read as C23 and
  as C++23. It checks whether each character is in a comment, a
  string, a number or none of these. They only differ on splices
  inside a token, on raw string delimiters that hold a quote, on how
  clang recovers from errors such as a bad delimiter or a stray `\`
  before a `u`, and on numbers like `1p-1`. In C++, clang only
  reads that as one number when it's hexadecimal, but the standard
  says it's always one.
- `src/highlight/cmake.rs` has examples for comments, brackets,
  command names, `if` operators, escapes, variable references,
  generator expressions and the arguments that old versions allowed.
  `dev/reference/cmake` builds `cmListFileLexer.c` from CMake's source
  into a program that prints its tokens, and follows the steps of
  CMake's parser on them. It checks that each byte has the color its
  token calls for, on random texts and on the 12,885 CMake files in
  CMake's own source. For escapes and variable references, it runs
  `message("…")` with `cmake -P` on random arguments, some of them
  over several lines. With no variables defined, the colors say
  whether CMake gives an error, and what it prints if it doesn't. They
  agreed on all of them, on 25,000 random texts and 15,000 arguments
  when we wrote the lexer.
- `src/highlight/sh.rs` has examples for each kind of shell token,
  such as reserved words in and out of place, quotes and escapes,
  parameter expansions, command substitutions, arithmetic,
  here-documents, assignments, redirections, `case` patterns and
  conditional commands. `dev/reference/sh` builds bash 5.3 with a
  patch that makes its parser report where each token, comment and
  here-document is. It parses bash's own tests and examples, git's
  shell scripts, bash-completion and random texts with `bash -n`. It
  checks that reserved words, operators, comments, the names in
  assignments, arithmetic commands and the lines that end
  here-documents get their colors, and that nothing else gets the
  keyword or comment color. Bash only parses what's inside backquotes
  and a here-document's body when it runs them, so the check skips
  those. Bash's positions slip next to a line continuation, so it also
  skips the tokens there. When we wrote the lexer, it agreed on all
  2,310 scripts and on about 73,000 random texts. Back then it ended a
  word at a line continuation, and the check skipped files where bash
  joins a word or an operator over one. Now the lexer joins them as
  bash does, and it agreed on all the scripts and on about 46,000
  random texts without skipping those files.
- `src/highlight/dockerfile.rs` has examples for each instruction,
  directives, line continuations with comment lines inside them, the
  shell and JSON forms of commands, `SHELL`, variables, stages and
  here-documents in `RUN` and `COPY`. Its property test builds random
  Dockerfiles from instructions, flags, words, line continuations,
  comments and here-documents. The lexer joins pieces of the source
  and lexes them with other lexers, so the test checks that it doesn't
  panic and that its tokens come out in order.
  `dev/reference/dockerfile` checks the lexer against BuildKit
  0.35.1's parser on the 440 Dockerfiles in BuildKit's source and a
  few other projects, and on random texts.
  BuildKit's parser only says which lines each instruction and
  here-document covers, so the check follows its steps to find which
  bytes it read as what. It checks the colors of directives, comments,
  escape characters that join lines, instructions, flags, the ends of
  here-documents and JSON arrays. It also checks that the variables in
  each word that BuildKit expands are the ones that BuildKit's `shell`
  package finds there. The check skips what follows from the known
  differences above, such as the ends of here-documents that the
  shell lexer reads as the shell would, for example after a `#` that
  starts a comment or when bash can't parse the command. When we added the check, the lexer took a
  line ending in `\\` as one that goes on, and didn't see `<< EOF`. It
  read flags with `\` as the escape character even when the file chose
  `` ` ``, and colored `\$x` in a `COPY` body as a variable. The check
  also found here-documents where the `shell` package fails or forgets
  the start of a word. After fixing those, it agreed on all the
  Dockerfiles and on about 340,000 random texts. Back then the lexer
  ended a word at the end of a line, and the check skipped words that
  BuildKit joins over a line. After the lexer learned to join them, it
  agreed on all the Dockerfiles and on about 300,000 random texts.
  BuildKit looks for the space that ends a flag or a `HEALTHCHECK`
  type one byte at a time, so it can end one inside a character such
  as U+00A0. tergi doesn't, and the check skips those.
- `src/highlight/fish.rs` has examples for keywords in and out of
  place, `and`, `or`, `not` and `time`, the names that `set`, `for`
  and `function` take, comments, quotes and escapes, variables and
  slices, command substitutions, brace expansions, redirections and
  pipes. Some of them go on over several lines, such as a keyword with
  a line continuation in it, or a word whose error comes on a later
  line. `dev/reference/fish` builds a program inside fish 4.9.3's
  source that uses fish's own parser and highlighter. It runs on the
  1,594 `.fish` files in fish's source and on random texts. It takes
  the colors of keywords, operators, statement braces, redirections and
  plain command names from fish's parse tree. It takes the colors
  inside each word from fish's highlighter, with corrections where the
  highlighter doesn't do what fish does, such as quotes in a comment
  inside a command substitution. It also checks that the identifiers
  are the same, in order. It stops comparing a file at fish's first
  parse error. When we added the check, the lexer missed a variable
  name after a line continuation, or after several, and a slice after
  one. It let a `#` inside braces hide variables and quotes, miscounted
  a stray `}`, read `$(` in a comment inside braces, and took `0&|` as
  a pipe from file descriptor 0. After fixing those, it agreed on all
  the files and on 200,000 random texts. Once the lexer could look
  past the end of a line, it agreed with fish on 20,000 random texts
  with seed 7. A run of 200,000 with seed 11 found 4 texts that
  `todo/bugs.md` lists.
- `src/highlight/groovy.rs` has examples for each kind of Groovy
  token, such as GStrings, slashy and dollar-slashy strings, numbers
  with suffixes and annotations, for where a `/` divides, and for each
  keyword where it's a keyword and where it's a name.
  `dev/reference/groovy` parses the 12,577 Groovy files of Groovy
  6.0.0, Gradle 9.9.3, Spock 2.5 and Jenkins's pipeline library, which
  hold their sources, tests, build scripts and samples, with Groovy
  6.0.0's `AstBuilder`. It takes the color of each token from its type
  and its place in the parse tree, and checks the color of each byte
  and where each identifier starts and ends, and so whether each of
  the 22,166 keywords that the parser can take as names is a keyword or
  a name. It also runs Groovy's lexer alone on random texts, where a
  keyword can be either. Groovy rejects 46 of the files, which test its
  errors. When we added the check, the lexer differed on two of the
  others: on a word after `a.package`, and on an `await` after a cast.
  The random texts showed that three quotes without an end are an
  empty string and a quote, and that a dollar-slashy string without
  its end can end at a `$/$` or start an interpolation at a `$$`. After
  fixing those, it agreed on all the files, on 5,000 random texts with
  seed 1 and on 100,000 with seed 7, of which Groovy's lexer accepted
  24,093.
- `src/highlight/java.rs` has examples for each kind of Java token,
  such as text blocks, escapes, numbers with suffixes and annotations,
  and for each contextual keyword where it's a keyword and where it's a
  name. `dev/reference/java` parses the 21,248 Java files in the
  `src` and `test/langtools` directories of JDK 27's source with javac
  from JDK 27.0.1, and reads them with javac's tokenizer. It checks
  the color of each byte and where each identifier starts and ends,
  and that each of the 15,605 contextual words is a keyword exactly
  where the parser reads it as one. javac rejects 213 of the files,
  which test its errors. The lexer agrees on all of the others, except
  9 tests of Unicode escapes outside of strings and one that uses `var`
  as the type of a record pattern, which javac only rejects after
  parsing.
- `src/highlight/javascript.rs` has examples for each kind of
  JavaScript token, and a list of places where a `/` divides or starts
  a regular expression. `dev/reference/javascript` parses the 6,513
  JavaScript files in some popular npm packages, such as lodash,
  three, d3, webpack and prettier, with acorn. It checks whether each
  character is in a comment, a string, a template literal, a regular
  expression or a number. The lexer agrees with acorn on all of them.
  The same file tests HipHop.js: its keywords in modules, delays,
  declarations and `run`, the JavaScript in `pragma` and `async`
  blocks and in `${`, and where a statement ends. When we added
  HipHop.js, the lexer ended every statement in the 281 `.hh.js` and
  `.hh.mjs` files of HipHop's repository before the end of the file.
  The same file also tests TypeScript's words, where they're keywords
  and where they're names, and the tokens that change what a `/` or
  `{` after them means. `dev/reference/typescript` parses the 5,746
  `.ts`, `.mts` and `.cts` files in some npm packages, such as effect,
  rxjs, zod, type-fest and `@types/node`, with the TypeScript compiler
  6.0.3. It checks comments, strings, templates, regular expressions
  and numbers as the JavaScript check does. It also checks that each of
  TypeScript's own words is a keyword exactly where the parser reads it
  as one. The lexer agrees on all of the files, and on all of the
  127,160 words.
- `src/highlight/kotlin.rs` has examples for each kind of Kotlin
  token, such as nested templates, raw strings, multi-dollar strings,
  numbers, annotations and labels, and for the soft keywords where
  they're keywords and where they're names. `dev/reference/kotlin`
  reads the 76,179 `.kt` and `.kts` files of the Kotlin 2.4.21
  repository, kotlinx.coroutines, kotlinx.serialization, Ktor,
  Exposed, Arrow, Koin, SQLDelight, OkHttp and detekt with the lexer
  of the Kotlin 2.4.21 compiler, and parses them with
  `KotlinLightParser`, the parser the compiler builds its light tree
  with. It checks the color of each byte, escapes included, and where
  each identifier starts and ends. On the 55,724 files that parse
  without errors, that checks each soft keyword against the type of
  its leaf in the tree, about 960,000 of them. The compiler's tests
  hold many files with errors on purpose, and for those, and for random
  texts, it only checks what the lexer decides. The lexer agrees on all
  of the files and on 100,000 random texts with seed 11. When we added
  the check, 21 files differed: the context receivers that a script
  gives up on, and `#!` lines without a line break after them.
- `src/highlight/scala.rs` has examples for each kind of Scala token,
  such as interpolated strings, quotes, numbers and XML literals, for
  each soft keyword where it's a keyword and where it's a name, and for
  annotations and binders. `dev/reference/scala` parses the 30,227
  `.scala` files in the sources and tests of Scala 3.10.1 and Scala
  2.13.18, cats 2.13.0, ZIO 2.1.27 and scala-xml 2.5.0 with the
  compiler of Scala 3.10.1, and records the tokens that its scanner
  gives the parser. Scala 2's files are parsed with
  `-source:3.0-migration`. It checks the color of each byte, escapes
  included, and where each identifier starts and ends. A soft keyword
  has to be a keyword exactly where no tree of the parser names it, and
  an `@` has to start an annotation exactly where a tree has one. Only
  where XML literals end is checked, since the parser reads them
  itself. The parser rejects 1,673 of the files, mostly tests of its
  errors and code that needs options. The lexer agrees on all of the
  28,553 others, and on the 34,233 soft words in them, except 76 that
  use capture checking, which `Known gaps` lists, and one that uses the
  experimental `magic` feature. The check also reads random texts with
  the scanner alone, up to its first error, and the lexer agrees on
  100,000 of them with seed 11. They found that the scanner reads a
  name before a single `'` as an interpolator, that `':` quotes an
  operator, and that the compiler looks at one UTF-16 unit for the
  first character of an XML tag.
- `src/highlight/swift.rs` has examples for each kind of Swift token,
  such as raw strings, interpolations, regex literals and numbers, and
  for the words that are only keywords in some places.
  `dev/reference/swift` parses the 5,294 `.swift` files of 13
  packages, such as swift-syntax, swift-nio, swift-collections,
  Alamofire and SwiftLint, with swift-syntax 604.0.0. It checks the
  color of each byte, escapes included, and where each identifier
  starts and ends, so it checks each contextual keyword and each
  reserved word used as a name too. It also checks random texts
  against swift-syntax's lexer alone, since the parser's keywords mean
  little in them. The lexer agrees on all of the files, and on 100,000
  random texts with seed 12. Before we followed the parser's rules for
  contextual keywords, 55,870 bytes disagreed. The random texts found
  the extra `#` that the lexer takes after a backslash in a raw
  string, that a tab doesn't count as a space before the closing `/`
  of a regex literal, that `#if_x` is a `#` and a name, and that a
  `#!` after a NUL is a shebang line.
- `src/highlight/tex.rs` has examples for each kind of TeX token,
  such as control sequences, `^^` sequences, comments and parameters,
  for each way that the categories change that the lexer follows, and
  for each kind of verbatim text. `dev/reference/tex` builds LuaTeX
  1.18 from TeX Live 2024, patched to report each token that it reads
  from a file, where it starts and ends, and what TeX skips. It reads
  random texts with the categories of a document, of a package and of
  expl3's syntax, in a loop in Lua that takes the tokens without
  running them. It also runs LuaLaTeX over random documents, which
  change the categories and hold the verbatim text of LaTeX, listings,
  fancyvrb, hyperref and the comment package, and over the sources of
  the manuals of LaTeX, amsmath, hyperref and beamer, `lshort` and
  `l2tabu`, 115 files with the ones they read. It checks the color of
  each byte that TeX read against the token that TeX made of it. In
  the real documents, macros that the lexer can't see make about 31,000
  tokens read differently, and those count as known differences, as
  `compare` explains. Nine of the real files are in Latin-1, which the
  check leaves out. When we added the check, it found that LaTeX reads
  the token after `\begin{lstlisting}` and `\begin{Verbatim}` before
  they change the categories, and listings with `@` as a letter, that
  only the URL of `\href` is read as a URL, that a `^^` sequence that
  TeX replaced in the name of a control sequence keeps the escape color
  after it, and that a digit written as one doesn't make a parameter.
  LaTeX's own newsletters comment out text that makes `@` a letter
  with `\iffalse`. After fixing those, it agreed on all of the random
  texts and documents with seed 1, and on 20,000 texts and 2,000
  documents with seed 7.
- `src/highlight/json.rs` has examples for each kind of JSON token,
  such as keys, escapes, comments and words that only start like
  values. Its property test builds random valid documents, with
  comments and line breaks between tokens, including between a key and
  its `:`, and strings that hold brackets, colons and comment markers.
  It builds the expected color of each byte along with the text, and
  checks the lexer against it.
- `src/highlight/toml.rs` has examples for each kind of TOML token. Its
  property test builds random valid documents from tricky pieces, such
  as keys that look like values, strings that hold brackets, and
  arrays and inline tables that go on over several lines, so that
  values and keys both start lines. It
  parses them with `toml_edit`, which already reads the config file,
  and checks that each value has the color of its type and that each
  key is an identifier, apart from its quotes.
- `src/highlight/yaml.rs` has examples for each kind of YAML token,
  such as keys that look like values, plain scalars over several
  lines, escapes, block scalars with indicators, and tags. Its property
  test builds random streams of documents from nested block
  collections, flow collections, scalars of every style, block
  scalars, anchors, aliases, comments and directives. It reads them
  with `saphyr-parser`, which passes the YAML test suite, and checks
  each scalar against the parser's events. Keys must be identifiers,
  apart from their quotes, other plain scalars must have the color of their type, other scalars
  the string or escape color, aliases the attribute color, and nothing
  outside of a scalar may be a string, a number or a constant. It
  agreed on a million streams while we wrote the lexer. We also ran
  the same check on the inputs of the YAML test suite and on the YAML
  files of Ansible, the Kubernetes examples and the OpenAPI
  specification, and they agreed on all of them. `dev/reference/yaml`
  runs that check on the 2,985 of those files that saphyr-parser reads.
- `src/highlight/markdown.rs` has examples for each kind of Markdown
  block and inline construct. Its property test builds random documents
  from nested block quotes, lists, tables, code blocks, HTML and text
  full of code spans, links and tags. It parses them with
  `pulldown-cmark` and checks that code spans and code blocks have the
  string color, headings the keyword color, rules and task markers the
  punctuation color, and so do the brackets of links. Text is plain
  and raw HTML isn't. It checks every line of a code span, tag or
  heading that covers several. They agreed on about 1.2 million
  documents while we wrote the lexer, and on 200,000 more once it lexed
  whole paragraphs and looked up labels. The generator defines some of
  the link labels that its pieces can make and leaves out others, and
  it ends each table with a blank line. After a table, pulldown-cmark
  reads an indented line as code if it has a pipe, and as a row if it
  doesn't. We always read it as a row.
- `src/highlight/gitignore.rs` has examples for comments, negation,
  escapes and bracket expressions. Its property test builds random
  patterns, many of them with tricky bracket expressions. From the
  colors alone, it works out a path that the pattern should match, and
  asks `git check-ignore` whether it does. When the pattern has no `*`,
  each part of it matches one byte. So the test also changes one byte
  of the path at a time to one that the colors say its part doesn't
  match, and checks that git doesn't match the result. They agreed on
  about 200,000 patterns while we wrote the lexer. We ask git rather
  than gix's port of `wildmatch.c`, because the port reads some
  bracket expressions differently, such as `[:aa[:]` and
  `[\*-[:alpha:]`.
- `src/highlight/mod.rs` has property tests that lexers never panic and
  give tokens in order on character boundaries, and that every hunk line
  gets the colors of its line in its side's full text, or none without
  that text. Another one gives the highlighter texts that differ from
  the ones git diffed, and checks that a line only gets colors where the
  text reads the same.
- `tests/ui.rs` has `code_has_its_colors_in_the_first_frame_that_shows_it`,
  which draws once after the working directory loads, after it reloads
  and after a commit loads, and checks the colors in that frame.
  `a_big_file_gets_its_colors_later` checks that a file too big to lex
  while drawing gets its colors from the worker.

## Known gaps

- Folds are kept by path. A file that is renamed after it was folded in
  the working directory starts out unfolded under its new name. The
  folds of a repository that moves to another folder are lost, as its
  hidden branches are.
- A merge commit is diffed against its first parent only.
- A file whose texts are too big to lex while drawing, such as a large
  lock file, shows plain for a frame or two each time the pane gets new
  contents, until the worker gives its colors. So does a file that
  doesn't fit in what the files above it left of the 1 MiB.
- Only C, C++, CMake, Groovy, HTML, Java, JavaScript, HipHop.js, TypeScript, JSON, Kotlin, Python, Rust, Scala, Swift, shell scripts,
  fish scripts, Dockerfiles, Makefiles, Zig, LLVM IR, Lua, Verilog, SystemVerilog,
  VHDL, Racket, Rhombus, Scribble, Emacs Lisp, TeX, LaTeX, TOML, YAML, XML, XML DTDs, Markdown and `.gitignore`
  files are highlighted. That leaves out CSS, JSX, and
  so `.jsx` and `.tsx` files, zsh, and Luau, whose `.luau` files have
  types and strings that Lua doesn't.
- The JavaScript lexer can guess wrong about a `/`. In a statement
  such as `a ? b : {} / 2`, it reads the `{}` as a block and the `/`
  as the start of a regular expression.
- A HipHop statement that ends with a delay and no `;`, such as
  `hiphop do { ... } every (R.now)`, goes on past the end of its
  line. HipHop's words in the code after it can get the keyword
  color until the next `;`.
- The JavaScript lexer reads `<!--` and `-->`, which start comments
  in old scripts, as operators.
- In TypeScript, the lexer doesn't know which braces hold the members
  of an interface or a type literal, so a reserved word that names a
  member there, as in `interface A { delete(): void }`, gets the
  keyword color. It does the same in JavaScript class bodies. The `{`
  of an old type assertion, `<T>{ ... }`, opens a block rather than an
  object literal.
- The Scala lexer guesses which words are soft keywords, and which `@`s
  bind names in patterns, from the tokens around them. It agrees with
  the parser on the files that `dev/reference/scala` checks, but code
  laid out differently can fool it. For example, `x derives y` in the
  header of a class, after its parents, gets the keyword color, and so
  does `using` in a parenthesized expression such as `(using + 1)`. A
  pattern that goes on to the next line after `val`, or after a
  generator of a `for` without brackets, ends there, so an `@` that
  binds a name on that line gets the attribute color.
- Capture checking, an experimental feature of Scala 3, changes the
  syntax: it adds `^` after types, capture sets in braces, and soft
  keywords such as `update` and `consume`. The lexer doesn't read it,
  so those words are names, and `dev/reference/scala` leaves out the
  76 files where that shows. A file turns it on with a language import,
  or a build with an option.
- The Swift lexer guesses which words are contextual keywords from the
  tokens around them. It agrees with the parser on the files that
  `dev/reference/swift` checks, but code laid out differently can fool
  it. For example, in `let t = [Int.Type].self`, the parser reads
  `[Int.Type]` as an expression, where `Type` is a name, but the lexer
  sees a type in brackets and colors `Type` as a keyword.
- swift-syntax skips a merge conflict, from `<<<<<<< ` at the start of
  a line to the line that starts with `>>>>>>> `, as if it were a
  comment. We lex both sides of a conflict as code, so that a
  conflicted file keeps its colors.
- The Groovy lexer guesses from the tokens around a word whether the
  parser reads it as a keyword or a name. A command such as `record x`
  or `trait x`, which calls a method called `record` or `trait` with
  `x`, gets a keyword. Code written for Groovy 4 or 5 can use `val`,
  `async`, `await`, `defer` and `module` as names where Groovy 6 reads
  them as keywords, as in the command `await x`, and gets keywords
  there too.
- Java's Unicode escapes, such as `\u0041`, can stand for a character
  anywhere in the code, and javac reads them before anything else. The
  lexer only reads them in strings and character literals, as escapes.
  So a name with one in it, as in `caf\u00e9`, gets cut into pieces,
  and a `\u000a` doesn't end a `//` comment. In a string, `\u0022`
  stands for a quote and ends the string, but the lexer reads it as an
  escape.
- The Kotlin lexer reads every file as a script, but keeps a context
  parameter list at the top level that ends at its `)`, which a
  script gives up on when the parser can't read it. So in a `.kts`
  file, `context(A) fun f() {}` has a keyword where the compiler reads
  a call. In code nested more than 1,000 levels deep, or code that
  takes the parser many more steps than it has tokens, the soft
  keywords after that point are names.
- The frontmatter of a cargo script, which is still unstable in Rust,
  is lexed as Rust code.
- In Markdown, named entities such as `&foo;` get the escape color
  whether or not HTML defines them.
- There is no CSS lexer, so the text of an HTML `style` element is
  plain, and the value of a `style` attribute gets the string color,
  as any other value does.
- A script in SVG is markup to the tokenizer, and its text is plain.
  So are scripts whose type isn't JavaScript or JSON, such as
  `text/babel` or `text/x-template`, though they hold JSX or HTML.
- Templates that mix another language into HTML, such as PHP, Jinja or
  Handlebars, are read as HTML. A `<?php` processing instruction ends
  at the first `>`, even one in the PHP code.
- YAML 1.1 readers, such as PyYAML and older versions of go-yaml, read
  `yes`, `no`, `on` and `off` as booleans. YAML 1.2 doesn't, and we
  follow it, so they get the string color.
- In C and C++, a splice in the middle of a token, as in `L\` at the
  end of a line followed by `'x'`, splits the token in two. The
  compiler joins them.
- C and C++ read `<:` and `:>` as `[` and `]`. We read them as two
  tokens, which only changes the color of the `<` or `>`.
- The Verilog lexer doesn't expand macros, or know which branch of an
  `` `ifdef `` the preprocessor takes. So a macro that stands for the
  base of a number or the version of a `` `begin_keywords `` doesn't
  change how the tokens after it read, and a `` `begin_keywords `` in a
  branch that the preprocessor skips still changes the keywords. The
  check against slang lists such files as known differences, along with
  files where a token that starts in the `<...>` after an
  `` `include `` goes on past its `>`.
- The encrypted code in a `` `pragma protect `` block, and in Verilog-XL's
  `` `protected `` blocks, gets colors as if it were Verilog.
- The VHDL lexer reads PSL's words, such as `always` and `next`, as
  names, and its operators, such as `|->` and `[*`, as VHDL's, even in
  the PSL declarations and directives where GHDL's parser has its
  scanner read them as PSL. It reads `-- psl` comments and the code
  between `-- pragma translate_off` and `translate_on` as GHDL does by
  default, as a comment and as code. The encrypted code after a
  `` `protect data_block `` gets colors as if it were VHDL.
- GHDL, and so the VHDL lexer, reads a `'` after a `)` as the start
  of a character literal when the character after the next one is a
  `'`. So in `f(x)'('a')`, `'('` is a character literal, though a
  tick follows a `)` in VHDL.
- The Makefile lexer reads each reference as a plain word, so a value
  with a colon or a `;` in it doesn't change what a line is, as it can
  for make. It also reads every branch of a conditional, and the lines
  that `$(eval ...)` reads or that a `define` holds only get the colors
  of their references, even when they're rules or recipes. With
  `.SECONDEXPANSION`, make expands prerequisites such as `$$(a)` a
  second time, but `$$` gets the escape color there. A `SHELL` that an
  included makefile or the environment sets doesn't change how recipes
  are lexed, and neither does `.RECIPEPREFIX` with a reference in its
  value.
- Automake's conditionals, `if`, `else` and `endif` in a `Makefile.am`,
  aren't make's, so `else` and `endif` get the keyword color but `if`
  doesn't. BSD make's directives, such as `.include` and `.if`, are
  read as GNU make would read them.
- After a `\;` among the prerequisites, make expands the recipe once
  while it reads the rule, so the commands it runs there have the
  values of their references expanded twice. The lexer reads them as
  any other recipe.
- The XML lexer doesn't expand entities. A general entity that holds
  markup, such as `&chapter1;`, gets the escape color, and the markup
  in its value the string color. In a DTD, a parameter entity that
  stands for part of a declaration, such as an attribute's name and
  type, can make the lexer read the rest of the declaration wrongly, as
  `dev/reference/xml` finds with the entities that other files declare.
- Text before the first tag of a `.ent` file that holds content is
  read as part of a DTD, so its references are plain.
- Python only reads `case` as a keyword in the body of a `match`
  statement. The lexer doesn't keep track of those, so it reads the
  annotation `case[x]: int` as the start of a `case`.
- A Dockerfile's colors come from its own instructions. A `SHELL` in
  the base image, or a Windows image without `` ` `` as the escape
  character, can make `RUN` use a shell other than the one we assume.
- Bash expands aliases while it reads, and an alias can change how
  the rest of a line reads. The shell lexer doesn't know them.
- A shell script that turns on `extglob` can run a command whose name
  is a pattern such as `!(a)`. The lexer reads `!` and a subshell
  there.
- Other Racket languages with a reader of their own, such as
  `#lang datalog`, are lexed the way the file's name suggests. In a
  `.rkt` file, that's the default reader. `#reader scribble/reader`
  always gets the default reader.
- The TeX lexer doesn't run macros, so it only follows the changes to
  the categories that a file makes itself, in the ways that the TeX
  section lists. It doesn't see a class or package that makes a
  character a short form of `\verb`, as `ltxdoc` makes `|`, nor an
  environment that reads its body verbatim and that a document defines
  itself, as with listings' `\lstnewenvironment` or fancyvrb's
  `\DefineVerbatimEnvironment`. It can't tell which conditionals are
  false but for an `\iffalse` that starts a line, and it lexes the text
  after `\end{document}` or `\endinput`, which TeX never reads.
- A command that reads text verbatim, such as `\verb` or `\url`, only
  does so where TeX runs it as it reads the text. In another command's
  argument or in a definition, TeX has already read the text as usual,
  but the TeX lexer reads it verbatim anyway.
- `\url` reads as hyperref's does. Without hyperref, url.sty's `\url`
  reads `\` as another character too, and the lexer doesn't follow its
  `\path` or the commands that `\urldef` and `\DeclareUrlCommand` make.
- LuaLaTeX makes Unicode's combining marks letters, such as the
  combining acute accent, but `char::is_alphabetic` leaves most of them
  out, so one ends a control word for the TeX lexer.
- LuaTeX reads a `^^` before a character past ASCII in a control
  sequence's name as a `^^` sequence for the character's first byte,
  which breaks its UTF-8. The TeX lexer takes the whole character.
- In listings' languages whose strings take escapes, such as Python's,
  a `\` right before `\end{lstlisting}` keeps the listing from ending
  there. The TeX lexer ends it.
- Docstrip's `.dtx` files aren't highlighted. LaTeX typesets them with
  `%` ignored, as their text is in comments that docstrip takes out
  when it makes the package.
- Rainbow identifiers only look at the name. Two different variables
  with the same name get the same color. With 16 colors or fewer, two
  different names often share one too.
- A hunk that grew upwards keeps the section name git gave it, even
  when the line that name came from is now inside the hunk. We don't
  know which line git took it from, or what `diff.<driver>.xfuncname`
  would pick for the new start.
- The choices for moved hunk edges name lines by number. When a file
  in the working directory gets lines inserted or removed above a moved
  edge, the choice stays on the old number, and the edge shows up in
  another place.
- A commit message is drawn as Markdown even when it wasn't written as
  Markdown. Lines that were meant to stay apart without a blank line
  between them, such as a list of files without markers, are joined
  into one paragraph.
- Word marks only compare a run of removed lines with the run of added
  lines right after it. A line that moved further than that is
  removed in one place and added in another, without marks. Words that
  swapped places within a line are marked, since a diff can only keep
  one of them in place.
