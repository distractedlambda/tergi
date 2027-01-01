# To fix

Known problems that nobody has fixed yet.

## An empty root commit after resolving the first pick of a `--root` rebase

A rebase with `--root` replays the commits onto an empty commit that git
makes for the purpose. When the first pick applies cleanly, git makes
it a root commit. When the first pick conflicts and the user resolves
it and continues, git commits it on top of the empty commit instead. The
branch then starts with an empty commit that has an empty message.

To see it, make a repository with two commits where the second changes
a file that the first added. Then move the second commit down with
Ctrl+J, take either side and continue. This is git's behavior. The
command line does the same, and tergi doesn't work around it.
`tests/rebase_stop_props.rs` expects it.

## `G` starts a line selection in the detail pane

At the line level of the detail pane, `G` selects every line from the
cursor to where it moves, instead of only moving there.

To see it, select a commit or the working directory, go into the lines
of a hunk with `l` twice, and press `G`. The lines are marked as
selected, as with Shift+Down.

The cause is in `nav_key` in `src/app/input.rs`. It treats Shift with
any movement key as extending the selection. Crossterm reports an
uppercase letter with the Shift modifier, so `G` counts too. The
history only extends with Shift for keys that aren't letters.

## `{` and `}` don't scroll to the hunk they move to

In the detail pane, `}` and `{` move the cursor to the next or previous
hunk header, but the pane doesn't scroll, so the cursor can end up off
screen. The next key that moves the cursor scrolls to it.

To see it, select a commit with a few files whose diffs are longer than
the pane, go into the first file's hunks with `l`, and press `}` twice.
The pane still shows the commit's details. `Cmd::NextHunk` in
`run_cmd` (`src/app/cmd.rs`) calls `Detail::jump` without
`ensure_doc_visible`, which `Cmd::NextFile` calls.

## Changes in a nested repository that lost its `.git` folder

On Linux, the watcher doesn't watch nested repositories. When the
`.git` folder of one is deleted, the folder around it becomes an
ordinary untracked folder, but the watcher never starts watching it.
Changes in it go unnoticed until something else makes the watcher walk
the tree, such as a change to which folders git ignores.

To see it, make a folder `sub` in the working tree and run `git init`
in it. Start tergi, then delete `sub/.git` and write `sub/f`. The
status shows `sub/` as untracked after the next refresh, but later
writes in `sub` never cause a refresh.

The cause is in `src/watch.rs`. Events from inside `.git` folders are
always dropped, so the watcher doesn't see the deletion. And
`Watches::update` only walks the tree again when the ignored folders
change, which they don't here. macOS watches the whole tree, so it only
misses the deletion itself.

## A UI test of the message box can fail under load

`ui::commits_and_amends_from_the_message_box` in `tests/ui.rs` commits
from the message box, waits until the history shows three commits, and
then checks that the message box is empty. The message box is only
cleared when the app handles the commit's `OpDone` event
(`After::ClearMessage` in `on_op_done` in `src/app/mod.rs`). The file
watcher can see the new commit and reload the history before that
event arrives, so the check runs too early and fails. It failed once
in a full `cargo test` while other containers kept the machine busy,
and passed when run on its own. Waiting for the message box to empty,
or for `ops_done` to go up, would fix it.

## A quote in a fish comment inside braces hides a later `$(`

Inside braces or brackets, a fish word can have a comment in it, and
the comment ends at the end of its line. Fish finds the command
substitutions of a word first, and it skips the comment when it looks
for them. So in `echo {a, #'` on one line and `$(x)}` on the next,
`$(x)` is a command substitution. The fish lexer reads the `'` in the
comment as the start of a string, which goes on to the end of the
word, so `$(x)` gets the string color and `x` isn't an identifier. The
cause is in `parts` in `src/highlight/fish.rs`, which reads quotes in
the comment before it gets to the `$(`.

The fish reference check found this with `CASES=200000 SEED=11`. That
run also disagreed on two other random texts, which end in an unclosed
`(` that tergi lexes as commands and fish's highlighter doesn't. They
are `#not`, a line feed, `$()#(é]case ,-x`, a line feed, and
`!  in \t$(`, and the one line
`()#b[<time -command [\x0breturnfor &&-x\cA{{a,b}(|'--\cA' in `
(where `\x0b` is a vertical tab). Smaller texts with an unclosed `(`
don't show it, so the cause isn't known yet.

## `folds_are_saved_for_each_commit_and_section` timed out once

