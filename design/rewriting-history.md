# Rewriting history

tergi can reword, squash, fix up, drop, edit and reorder commits, edit
what they contain and split them in two, either one at a time from the
history or several at once from the rebase planner. Most of it runs `git rebase
-i`, but git never opens an editor.
This document explains how that works and what tergi refuses to do.

The git side is in `src/git/rebase.rs`. The planner is in
`src/app/planner.rs`, and the commands that start each action are in
`run_cmd` in `src/app/cmd.rs`.

## Why `git rebase -i`

We could rewrite commits ourselves with gitoxide, but then hooks,
signing, `rebase.*` settings and the reflog would behave differently
from the command line. Running git keeps them the same. It also means a
rebase that stops on a conflict is an ordinary git rebase. The user can
finish it in tergi, or from a shell with `git rebase --continue`.

## A plan

Every rewrite starts as a `Plan`. That is a list of `Step`s, oldest
first, and a `base` commit to replay them onto. A `base` of `None` means
the range starts at the root commit, and the rebase runs with `--root`.

`plan_from(oldest)` makes a plan with every commit from `oldest` up to
HEAD, all set to `Pick`. It refuses in these cases:

- `oldest` is a merge commit.
- `oldest` isn't an ancestor of HEAD, so it isn't on the current branch.
- There is a merge commit anywhere in the range.

tergi doesn't try to recreate merges. `git rebase` would flatten them by
default, and `--rebase-merges` needs a todo list that this code doesn't
build.

## The todo list

`build_todo` writes the todo list for a plan. Most actions map straight
to a todo verb:

| Action | Todo lines |
| --- | --- |
| `Pick` | `pick <id>` |
| `Drop` | `drop <id>` |
| `Edit` | `edit <id>` |
| `Fixup` | `fixup <id>` |
| `Reword(msg)` | `pick <id>`, then `exec git commit --amend … -F <file>` |
| `Squash(msg)` | `fixup <id>`, then `exec git commit --amend … -F <file>` |

Git's own `reword` and `squash` verbs open an editor for the message, and
we don't want git to take over the terminal. So a reword picks the commit
and then amends it with the new message, which we wrote to a file in
`.git/tergi/`. A squash melds the commit in with `fixup`, which keeps the
older commit's message, and then amends it with the combined message.

The amend runs with these options:

- `--allow-empty`, so rewording an empty commit works.
- `--no-verify`, because git doesn't run the commit hooks for the other
  commits it replays either.
- `--cleanup=whitespace`, so a message line that starts with `#`, such
  as `#42 Fix the crash`, isn't taken for a comment. `ops::commit` uses
  the same setting for the same reason.

The commits that git replays without our help need the same care. When
the user sets `commit.cleanup`, git cleans up the message of every
commit it replays, and with `strip` it removes lines like `#42 Fix the
crash` from commits that only moved.

We can't just turn cleanup off, though. When a rebase stops, git
prepares the next message with comments in it, and expects them to be
stripped. After a conflict it lists the files that conflicted. When the
user stages changes at an `edit` step and continues, git amends the
commit with its usual template. When a fixup conflicts, the message
starts as `# This is a combination of 2 commits.` with both messages
below. A user at the command line would see these in an editor, but
tergi's `GIT_EDITOR=true` accepts them as they are.

So every rebase that tergi starts, continues or skips runs with
`-c commit.cleanup=strip -c core.commentChar=<U+0001>`. Git strips its
comments, which now start with that control character, and leaves
lines that start with `#` alone. The cleanup also strips trailing
whitespace and extra blank lines from the messages of the commits that
git replays, which `git commit` would have done to them anyway.

A rebase that was started in a terminal, or by "Pull with rebase", has
written its comments with the user's own comment character, so they
have to change before git goes on with our settings:

- When a pick conflicted, the comments are a list of the conflicts at
  the end of `.git/rebase-merge/message`. `adopt_messages` takes the
  list out before it continues. It finds it by its shape rather than by
  the user's settings, because those may have changed, and a
  `core.commentChar` of `auto` names no character. At an `edit` step git
  adds no list, so one that is there belongs to the commit.
