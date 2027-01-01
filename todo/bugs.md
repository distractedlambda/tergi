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

## With `log.showSignature`, signature checks end up in messages and names

With `log.showSignature=true`, `git log` prints the result of checking a
commit's signature before the commit, on standard output. tergi reads a
commit's message with `git log -1`, so the message starts with text such
as "Good signature from ...", or "No signature" for SSH signatures
without an allowed signers file. Rewording, squashing or amending the
commit puts that text in the new message. Editing or splitting the
commit also puts it in the author's name.

To see it, set `log.showSignature` to `true` and reword a signed commit,
or edit its contents with `.E` and commit it again.

`commit_message` in `src/git/ops.rs` and `Author::of` in
`src/git/rebase.rs` run `git log` without `--no-show-signature`, which
the history walk in `src/git/log.rs` passes.

## `# Conflicts:` lines stay in the message after a rebase tergi didn't start

When a pick of a rebase conflicts, git prepares a message that ends with
the conflicting files in comment lines. Continuing in tergi a rebase
that was started in a terminal, or by tergi's own "Pull with rebase",
commits those lines as part of the message:

```
Change a

# Conflicts:
#	a.txt
```

To see it, run `git rebase` in a terminal so that it stops at a
conflict, resolve and stage the file, and continue in tergi.

`continue_rebase` in `src/git/rebase.rs` passes the settings in
`REBASE`, which make `\x01` the comment character. That's right for a
rebase that was started with the same settings, but here git wrote the
comments with `#`.

## Committing a conflicted cherry-pick by hand drops the picks after it

Cherry-picking several commits stops when one of them conflicts. When
the user resolves it and commits from the message box instead of
continuing, git deletes `CHERRY_PICK_HEAD`, but the commits that are
left to pick stay in `.git/sequencer`. tergi then shows no operation in
progress, and offers neither to continue nor to abort. The commits that
are left are never picked, and nothing says so. `git status` still says
that a cherry-pick is in progress. Reverting several commits should have
the same problem, since git handles it the same way.

To see it, pick three commits where the second one conflicts, resolve
it, stage it and commit it with a message.

`state_in` in `src/git/rebase.rs` only looks for `CHERRY_PICK_HEAD` and
`REVERT_HEAD`, and not for `sequencer/todo`.

## Amending staged changes into a commit mixes up `fixup!` commits

`fixup_staged_into` in `src/git/rebase.rs` commits the staged changes
with `git commit --fixup` and lets `git rebase --autosquash` put them in
place. That goes wrong when there are other `fixup!` commits around:

- When the target's own subject starts with `fixup! `, git doesn't find
  the target. The staged changes stay behind as a commit of their own
  at the top, called `fixup! fixup! ...`, and tergi reports success.
- Any other `fixup!` or `squash!` commits after the target are squashed
  into their targets too, though the user didn't ask for that.

To see the first, make the commits `two`, `fixup! two` and `four`, stage
a change, and amend it into `fixup! two`. To see the second, make the
commits `two`, `three` and `fixup! three`, and amend a staged change
into `two`. `fixup! three` is gone afterwards.

## A branch with the same name as a tag isn't the one that's used

When a branch and a tag have the same name, the actions on the branch in
the sidebar pass git the bare name, which git reads as the tag:

- "Merge into ..." merges the tag's commit, and "Rebase ... onto this"
  rebases onto it. Both report success.
- "New branch from here" fails with `ambiguous object name`.
- "Delete on remote" fails with `dst refspec ... matches more than one`
  when the remote has both.

To see it, make a tag `v1` on an old commit and a branch `v1` with a new
one, and merge the branch `v1` from the sidebar. Nothing is merged.

`branch_actions` and `remote_branch_actions` in `src/app/cmd.rs` make
these commands from the short names. Full names such as `refs/heads/v1`
would be exact.

## A rebase plan or a message is lost if another operation is running

Only one operation runs at a time, and starting another only shows
"Please wait". But the planner and the message editor have closed by
then. Pressing Enter in the planner during a fetch throws the whole plan
away, and submitting a reworded message throws the message away. The
input boxes, such as the one for a new branch, lose their text in the
same way.

To see it, start a slow fetch, open the planner with `i`, change some
rows and press Enter.

`planner_start` in `src/app/planner.rs` clears `App::planner` before
`spawn_op` refuses, and `submit_edit` in `src/app/cmd.rs` closes the
editor before `submit_input` gets there.

## Text typed in the message box while a commit runs is lost

The message box keeps its text until the commit is done, and it can be
edited in the meantime. When the commit finishes, the box is emptied,
including whatever was typed since. With a slow `pre-commit` hook that
can be a good part of the next message.

To see it, add a `pre-commit` hook that sleeps for a few seconds, commit
from the message box, go back to it and type.

`on_op_done` in `src/app/mod.rs` handles `After::ClearMessage` by
clearing the box, without checking that it still holds the message that
was committed.

## The selected row of the planner can be just below the last one shown

In a plan with more rows than fit, moving down with `j` puts the
selected row one below the last row on the screen. It only shows after
moving back up.

To see it, open the planner with `i` on a commit that is 60 commits back
and hold `j`.

`layout` in `src/ui/draw.rs` scrolls as if the planner showed
`height - 4` rows, but `draw_planner` only draws `height - 5`.

## The wheel can't scroll the planner or a long menu past the selection

The mouse wheel does nothing in the planner while the selected row is at
the top, and otherwise it only scrolls until the selected row is at the
edge. Menus do the same, so the `?` help can't be scrolled with the
wheel in a short window.

To see it, open the planner with more rows than fit and turn the wheel.

