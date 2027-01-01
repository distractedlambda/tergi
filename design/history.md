# History and the commit graph

The middle pane lists every commit reachable from a ref, newest first,
with a graph of how they connect. This document explains where the list
comes from, how the graph is laid out, and how the selection survives a
reload.

The refs are read in `src/git/refs.rs`. The walk is in `src/git/log.rs`
and the graph layout in `src/git/graph.rs`. The app's side is
`start_history_walk` and `on_history` in `src/app/mod.rs`, and
`draw_history` in `src/ui/draw.rs`. Hidden branches and stashes are
saved by `src/state.rs`.

## Refs

`Refs::load` asks git for the branches, remote branches and tags with
one `git for-each-ref`. It reads the target of each ref, the commit an
annotated tag points at, the upstream with its ahead and behind counts,
and which branch is checked out. Then it lists the remotes and the
stashes and resolves HEAD. A remote's `HEAD` ref is left out, because it
only repeats one of the remote's branches.

Remote names can hold slashes, so `refs/remotes/a/b/main` can be branch
`main` of remote `a/b` or branch `b/main` of remote `a`. `split_remote`
picks the longest remote whose name is a folder of the ref. That assumes
each remote keeps its branches in a folder with its own name, which is
what `git remote add` sets up. A ref that isn't under any remote, for
example one left over from a removed remote, goes under its first folder.
That folder gets added to the remotes, so that the ref still shows up in
the sidebar.