- When a fixup or squash conflicted, there are comments between the
  messages of its chain, in `message` and `message-squash`.
  `adopt_messages` gives them our comment character. Git always puts a
  space or a tab after it, so `#42 Fix the crash` stays a line of the
  message. But `# Heading` looks the same as git's comments, and is
  stripped with them, as it is without tergi.
- Until a chain ends, HEAD's message has these comments too. Skipping a
  fixup goes on from that message, so `strip_head` first takes them out.
  It makes the same commit again with the clean message, and puts its id
  in `rebase-merge/amend`, where git looks for the commit to amend.

The other way round, the user can go on in a terminal with a rebase that
tergi started. Git would then take our comments for text. So when a
rebase stops, `finish` calls `release_messages`. It takes the list of
conflicts out of `message`, and out of `MERGE_MSG`, which `git commit`
reads. In a chain of fixups the comments have to stay, because git counts
on them, so they get the user's comment character. That loses the
difference between them and lines such as `# Heading`, so the files as
they were are kept beside them, as `tergi-message` and
`tergi-message-squash`. When tergi continues or skips and nothing has
changed the messages since, `take_back_messages` puts those back.

`message-squash` can be left over from an earlier chain. The rebase only
stopped in a chain if `message` starts with the same line
(`chain_messages`).

Rebases that use git's apply backend need none of this, because `git am`
adds no comments to messages.

`build_todo` refuses plans that git can't finish, through `check`:

- The oldest step is a squash or a fixup. There is nothing before it to
  meld into.
- A reword or squash has a message that is empty after whitespace
  cleanup. `git commit` refuses an empty message, so the `exec` line
  would fail and stop the rebase partway.
- The plan starts at the root and drops every commit. A rebase with
  `--root` replays the commits onto an empty commit that git makes for
  the purpose. With nothing to replay, the branch would end up on that
  commit, because git can't leave a branch with no commits.

## The sequence editor

`run` writes the todo list to `.git/tergi/todo` and starts

```sh
git -c commit.cleanup=strip -c core.commentChar=<U+0001> rebase -i --autostash <base>
```

with `GIT_SEQUENCE_EDITOR` set to `terkit __seq-editor <our todo>`, with
terkit's full path. Git writes its own todo list and runs that command
with the list's path added. `main` sees `__seq-editor` before it picks
a tool (`terkit.md`), and calls `seq_editor_main`, which replaces git's
list with ours.

Git runs the editor and the `exec` lines with `sh -c`, so
`shell_quote` quotes the paths in both. It uses the `shlex` crate, and
works on bytes, because the repository and the terkit executable can
have paths that aren't UTF-8. For the same reason the todo list is
bytes, and `seq_editor_main` reads both lists as bytes. Git's list also
holds the commit subjects as they are, so they needn't be UTF-8
either.
Writing our own is easy to get subtly wrong. For example, bash expands
`{a,b}` even when it runs as `/bin/sh`, as it does on macOS. A todo line
can't hold a line break, so `build_todo` refuses when the path of the
message files has one.

Before it does, it checks that both lists name the same commits. Git's
list uses short ids, so it matches them by prefix. If they differ, the
branch moved after tergi made the plan. Then the editor fails, git
doesn't start the rebase, and the user sees why.

With `rebase.updateRefs`, git's list also has an `update-ref` line after
each commit that another branch is at, which moves the branch to the new
commit. `keep_ref_updates` copies these lines into our list. Each goes
after the same commit as in git's list, and after the fixups and `exec`
lines that belong to that commit, so the branch gets the finished one.
A branch at a commit that is dropped goes to the commit before it.

`Git` sets `GIT_EDITOR=true` on every command. So if git does want an
editor for something we didn't plan for, it gets an empty answer rather
than taking over the terminal.

`--autostash` stashes uncommitted changes before the rebase and applies
them again at the end. Without it, git would refuse to start when the
working tree isn't clean.

The message files have to stay while the rebase is stopped, because the
`exec` lines that read them haven't run yet. So `finish` deletes
`.git/tergi/` only once no rebase is in progress, and `abort_rebase`
deletes it too. A rebase that the user continues on the command line
leaves the folder behind until tergi's next rebase ends.

