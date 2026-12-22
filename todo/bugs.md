# To fix

Known problems that nobody has fixed yet.

## Working tree texts skip git's clean filters

`read_text` in `src/git/workdir.rs` says it reads a file "as git would
store it", but it reads the raw bytes. It doesn't apply `core.autocrlf`,
the `text` and `eol` attributes, `working-tree-encoding`, `ident` or
filter drivers such as git-lfs. `git diff` compares the index with the
filtered file, so the new side of an unstaged diff and its text can
disagree. Only what the detail pane shows goes wrong. Staging and
discarding apply git's hunks, not the text.

With `core.autocrlf = input` and a file with CRLF line endings, every
line of the text ends in a carriage return, but the index lines don't.
The same happens with `text eol=crlf`. `view` in `src/git/context.rs`
then finds no lines that both sides share, so the edges of the file's
unstaged hunks can't move out past git's context. `K` and Ctrl+J say
that there are no more lines. Highlighting checks each line against the
diff and allows the extra carriage return, so the colors are right.
Other filters break more:

- With `working-tree-encoding = UTF-16LE`, the file on disk has NUL
  bytes, so `read_worktree` calls it binary and the new side has no
  text. Added lines get no colors. An untracked file like that shows up
  as binary, though `git add` would store text.
- A clean filter that adds or drops lines puts every line after that
  at the wrong number in the text. With git-lfs, the index holds a
  pointer, so no line matches. Added lines get no colors, and no edge
  moves out.
- With `ident`, the `$Id$` line differs, and no edge moves out past it.

The pane never shows wrong text. `view` shows a line between git's
hunks only when both texts have it, and that line is the same on both
sides of a gap.

To see it, set `core.autocrlf` to `input`, commit a file of 30 lines
with LF line endings, then write it back with CRLF line endings and
lines 5 and 15 changed. Put the cursor on the first hunk's header and
press `K`.

## Staging part of an untracked file skips git's clean filters

`read_worktree` in `src/git/workdir.rs` reads untracked files raw, and
`diff_untracked` makes their diff, which adds every line, from those
bytes. Staging the whole file runs `git add`, which applies
`core.autocrlf`, the `text` and `eol` attributes, `ident` and filter
drivers such as git-lfs. Staging a hunk or some lines of it goes
through `ops::apply_lines` instead. That feeds `git apply --cached` a
patch made of the raw lines, and git stores them as they are. So the
index gets contents that `git add` would never store:

- With `core.autocrlf` set to `input` or `true`, the lines keep their
  carriage returns. Git leaves alone the carriage returns of a file
  that has them in the index, so `git status` shows nothing wrong, and
  the next commit has CRLF line endings. With `text eol=lf`, the file
  shows up again in the unstaged changes, with every line changed.
- With git-lfs, the index gets the file's contents instead of a
  pointer. Once committed, the file is in git's own history, and
  `git lfs ls-files` doesn't list it.
- A clean filter that takes secrets out of a file doesn't run, so the
  secret is staged. The unstaged changes then show the filter taking it
  out.

Binary files are safe, because they can only be staged whole.

To see it, run `git config filter.scrub.clean 'sed s/hunter2/REDACTED/'`,
commit `*.env filter=scrub` in `.gitattributes`, and write an untracked
`a.env` with a line `password=hunter2`. Press Space on the hunk header
of `a.env`. `git show :a.env` has `hunter2`. Pressing Space on the
file's own row stores `REDACTED`.

## Working directory diffs run textconv drivers

`git diff` runs the textconv driver of a file whose `diff` attribute
names one, such as `diff.num.textconv = cat -n`. The `DIFF` arguments in
`src/git/workdir.rs` don't pass `--no-textconv`, so the staged and
unstaged diffs show the converted text, not the file's lines. A patch
for line staging is built from those lines, so `git apply` can't apply
it. The lines also don't match the blobs that `read_blobs` reads, so
they get no colors. We checked what `git diff` prints, but haven't
tried staging such a line in tergi.

To see it, add `*.txt diff=num` to `.gitattributes`, set
`git config diff.num.textconv "cat -n"`, commit a `.txt` file and change
one of its lines. `git diff` shows each line with a number in front.
Commit diffs come from `git diff-tree` and imara-diff, which don't run
textconv, so they aren't affected.

## Commit diffs and untracked files ignore the `diff` attribute

A file that `.gitattributes` marks `binary` or `-diff`, such as a lock
file, shows up as binary in the staged and unstaged lists, because
those come from `git diff`. A commit's diff and an untracked file show
its lines anyway. `files_of` in `src/git/commit.rs` and `read_worktree`
in `src/git/workdir.rs` decide by a NUL byte alone, and never look at
attributes. So the same file is a "Binary file" while it's staged,
but shows every line once it's committed, where `git show` says
`Binary files ... differ`. The other way round, a file with a NUL byte
that the `diff` attribute marks as text has lines in `git diff`, and
in tergi's staged and unstaged lists, but is binary in a commit's
diff.

To see it, commit `*.lock -diff` in `.gitattributes`, commit a change
to `a.lock`, and look at that commit. Its lines show, while the same
change, unstaged, shows "Binary file".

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