`scroll_at` in `src/app/input.rs` changes the `scroll` of the planner or
the menu, but the next frame sets it back so that the selected row
shows. The lists in the fetch and push dialogs are scrolled by the same
code.

## Changes in a worktree inside its bare repository's folder go unnoticed

Some people keep their worktrees inside the folder of a bare repository,
such as `repo.git/main`. tergi doesn't notice any changes to the files of
such a worktree until something else makes it refresh.

To see it, run `git init --bare repo.git`, add a worktree with
`git -C repo.git worktree add --orphan -b main main`, start tergi in
`repo.git/main` and write a file there from another terminal.

`classify` in `src/watch.rs` checks whether a path is in the git
directory or the common directory before it checks the working tree. The
common directory is `repo.git` here, so every file of the worktree looks
like a file of git's that doesn't matter.

## The detail pane keeps showing a picked commit that is gone

When a single commit is picked with Space, the detail pane shows it
wherever the cursor is. If that commit is then rewritten outside tergi,
the pick goes away, but the detail pane goes on showing the old commit
instead of the one under the cursor.

To see it, pick HEAD with Space, move down twice, and run
`git commit --amend -m new` in another terminal.

`on_history` in `src/app/mod.rs` drops the pick from `History::picked`,
but it only loads what's selected again when the pane was comparing two
commits.

## The planner's menu opens away from the selected row

`.` in the planner opens the menu of the selected row somewhere else,
usually near the top. `open_context_menu` in `src/app/cmd.rs` places the
menu by the pane that has the focus, which is the history or the detail
pane under the planner, and has no case for the planner itself.

## The sidebar keeps the focus when a narrow window hides it

The sidebar hides itself when the window is less than 100 columns wide.
If it had the focus, it keeps it, so the keys go to a pane that isn't on
the screen: `j` moves its selection, and the hint bar and `.` offer
actions on a branch that can't be seen.

To see it, press `1` in a wide window and make the window narrower.

`App::sidebar_shown` in `src/app/mod.rs` goes by the window's width, but
nothing moves the focus when that changes. Hiding the sidebar with
Ctrl+B does move it.

## A failed walk of the history isn't tried again

When `git log` fails, the history shows the error and stays as it is.
Refreshing doesn't run it again, even once the cause is gone. Only a
change to a ref, or to which branches are hidden, does.

To see it, move the object of an old commit out of `.git/objects`, start
tergi, put the object back and refresh.

`update_tips` in `src/app/mod.rs` only starts a walk when the tips or
HEAD differ from those of the last walk, whether or not it
succeeded.

## A `git am` in progress is shown as a rebase

When `git am` stops at a patch that doesn't apply, tergi says that a
rebase is in progress. Aborting it fails with "It looks like 'git am' is
in progress. Cannot rebase.", and continuing reports that the rebase
stopped again, though nothing ran.

To see it, run `git am` on a patch that conflicts and start tergi.

Both commands keep their state in `.git/rebase-apply`. `state_in` in
`src/git/rebase.rs` doesn't check for the file `applying` in it, which
only `git am` makes.

## The command palette draws over its frame in a short window

In a window with fewer than about 22 rows, the palette's list goes on
over its bottom border and the hint bar below. The rows after that are
off the screen, and the selection can move to them.

To see it, press Ctrl+P in a window with 18 rows.

The palette in `src/ui/draw.rs` shows up to 16 rows (`list_h`). The
height of its frame is limited to the window's, but `list_h` isn't.

## A chain of folders takes several presses to open in terdown

The tree shows folders that hold nothing but another folder as one row,
such as `a/b/c`. After `Z` folds everything, that row only says `a`.
Opening it shows `a/b`, still closed, then `a/b/c`, still closed, and
only the third press shows the files.

To see it, open a folder whose only Markdown file is `a/b/c/x.md`, and
press `Z` and then Enter.

`Z` folds each folder of the chain, and `push_rows` in
`src/terdown/tree.rs` ends a row at the first folder that is folded.

## terdown doesn't go to a match that comes while a search is typed

When the file changes while a search is being typed, and the new text
has the first match, terdown counts the match but doesn't scroll to it.
Enter then ends the search without going there either.

To see it, search for a word that isn't in the document, and before
pressing Enter, add the word at the end of the file.

`Viewer::set_text` in `src/terdown/mod.rs` forgets the current match and
finds the matches again, but doesn't go to one. tess had the same bug,
and now handles it with `find_typed`.

## A byte order mark hides the first heading in terdown

In a document that starts with a UTF-8 byte order mark, as some Windows
editors write, a heading on the first line is drawn as a paragraph that
starts with `#`, without a heading's color, and the keys that go to
headings skip it. Front matter isn't recognized either, and comes out as
a paragraph or a heading.

To see it, run `printf '\357\273\277# Title\n' | terdown`.

`text` in `src/terdown/run.rs` leaves the mark in the text, and
pulldown-cmark doesn't skip it.

## Empty list items aren't drawn

In a commit message or a document, a list item with nothing in it, such
as a line with only `-`, isn't shown at all. In a numbered list, its
number is missing.

To see it, open a document with `- a`, `-` and `- b` on its lines in
terdown. It shows two items.

In `src/ui/markdown.rs`, an item's marker is drawn with the item's first
line, and an empty item has no lines.

## terdown reads `%+5` in a link as a character

A `%` in a link stands for a byte when two hex digits follow it. terdown
also takes a `+` and one digit, so a link to `100%+1.md` looks for a file
with the byte 1 in its name instead of `100%+1.md`.

`decode_bytes` in `src/terdown/link.rs` reads the digits with
`u8::from_str_radix`, which allows a sign.