## How a rebase ends

A rebase can finish, or stop partway. It stops at an `edit` step, and on
a conflict. git exits with an error on a conflict, but that isn't a
failure from the user's point of view. So `finish` doesn't trust the
exit code alone. It looks at the repository afterwards with `state`. If
a rebase is still in progress, the outcome is `Stopped`, whatever git
returned. If not, git's result stands.

That only works if no rebase was in progress before we started. So
`ensure_idle` refuses to start while a rebase, merge, cherry-pick,
revert or `git am` is unfinished. Git would refuse too, but `finish`
would then see the old rebase and report that the new one stopped.

## The state banner

`state_in` reads the git directory to find out whether something is in
progress. It looks for `rebase-merge/` or `rebase-apply/`, and then for
`MERGE_HEAD`, `CHERRY_PICK_HEAD` and `REVERT_HEAD`. For a rebase it also
reads the branch name, the step and the commit it stopped at. These are
small files, so the app reads them while it handles an event, on every
refresh.

`git am` keeps its state in `rebase-apply/` too, as `git rebase --apply`
does. The file `applying` in it tells them apart, and the state is then
`Am`. When `git am` stops, it says why on stdout, and prints only advice
to stderr. tergi shows stderr when git fails, unless it's empty, so
`run_am` turns the advice off. That matters most without `-3`, when a
patch that doesn't apply changes nothing. Continuing fails until the
user stages something, and git's message says so. It also fails after
the user has committed the patch by hand. Then the patch has to be
skipped, and git's message suggests that too.

Git deletes `CHERRY_PICK_HEAD` or `REVERT_HEAD` when the user commits
the conflict without continuing. If more commits were to follow, they
are still in `sequencer/todo`, and the operation isn't over. So without
either ref, `sequence_in` reads that list. Its first line starts with
`pick` or `revert`, and names the commit that is already done. The state
is then `Sequence::Between`, with the number of commits after it, which
the banner shows. When the last commit is committed by hand, git deletes
the `sequencer` folder as well.

With the reftable format, git keeps the two refs in the tables rather
than in files. Only git can read those, so `picking_in_tables` asks it
when the refs load, and `Refs::picking` has the answer for `state_in`.

When the state isn't `Clean`, the banner shows it, with Continue, Skip
and Abort buttons. The git menu that `,` opens has the same three. Skip
is missing when `can_skip` says that there is nothing to skip: in a
merge, and in `Sequence::Between`, where git refuses it. Each button
runs `continue_op`, `skip_op` or `abort_op`, which call the matching git
command. Continue and Skip for a rebase go through `finish` again, so
they can stop once more.

Aborting usually takes the branch back to where the operation started.
But if HEAD isn't where git left it, as after committing by hand, git
only forgets the commits that are left, prints a warning and succeeds.
`abort_keeps_commits` compares HEAD with `sequencer/abort-safety`, or
`rebase-apply/abort-safety` for `git am`, as git does, so that the
question before aborting and the message after it say what happens to
the commits. Once the user continues, git counts the commit made by hand
as its own. Aborting at a later conflict undoes it too.

Skipping needs care with rewords and squashes. Each one is a `pick` or
`fixup` followed by the `exec` line that amends the message. If the
pick or fixup conflicts and the user skips it, git would still run the
`exec` line, and the new message would go to the commit before. So
`skip_rebase` first looks at the last line git did and the next one it
will do. If they are a pick or fixup and our `exec` line, it takes the
`exec` line out of `.git/rebase-merge/git-rebase-todo`. A user who
skips from the command line doesn't get this.

## Single-commit actions

The actions in the history menu each build a plan and change one step:

- `reword` amends HEAD directly when the commit is HEAD. It uses
  `--only`, so staged changes stay out of the commit. Otherwise it runs a
  plan from the commit with that step set to `Reword`.
- `single` sets one step to `Fixup`, `Drop` or `Edit`. A fixup melds the
  commit into its parent, so the plan starts at the parent.
- `move_commit` swaps the commit with the one above or below it. Moving
  it down needs the parent in the plan, so the plan starts there.