Each stash in the sidebar keeps its commit id, not its `stash@{n}` name.
Pushing a stash renumbers all the others, and dropping one renumbers the
ones after it. Either can happen outside tergi between loading the list
and acting on it. So applying, popping or dropping a stash goes through
`stash_ref` in `git/ops.rs`. It finds the stash's current number in `git
stash list` just before running git, and fails if the stash is gone.

From the refs the app makes two things:

- `labels`, the names drawn next to each commit in the history and in
  the commit details.
- `tips`, the commits the walk starts from. These are HEAD, every
  branch, every remote branch and every tag, without duplicates.

The walk starts from the stashes too, but it treats them apart from
the tips, as the section on stashes below explains. Stashes get labels
like `stash@{0}`.

Both leave out the branches the user has hidden, as the next section
explains.

`update_tips` only starts a new walk when HEAD or the set of tips or
stashes changed, or when there hasn't been a walk yet. For example,
creating a branch where another ref already points changes no tips.
Then the history stays as it is and only the labels change. Checking
out another branch often changes no tips either, but it moves HEAD, and
the graph is laid out around HEAD.

It also starts one when the last walk failed, so every refresh of the
refs tries again, whether the user asked for it or not. That can't turn
into a loop, because each refresh leads to one more walk at most, and a
failed `git log` writes nothing that the watcher reports. A refresh
doesn't start a running walk over. But if that walk then fails, it may
have read git's files before the refresh, so one more walk follows it
(`History::try_again`).

## Hidden branches

The user can hide local and remote branches from the history.
`App::hidden` holds their full names, such as `refs/heads/side` or
`refs/remotes/origin/side`. Full names keep a local branch apart from a
remote branch with the same short name. `Refs::tips` and `Refs::labels`
skip the hidden ones, so their commits only show up if something else
leads to them. HEAD is always a tip, and the checked out branch always
shows, even if its name is in the set. Hiding or showing a branch runs
`update_tips`, which walks the history again if the tips changed.

Names stay in the set after their branch is gone. A remote branch that
`fetch --prune` removes and a later fetch brings back should still be
hidden.

Stashes can be hidden too. A stash's name, such as `stash@{1}`, belongs
to a different stash after every push or drop, so the app keeps hidden
stashes by commit id instead. `App::hidden` is a `Hidden` with both
sets. `Refs::stash_tips` and `Refs::labels` skip the hidden stashes,
which leaves the commits that hold their staged changes and untracked
files out of the walk as well. Like branch names, the ids stay after
their stash is dropped. `git stash store` can bring a dropped stash
back with the same id, and then it should still be hidden.

### Saving them

The sets are saved per repository in a redb database, in
`state.redb` under the user's data folder (`src/state.rs`). Branches and
stashes have a table each. The repository is known by the canonical
path of its common git folder, so linked worktrees share the sets.

redb lets only one process open a database file at a time, and the user
may run several copies of tergi. So we open the file for each read or
write and close it right after. If another process has it open, we try
again for up to two seconds.

The app reads the sets once, in `App::start`, before the first refs load.
The first walk then leaves the hidden branches and stashes out from the
start, and the history doesn't fill in and then shrink.

Changes go to a background task over a channel, in order, and the task
writes each batch in one transaction. It writes only the change, a
single insert or removal, rather than the whole set. Two copies of
tergi on the same repository then keep each other's changes, although
each only sees the other's on its next start. Before the program exits,
`App::finish_saving` waits up to three seconds for the task to finish, so
a branch hidden just before quitting stays hidden.

The same database holds the folded files of the detail pane, which
`diffs.md` describes.

## The walk

`log::walk` runs in a background task. It runs
`git log --topo-order --stdin` and writes the tips to its stdin, because
a repository can have more tags than fit on a command line. It reads
the output as git prints it. With a commit-graph file, git starts
printing right away. Without one, it has to read the whole history
before it can print the first commit in topological order. For git.git,
with about 86,000 commits, that takes about 0.4 seconds, and the whole
walk about half a second.

Some tags point at trees or blobs rather than commits. git.git has one
for a GPG key, for example. Git skips those tips.

The format asks for each commit's id, parents, author name, email,
date and whole message, with a NUL after each field. The name and email
use `%aN` and `%aE`, which go through `.mailmap`, so they come out as
`git log` shows them. Loading a commit does the same for the author and
the committer. `-z` ends each
commit with a NUL too. We read the dates with `--date=raw`, which gives
seconds and a time zone. The summary is the first line of the message
that isn't blank, without the spaces around it. That differs from git's
`%s`, which joins the lines of the first paragraph. Asking for the whole
message rather than `%s` costs no measurable time.

The walk turns off notes, which would add other text to the output.
`Git::base_command` already turns off `log.showSignature`, and asks for
messages in UTF-8.

Commits go back to the app in `Batch`es over the event channel. The
first batch has 200 commits, so the first screen appears quickly. Later
batches have 5,000. The graph row for each commit is worked out in the
same task, as part of the walk. That takes about a microsecond for each
commit, so it doesn't need a blocking thread.

### Stashes

A stash is a merge commit. Its first parent is the commit it was made
on. Its second parent is a commit that holds the staged changes, and a
stash made with `--include-untracked` has a third, a root commit with
the untracked files. Drawing all of that would add two commits and a
line or two to the graph for every stash, and none of them mean much to
the user. So the history shows a stash as a commit with only its first
parent, on top of the commit it was made on.

`log::walk` gives git the stash commits along with the tips. When a
stash comes by, it keeps the first parent and puts the others in a set
of commits to leave out. When one of those comes by, the walk leaves it
out if nothing it has shown leads to it. Git lists a commit only after
all of its children, so by then every commit that has it as a parent has
been through the walk. If one of them was shown, a lane of the graph
waits for the commit (`GraphBuilder::waits_for`), and it stays. A tip
always stays too. The parents of a commit that is left out go into the
set as well.

A stash that a branch or tag points at is shown whole, like any other
tip. That only happens if someone points one there by hand.

The history and the sidebar offer the same actions on a stash: apply,
pop and drop. The rewriting actions don't apply to it, and selecting
several commits that include a stash turns them off, since git would
rebase it as the merge that it is. The commit details still show all of
its parents, as git has them.

### Replacing a walk

A new walk can start while an old one is still running, for example
after a fetch. Walks are numbered with `util::Generation`. The running
walk holds a clone of the counter. While it waits for git, it also
waits for `Generation::replaced`, so it stops as soon as a newer walk
starts. That matters without a commit-graph file, because git then
prints nothing until it has read the whole history. While git's output
is already there, the walk doesn't wait, so it also checks the counter
before each commit. Stopping kills its `git log`. `on_history` also
drops any
batch whose number isn't current, in case one was already on its way.

The old list stays on screen until the new walk has sent enough commits
to fill the pane where it is scrolled to, or is done. Usually the first
batch is enough. `replace_on_next` tells `on_history` to clear the list
at that point, and `held` keeps the batches that came before it.
Without the first, the history would flash empty on every refresh.
Without the second, a list scrolled past the first batch would jump up
to the end of that batch and stay there.

When a walk fails, the list stays as it is, with the error below its
last commit. With a commit-graph file, git may have printed many commits
before it got to the one it can't read. A walk that tries again with the
same tips (`History::retrying`) only replaces the list once it has more
commits than the list does, or is done. Otherwise the error, and the
commits after the first batch, would go away and come back with every
refresh.

## The graph

`GraphBuilder` lays out the graph one row at a time, in the order the
walk gives the commits. It keeps a list of lanes. Each active lane waits
for one particular commit to show up.

The leftmost lane starts out waiting for HEAD (`GraphBuilder::new`), as
if the working directory above the first row were a commit on top of
it. So HEAD is always in the leftmost lane, with a line up to the
working directory. Commits that git lists before HEAD, such as a branch
that is ahead of it, go to the right of that line. Otherwise they would
sit between the two, and the changes in the working directory would
look like they were on top of them. An unborn HEAD has no commit, so
then no lane is kept and the working directory has no line.

When a commit arrives:

1. It takes the leftmost lane that waits for it. If no lane does, it is
   a branch tip, and it takes the first free lane.
2. Any other lanes waiting for the same commit join it on this row and
   become free. This is where branches fork, read from top to bottom.
3. The first parent continues in the commit's own lane.
4. Each other parent joins a lane that already waits for it, or gets a
   new lane. This is where a merge draws a line out to the side.

A row is two cells per lane. The first cell is the lane itself, and the
second is the gap to its right that horizontal lines pass through. Each
cell holds direction bits (`UP`, `DOWN`, `LEFT`, `RIGHT` and `NODE`) and
a color index. `Cell::glyph` turns the bits into a box-drawing
character, such as `│`, `╭`, `┴` or `●`.

Here is a merge of a feature branch, as the tests draw it:

```text
●─╮ 5
│ ● 3
● │ 4
●─╯ 2
● 1
```

And here is a branch at 4 that is two commits ahead of HEAD at 2:

```text
│ ● 4
│ ● 3
●─╯ 2
● 1
```

### Colors

There are eight lane colors, and each theme supplies its own eight. A new
lane takes the next color in turn. A first parent keeps its child's
color, so a branch stays one color all the way down. Where a line from
another lane meets a lane that carries on past that row, the meeting
cell keeps the lane's own color. That way the lane doesn't change color
for one row where a branch forks off or merges in.

### Width

A row is cut off after 48 lanes (`MAX_LANES`). A graph that wide isn't
readable anyway, and the limit keeps memory bounded on huge
repositories. When drawing, the graph column is as wide as the widest
row on screen, up to a third of the pane. So a stretch of history with
one lane doesn't waste space because of a wide stretch elsewhere.

## The selection

Row 0 is the working directory, and row `i + 1` is `commits[i]`. The
selection is kept as a `Selected` value, which is either the working
directory or a commit id, not a row number. A reload can move rows
around, and a commit id still names the same commit afterwards.

`History::index` maps each loaded commit's id to its place in the list.
While the selected commit isn't loaded yet, for example early in a new
walk, keys move from `last_row`, the row the selection was last seen
in. When a batch brings the commit in, `on_history` updates `last_row`
and scrolls to it.

When the walk is done and the selected commit isn't there, it is
usually because a rebase rewrote it. Then `on_history` selects
whatever is in the same row now, which keeps the user near where they
were.

Clicking a parent in the commit details runs `jump_to`. If the parent is
loaded, it gets selected. If not, the detail pane shows it anyway, and
the status bar says it isn't in the history yet.

## Commits ahead of HEAD

The menu for a commit offers to fast-forward the current branch to it,
but only when the commit is ahead of `HEAD`: `HEAD` is one of its
ancestors and not the commit itself. `History::is_descendant` answers
this from the loaded list, without asking git, because the actions are
built for every frame. It follows parents from the commit, and only
through commits that come before `HEAD` in the list. The list is in
topological order, so a commit after `HEAD` can't lead back to it, and
the search never has to look past `HEAD`'s row. While the walk is still
loading, a parent that isn't loaded yet counts as a dead end, so the
answer can be no for a while.

Even so, a commit far above `HEAD` can mean a search through most of
the history. So the last answer is kept, keyed by the two commits, and
forgotten whenever a batch of the walk changes the list.

The menu also offers to rebase the current branch onto any commit but
`HEAD` itself. That is the same `RebaseOnto` command, on the same key,
`R`, as the branch menus use, holding the commit's hash instead of a
ref name, since `git rebase` takes any revision. It needs no check like
the one above: when the commit is already an ancestor, git reports the
branch as up to date and changes nothing. With a detached `HEAD`, there
is no branch, so it isn't offered.

## Drawing

`draw_history` only draws the entries that are visible, so a long
history costs nothing to draw. Each entry takes two rows on screen
(`HISTORY_ROW_HEIGHT`). The first row has the graph, the ref labels and
the summary. The second has the author and the date, and the short
commit id on the right if there's room. Lanes that go on down to the
next commit are drawn through the second row as well. The line from the
working directory starts in its second row, in the color of the lane
that it leads into (`GraphRow::line_from_above`). Dates are
relative ("3 days ago") unless `relative_dates` is off. Then they are
the day, in the commit's own time zone.

The selection and `Target::HistoryRow` count entries, but the scroll
offset counts screen rows, so the wheel moves the list one row at a
time. That means the entry at the top of the pane can be cut off, just
like the one at the bottom. Keeping the selection in view scrolls
until both rows of the selected entry show. `App::history_page` says
how many whole entries fit in the pane, which is how far paging moves.

## Tests

- `src/git/graph.rs` has snapshot tests for small histories, such as a
  branch and merge, two tips, an octopus merge, a merge into a lane
  that already exists, and commits ahead of HEAD.
- `lines_connect` in the same file is a property test over random
  histories, with HEAD at any commit or none. Some parents are never
  listed, as in a shallow clone. It checks that each row has one node,
  that HEAD is in the leftmost lane, that a node has a line above it
  exactly when it is HEAD or a newer commit has it as a parent, that horizontal lines
  join up, and that every lane going down carries on in the next row in
  the same color.
- `tests/log_props.rs` builds random histories with merges, several
  roots and dates out of order. It points branches, remote branches and
  tags at them, including tags of tags and tags of trees and blobs. It
  adds stashes on any commit, with or without untracked files, and
  sometimes a branch at a stash or at the commit with its staged
  changes. Then it checks that `Refs::load` and `log::walk` find the
  same commits as `git rev-list`, with the right parents, and children
  before their parents. Each stash must have only its first parent, and
  HEAD must be in the leftmost lane.
  Some cases have a commit-graph file that covers all of the history or
  only part of it.
- `tests/refs_props.rs` builds random remotes, remote branches, local
  branches with upstreams that are ahead, behind or gone, tags and
  stashes. The names hold slashes and bytes that aren't UTF-8, and some
  remote names are folders of others. It checks `Refs::load` against
  what it built and against `git rev-list --left-right --count`. Then
  it checks that the sidebar lists each ref once, in its group and under
  its remote, and that each label is on the commit git peels its ref to.
- `tests/stash_props.rs` pushes, drops and stores random stashes,
  through tergi and with git directly, and applies, pops or drops them
  through tergi by id. Each stash holds its own text, so applying one
  shows which stash git used. After each step it checks the stash list
  from git and from `Refs::load` against a model.
- `tests/ui.rs` has `selection_follows_its_commit_through_a_reload`,
  `a_reload_keeps_the_history_scrolled`,
  `first_load_starts_at_the_top` and `stashes_show_in_the_history`.
  `a_refresh_tries_a_failed_walk_again`,
  `a_refresh_during_a_walk_that_fails_tries_again` and
  `trying_a_failed_walk_again_leaves_the_list_alone` move the object of
  a commit away, and put it back later.
  `commits_ahead_of_head_are_beside_its_line` checks the graph on
  screen, before and after a checkout that changes no tips.
  `fast_forwards_only_to_commits_ahead` checks which commits offer a
  fast-forward, and that a detached `HEAD` offers none.
  `rebases_the_current_branch_onto_a_commit` rebases onto a commit
  that no branch points at.
- `hidden_branches_and_stashes_give_no_tips_or_labels` in
  `src/git/refs.rs` checks the filtering, and the tests in
  `src/state.rs` check saving and reading the database, and waiting
  while another handle holds it.
  `hidden_branches_leave_the_history_and_stay_hidden` in `tests/ui.rs`
  hides a branch and its remote branch from the sidebar, then opens the
  app again to see that they stay hidden.
  `hidden_stashes_leave_the_history_and_stay_hidden` does the same for
  stashes, from the sidebar and the history, and pushes another stash
  in between so that their names change.

## Known gaps

- There is no search, and no history for a single file.
- Rows wider than 48 lanes are cut off, so lines past that point are
  missing rather than squeezed.
- A commit outside the loaded part of the history can be shown, but not
  selected in the list, until the walk reaches it.
- Tags and whole remotes can't be hidden, only single branches and
  stashes.
- Renaming a hidden branch shows it again, because the set keeps the old
  name. Moving the repository to another folder loses its hidden
  branches.