In one run of `cargo test --test integration ui::`, right after a
build, `folds_are_saved_for_each_commit_and_section` in `tests/ui.rs`
timed out waiting for "c.txt to be untracked and folded". It unstages
the newly added, folded `c.txt` and expects `After::MoveFolds` to fold
it in the untracked section. About ten runs since then passed, so it
looks like a race. One guess is a working directory load that started
before the unstage finished, which dropped the fold that `MoveFolds`
moved (see "Folding" in `design/diffs.md`). The cause is unknown.

## A burst of mouse moves draws a frame for each

The main loop means to handle everything that's queued before it draws
again, so that a burst of mouse moves or wheel steps costs one frame
(`design/background-work.md`). But it only takes in the app's own events
that way, with `App::try_recv`. What the terminal sends comes on a
channel of its own, in `Reader`, since tergi reads the terminal itself,
and `work` in `src/app/run.rs` takes one thing from it for each frame.
The loops of terdown and tess do the same. A frame is quick, so it only
shows when frames are slow, as over a slow connection.

`Reader` would need a way to take what has come without waiting, and
the loops would have to stop taking input once a key quits or suspends.

## Dragging along the top line or the bar scrolls wildly in tess and terdown

Scroll down a bit in tess or terdown, press the button on the top line
and drag sideways to select part of it. The text scrolls up a line for
each cell the mouse crosses, so the line moves away from under the
mouse. Dragging from the text onto the bar and then sideways scrolls
down the same way. Holding the mouse still at either edge doesn't scroll
at all.

`Viewer::mouse` in `src/tess/mod.rs` and in `src/terdown/mod.rs` scrolls a
line for every drag event on those rows, and the terminal sends one each
time the mouse gets to another cell. tess does the same with columns past
the left and right edges of the text. `App::drag_to` in `src/app/input.rs`
also scrolls the diff for each event past its edges, though there the
mouse is outside the text by then.

Scrolling by a timer while the drag is held at an edge would fix it. The
mouse can't go above the top line, so a drag that starts there should
only scroll up once it has left that line.

## A cancelled search in tess goes on from a match that moved

When a file changes while tess's search prompt is open, and other than
by growing, Esc brings back the search from before with the match it was
at in the old text. The next `n` goes on from there if that line is on
screen, though the match may be somewhere else now. `Viewer::set_text` in
`src/tess/mod.rs` forgets the current match of the search being typed, but
not the one of `Prompt::before`. terdown's forgets both.

## "No matches" in tess stays after a pipe brings one

Type a search in tess that finds nothing yet, while a pipe is still
bringing text. When the text comes that has a match, the match is marked,
but the bar still says "No matches", and Enter says "Not found". The next
key in the prompt, or `n`, finds it. `Prompt::note` in `src/tess/mod.rs`
is what the search found when the last key was typed, and new text
doesn't change it.

## A small file can show without colors in tess for a moment

tess lexes a text of up to 1 MiB before it draws it, so that it never
shows plain. But if a large file is replaced with a small one while the
large one is being lexed in the background, the small one shows plain
until that's done. `Viewer::lex` in `src/tess/mod.rs` does nothing while
`lexing` is set, whatever the size of the text.

## tess blames standard output when it can't read a pipe

With standard output that isn't a terminal, tess copies its input there.
When reading the input fails, the error says "could not write to
standard output". `copy` in `src/tess/run.rs` gives every error of
`std::io::copy` that context, and those of reading are among them.

## Copying leaves out characters that take no columns

terdown and tess leave characters without a width, such as a zero-width
space (U+200B) or a bidi override, out of the text that a drag copies,
unless they're part of a letter. To see it, select a word with a
zero-width space in it. The `text` functions in `src/terdown/select.rs`
and `src/tess/select.rs` put the text together from `ui::text::cells`,
which skips what isn't drawn.

## Some reference checks keep an old corpus after an update

`dev/reference/run.sh` keeps its work directory between runs. The
`prepare` scripts of `fish`, `kotlin`, `lua`, `scala`, `swift` and `zig`
only copy the corpus there when there's no copy yet, whatever version
that copy is. After an update of the version in one of their
`Containerfile`s, the check goes on lexing the old files without saying
so.

To see it, run one of them, change which files its `Containerfile` puts
in the corpus, and run it again. It reports the same number of files.
The `prepare` scripts of `elisp` and `rust` avoid this by naming the copy
after the version.