- `fixup_staged_into` commits the staged changes with
  `git commit --fixup=<target>`, then runs a plan from the target with
  that commit as a `Fixup` right after it. `--autosquash` would find the
  target by its subject. It misses a target that is a `fixup!` commit
  itself, and melds the other `fixup!` commits in the range too. If
  the rebase didn't start, it resets the fixup commit away, so the
  changes are staged again as they were. If the rebase stops, it writes
  the id of the fixup commit to `.git/rebase-merge/tergi-fixup`.
  Aborting goes back to that commit, so `abort_rebase` then resets it
  away too. Git deletes the folder when the rebase ends, so the file
  can't outlive the rebase it belongs to.

## Editing a commit's contents

`edit_contents` takes a commit off the branch with its changes staged,
and returns its message, which the app puts in the message box. For
HEAD that is `git reset --soft HEAD^`, which leaves the working tree
alone. It works the same while a rebase is stopped at an `edit` step
for HEAD, which `stopped_for_edit` tells from `rebase-merge/amend`. For
an older commit it first runs `single` with `Edit`, so that the rebase
stops at the commit, and resets from there. The root commit has no
parent to reset to. When it is HEAD on a branch, `update-ref -d` deletes
the branch instead, which leaves it with no commits and the changes
staged. Otherwise tergi refuses: an older root commit would need a
rebase, and a rebase detaches HEAD, which can't be deleted.

The returned `Editing` remembers the commit, its author and author date,
where HEAD has to be, and whether a rebase stopped for it. The app keeps
it in `App::editing`, and while it is set, the next commit goes through
`commit_edited` instead of `ops::commit`. That gives the commit the old
author through `GIT_AUTHOR_NAME`, `GIT_AUTHOR_EMAIL` and
`GIT_AUTHOR_DATE`. If HEAD isn't where the edit left it, something else
changed the branch, and the commit is an ordinary one.

After the commit, `commit_edited` continues the rebase if nothing is
left to commit, which `changes_left` checks. Changes to tracked files
count, and git wouldn't continue with them anyway. So do files that the
edited commit added and that are now untracked, because unstaging a new
file leaves it untracked, and the user may want to commit it separately.
Other untracked files don't count, since they may have been there all
along. If something is left, the edit goes on with HEAD at the new
commit, so that the next commit gets the author too, and continues the
rebase once it takes the rest. This is how the user splits a commit.

The edit ends when the commit finishes it, when the user continues,
skips or aborts from tergi, and when `read_repo_state` finds that the
rebase it stopped is over. The ops report the new `Editing` back by
sending a `ReadDone` event before they return, so it reaches the app
before their result does.

## Splitting a commit

`.S` splits a commit in two. The user picks some of its changes in the
detail pane, and they go into a new commit, either right before the
commit or right after it. The rest stay in the commit, with its message.
Both commits get the commit's author and author date. The committer and
the committer date are new, as they are after a rebase. The user only
writes the message of the new commit, which starts with the
`Co-authored-by` lines of the commit's message (`split::co_authors`),
below an empty line for the subject.

### The mode

`Cmd::SplitCommit` first runs `split::check` in the background, which
refuses what a rebase would: merges, commits that aren't on the current
branch or have a merge after them, and a repository in the middle of
something else. Then `App::start_split` sets `App::split` and shows the
commit as `Source::Split`. It only starts if the history still selects
the commit and no dialog, planner or editor has opened in the meantime.

While `App::split` is set:

- `Context::Split` gives the detail pane its own actions
  (`split_actions`): Space picks or unpicks what the cursor is on, `b`
  and `a` split out before or after, Esc stops, and the detail pane's
  movement and folding keys work as usual, except that `f` folds a file
  in place of Space.
- `run_cmd` refuses every command that `split::allows` doesn't list,
  with a message that says how to get out. The list has the commands
  that pick, finish or stop, move around the detail pane, or change how
  things are shown. `all_actions` leaves the others out, so they aren't
  in the help or the palette either.
- `show_source` ignores every source but the split commit, so a reload
  or a change of the history's selection can't take the pane away.
- The sidebar and the history are drawn faded, as the detail pane is
  when its contents are out of date. Clicks, right clicks and the
  scroll wheel do nothing there, and the mouse doesn't highlight them.
  Focus can't leave the detail pane.
- The pane leaves three rows at its top for a header, which names the
  commit and counts what is picked.

The split loads the commit with `commit::load_plain`, which passes
`--no-renames`. A rename then shows as a deleted file and an added one,
but every file has one path, so a patch of the picked lines applies to
one place, and the picks can be kept by path.

`app::split::Split` keeps the picks per path: whole files in one set,
and the picked changed lines of the other files in another, each line
as its kind and its number on its own side. Unlike its place in the
hunks, that stays the same when the diff loads again with another
number of context lines, or in full. Some files can only be picked as a
whole (`split::whole_only`): binary and too-large files, files without
hunks (a change of mode, say), type changes, and symlinks and
submodules, whose "lines" are a path and a commit. Text that isn't
UTF-8 can be picked by lines, because the commit's diff keeps each
line's bytes. A file with all its lines picked counts as a whole file
too.

The pane marks what is picked with ✓, and with ◦ for a file, a hunk or
a pair of lines that is partly picked. Picked lines get a tinted
background in the gutter.

`b` and `a` open the message editor in the detail pane, as for a
reword. They refuse if nothing is picked, or everything is. If the
user cancels the editor, `Split::message` keeps what they wrote, and
the editor starts with it next time. A message that is empty, or has
nothing but the prefilled co-authors, opens the editor again.

### The git side

`split::split` builds the first of the two commits' trees in a scratch
index, `.git/tergi/split-index`, so the user's index and working tree
stay as they are:

- Splitting out before, the first commit is the parent with the picked
  changes. The index starts as the parent's tree, or empty for a root
  commit, and the picked lines go in forward, as when staging them.
- Splitting out after, the first commit is the commit without them. The
  index starts as the commit's tree, and the picked lines go in in
  reverse, as when unstaging them.

Whole files go in with `update-index --index-info`, with the mode and
blob of the other side of the diff, or a zero mode to remove the file.
Picked lines go in with `ops::apply_lines_with`, which runs `git apply
--cached` with `GIT_INDEX_FILE` set. `write-tree` gives the tree. If
it is the tree that the first commit would have with nothing picked,
or with everything picked, tergi refuses.

The second of the two commits always has the commit's own tree. Both
are made with `git commit-tree`, with the author from `Author::env`.
The commit that keeps the message gets its bytes as `cat-file` prints
them, and the encoding that the commit's header names. The new message
goes through `git stripspace`, which keeps lines that start with `#`,
as committing from tergi does.

If the commit is HEAD, `update-ref` moves the branch to the second
commit, naming the old HEAD, so it fails if the branch moved. Otherwise
`rebase::run_onto` replays the commits after it onto the second commit
with `git rebase -i --autostash --onto`. The trees don't change, so
that can't conflict. When the operation is done, `After::EndSplit`
ends the mode. If it fails, the mode stays, with the picks and the
message, so the user can try again or stop.

## Messages for rewords and squashes

Reword and squash need a message first. `run_cmd` reads the current
message in the background and opens it in an editor, `App::edit`. For
a squash, the editor starts with the parent's message followed by this
one. The cursor starts at the end of the message. `.i` on the message
in the detail pane starts a reword with the cursor at the start instead
(`Cmd::EditMessage`), and `.a` is the same as `.r` in the history.

The editor isn't a dialog. It is drawn at the top of the detail pane,
where the commit's message would be, and `Detail::hide_message` leaves
the message out of the header below it. The rest of the commit stays in
view. While the editor is open it gets every key, and clicks outside it
do nothing, as they do around a dialog. Ctrl+Enter saves and Esc
cancels. The hint bar shows both, and they can be clicked.

The editor belongs to the commit that the detail pane showed when the
command ran, which `MessageEdit::commit` remembers. It only opens if the
pane still shows that commit when git answers, and no dialog or planner
has opened, because otherwise the user has moved on. If the pane moves
to another commit while the editor is open, `show_source` closes it and
says so. That happens when the commit leaves the history, for example
because something outside tergi rewrote the branch.

## Several commits

The history can select several commits. `History` keeps them in two
parts. `picked` holds commits selected one at a time, with Space or Ctrl
and a click. `anchor` is where a range started, with `v`, Shift and an
arrow key, or Shift and a click. The range runs from there to the
selected row, and follows it as it moves. The selection is both
together, so a range adds to the commits picked before it. Space while
a range runs keeps it: its commits go into `picked` and the anchor
goes, so that moving no longer changes the selection. `v` while a range
runs cancels it instead. Ctrl with a click keeps the range before it
adds or takes out the commit. Esc and a plain click clear both parts.

Like the selected row, the anchor and the picked commits are commit
ids, so a reload can't move them to other commits. When the walk ends
without finding one, usually because a rebase rewrote it, it leaves the
selection. Otherwise it would come back if the commit came back, for
example after an abort.

While some commits are selected, `marked_actions` replaces the actions
for one commit. They act on the selection, not on the selected row,
which can be outside it. Each command carries the selected ids, newest
first, in the order of the history. The detail pane shows the changes
from the oldest of them to the newest, which `diffs.md` describes.

- Drop, fixup and squash go through `several`. It finds the oldest of
  the commits with `git merge-base --octopus`, which gives back one of
  them only if all the others descend from it. Then it makes a plan from
  that commit and checks that every selected commit is in it, so that
  they are all on the current branch.
- `apply_to_several` sets the steps. A drop drops each commit. A fixup
  or squash melds the others into the oldest, which keeps its place. A
  squash puts its message on the newest commit, so that git amends the
  message once everything is melded in. When other commits are between
  the selected ones, the selected ones move down to the oldest, in
  their order, and the others keep theirs, as `--autosquash` would move
  them. Moving them can make the rebase stop with conflicts, which the
  usual banner handles.
- The message editor for a squash starts with the messages of all the
  commits, oldest first.
- Cherry-pick and revert pass all the commits to one git command, which
  applies them in the order given. Cherry-picks go oldest first, and
  reverts newest first.

The selection ends when one of these commands runs. Cancelling the
squash message or the question before a drop keeps it.

## The planner

The planner (`i` in the history) edits a whole plan before running it.
`Planner::new` takes a plan from `plan_from` and shows the rows newest
first, like the history. `to_plan` turns them back, oldest first.

Each row has a `PlanAction` and, for reword and squash, a message.
Choosing reword or squash asks for the message right away. The planner
fills the screen, so there is no detail pane to edit the message in, and
it asks in a dialog instead. `planner_set`
reads the commit's message in the background. For a squash, it puts the
message of the row below first, using the message already written for
that row if there is one. When the read comes back, the row may have
moved. So the code finds the row again by its commit id, and only opens
the dialog if the row still wants a message. If another dialog opened in
the meantime, it sets the row back to `Pick`, as cancelling the dialog
would.

Changing a row's action drops its message, because a message written
for a reword doesn't fit a squash.

`to_plan` checks what a reorder can break:

- A reword or squash row without a message, or with a blank one.
- A squash or fixup at the bottom, with nothing below it.
- A squash or fixup on top of a dropped commit.

It also runs `check`, so the planner refuses everything that
`build_todo` would refuse, and stays open to show why.

Enter runs the plan with `rebase::run` through `spawn_op`, and the
planner closes. While another operation runs, it stays open instead.

## Tests

`tests/rebase.rs` runs each action against a scratch repository with
four commits. It covers rewording HEAD, an older commit and the root
commit, message lines that start with `#`, drop, fixup, squash, moves,
edit with continue, editing the contents of HEAD, an older commit, the
root commit and HEAD at an `edit` stop, splitting a commit that way, an
edit that ends because HEAD moved, a planner-style plan, autostash, a conflict that
stops and aborts, skipping a reword that conflicts, amending staged
changes into an older commit, also among other `fixup!` commits, and
aborting that, moving other branches with `rebase.updateRefs`, refusing
merges in the range, and refusing to start during another rebase. It also drops,
fixes up and squashes several commits, also ones with others between
them, and checks that `several` refuses a single commit to meld and
commits off the branch.
`reword_where_paths_are_not_utf8` rewords and squashes in a repository
whose path isn't UTF-8, with tergi run from a folder whose name isn't
UTF-8 either.
`continuing_a_rebase_from_a_terminal_strips_only_gits_comments`,
`continuing_an_edit_step_keeps_the_message` and
`goes_on_with_a_chain_of_fixups_from_a_terminal` go on with rebases that
plain git started, with various settings for comments and cleanup.
`continues_a_pull_that_stopped_to_rebase` in `tests/ui.rs` does the same
for "Pull with rebase".
`a_terminal_can_continue_a_rebase_that_tergi_started` and
`a_terminal_can_continue_a_chain_of_fixups_that_tergi_started` go the
other way, and
`continuing_a_chain_of_fixups_keeps_lines_that_look_like_comments`
checks that tergi gets the messages back as they were. In
`tests/sequencer.rs`, `stops_in_a_reftable_repository` and
`the_banner_shows_a_pick_in_a_reftable_repository` cover picks that
only the tables know about.
`message_files_are_removed_when_the_rebase_ends` checks that the message
files stay while the rebase is stopped and go away when it ends.

`tests/rebase_props.rs` is a property test. It makes a straight history
in which each commit adds its own file, so nothing can conflict. Then it
moves planner rows around at random, gives them random actions and
messages, and runs the plan with the real git. A model works out which
commits should come out, with which messages and files, and which plans
the planner must refuse. The messages have `#` lines, blank lines,
quotes and non-ASCII text.

`tests/rebase_stop_props.rs` covers rebases that stop. Most of its
commits change one of three lines in a shared file, so reordering,
dropping and melding them can conflict. It starts each rebase through
the planner, one of the single-commit actions, or `several` on some
of the commits, which needn't follow one another. At a conflict it takes
a side with `take_side`, edits the file, skips or aborts. At an `edit`
step it continues, amends the commit, skips or aborts. A model replays
the todo list with a three-way merge of each line and file. It says
where the rebase stops, what `state_in` reports there, and which
commits and messages come out. After an abort, the branch, index and
working tree must be as they were before, including uncommitted changes
that `--autostash` put away.

`src/app/planner.rs` has unit tests for the row order and the oldest
commit check. Its property test checks that moves only reorder the
rows, and that `build_todo` accepts every plan that `to_plan` accepts. In `tests/ui.rs`,
`the_planner_asks_for_a_message_after_its_row_moves` and
`a_reword_without_its_dialog_goes_back_to_pick` cover the planner's
dialogs. `edits_the_message_where_the_commit_shows_it` and
`the_message_editor_closes_when_its_commit_goes_away` cover the message
editor in the detail pane, and
`rewords_a_commit_and_runs_a_plan` runs the whole flow from the keyboard,
and `edits_the_contents_of_a_commit` does the same for `.E`.
`aborting_ends_an_edit_of_the_contents` checks that the edit ends with
its rebase.
`splits_picked_changes_out_before_a_commit` and
`splits_picked_changes_out_after_a_commit` split a commit from the
keyboard, picking files and hunks, and check the co-authors in the
message and the authors of both commits.
`splitting_keeps_to_the_detail_pane` checks that the other panes take
no clicks or focus while splitting, and that Esc asks first when
something is picked.

`tests/split.rs` runs `split::split` itself: picked lines and whole
files before an older commit and after HEAD, added and deleted files
split by lines, modes, the root commit, picks that change nothing or
everything, merges and commits off the branch, and messages with `#`
lines and a non-UTF-8 encoding. `tests/ui_props.rs` has a step that
starts a split, so its random sessions pick, split and stop too.
`squashes_commits_selected_with_v`,
`selects_commits_with_shift_and_the_mouse`,
`selects_commits_apart_with_space_and_ctrl` and
`squashes_commits_apart` cover selecting several commits.

The tests set `repo.exe` to `CARGO_BIN_EXE_terkit`, because during a test
the current executable is the test runner, not terkit.

## Known gaps

- Ranges with merge commits are refused.
- Moving a commit with Ctrl+J or Ctrl+K runs a whole rebase for one
  step. The planner is the way to make several moves at once.
- Splitting shows a renamed file as a deleted file and an added one.
  Picking one of them without the other splits the rename in two.
- Splitting keeps the author date, but not the committer date.
