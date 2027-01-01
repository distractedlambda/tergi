# Staging

The working directory view lets you stage, unstage and discard whole
sections, files, hunks or single lines, and stash single files. The
diff of a commit lets you revert its files, hunks or lines in the
working tree. This
document explains how tergi loads the working directory, how it turns a
selection into something git can apply, and the edge cases that shaped
the code.

The loading code is in `src/git/workdir.rs` and `src/git/status.rs`. The
patches are built in `src/git/patch.rs` and applied in `src/git/ops.rs`.
The app's side is `Unit` and `apply_unit` in `src/app/cmd.rs`, and
`unit_at_cursor` in `src/app/doc.rs`.

## Loading the working directory

`Workdir::load` runs these steps:

1. `git status --porcelain=v2 --branch -z`, with the arguments in
   `Status::ARGS`. It lists every untracked file, skips submodules that
   are only dirty, and lists ignored paths for the file watcher (see
   `watching.md`).
2. `git config` for the diff settings that we pass on to git (see
   below).
3. `git diff-files -p` for the unstaged changes, if the status lists
   any.
4. `git diff-index -p --cached` for the staged changes, if the status
   lists any. It compares the index with HEAD, or before the first
   commit with the empty tree, whose id `git hash-object -t tree` gives.
5. `git add -N` and `git diff-files -p` in a scratch index, for the
   untracked and conflicted files. Every line shows up as added (see
   "Untracked and conflicted files" below).
6. `--numstat` instead of `-p` for the staged or unstaged files whose
   contents didn't change, if there are any, to find out which are
   binary (see "Limits").
7. `git cat-file --batch` for the old side of each staged and unstaged
   file. Its full texts, for syntax highlighting and for moving the
   edges of hunks, are that old side and the old side with the diff's
   hunks applied (see `diffs.md`).

`Changes` builds the diff commands. They are git's plumbing, like the
`git diff-tree` that commit diffs come from, so the user's settings
that change how `git diff` prints don't apply. A textconv driver, which
the `diff` attribute can name, would print its own text in place of the
file's lines, such as each line with a number in front, and a patch
made of those lines wouldn't apply. `git add -p` doesn't run them
either. Plumbing doesn't run them, or external diff tools, and the
commands also pass `--no-textconv` and `--no-ext-diff` (`PLUMBING`) to
say so. `--full-index` gives the full blob ids for step 7. `Git` also
sets `color.ui=false` and `core.quotepath=false` on every command.

`git diff` and `git show` read a few settings that decide which lines
and files a diff pairs up: `diff.renames`, `diff.algorithm` and
`diff.indentHeuristic`. Plumbing doesn't, so `diff::Settings` reads
them with one `git config --get-regexp` and passes them on, and the
diffs are the ones the user would get from `git diff`.

The staged diff finds renames, and copies, as `diff.renames` says, the
way `git diff --cached` does (see "Staged renames" below). The unstaged
diff never does, which is what `git diff-files` does on its own. In the
working tree, git can only pair a deleted file with one that `git add
-N` added, whose index entry is empty. The lines of that rename would
make a patch for the old file's text, which can't apply to the empty
entry, so the two files show up as a deleted file and an added one.

The staged diff passes `--ita-invisible-in-index`, which `git diff`
uses too. Without it, `git diff-index --cached` shows each file that
`git add -N` added as a new empty file, because that's what its index
entry holds.

The unstaged diff gives a conflicted file as an unmerged combined diff.
We don't show those. The parser marks them `too_large` and skips their
lines, and `Workdir::load` drops them from the unstaged list. The
conflicted section shows the whole file instead, conflict markers and
all. The staged diff only says `* Unmerged path`, which the parser
skips.

Parsing the diffs can take a while for big changes, so that part runs
on a blocking thread.

### Files that git can't diff

`git diff-files -p` stops at the first file that it can't read, or whose
required clean filter fails, as git-lfs's does when git-lfs isn't
installed. One such file mustn't hide all the other changes. So when git
fails, `diff_worktree` diffs each half of the files on its own, and so
on, until only the files at fault are left. Their `FileDiff::error` says
what git said, and the detail pane shows that in place of a diff. They
can still be staged or discarded as a whole, as far as git can do it.

Finding each file at fault takes a few more runs of git, and only loads
with such a file need them. After `MAX_DIFF_RUNS` runs, the files that
aren't sorted out yet get an error too. The untracked and conflicted
files go through the same function.

### Limits

Some changes are too big to show at once.

- A file diff with more than 20,000 lines (`DEFAULT_LINE_LIMIT`) is
  marked `too_large` and its hunks are dropped.
- Only the first 200 untracked files (`MAX_UNTRACKED_DIFFS`) are
  diffed. The rest are listed without contents.

The detail pane shows a notice for such files. Pressing Enter on it runs
`load_full`, which loads that one file again without the limits, with
its texts. When the
result comes back, `put_full_diff` finds the file again by its paths,
because the status may have reloaded in the meantime.

Git's diffs say which files are binary, by the `diff` attribute, which
the `binary` attribute unsets, and otherwise by a NUL byte in the first
8000 bytes. We don't read the texts of those.

Git's diff only says so for contents that changed, though. A file
renamed or copied without changes, or one whose mode alone changed, gets
no `index` line and no `Binary files ... differ`, whatever it holds.
For those files, `mark_unchanged_binaries` asks for `--numstat`,
which gives a binary file `-` for its counts, with the same arguments
as the diff and their paths. Numstat decides the way the diff does, so
a file that the `binary` or `-diff` attribute marks counts as binary
too, and the flag agrees with the files whose contents changed. That's
one more git command, but it only runs when there are such files, and
git skips the line diff of contents that didn't change. If it fails,
those files just aren't marked binary. The flag decides whether the file
list shows counts and whether texts are read; the notice in place of the
diff still says "Renamed without changes" or "Mode changed", as it does
for a text file.

### Untracked and conflicted files

The unstaged diff leaves out untracked files, which aren't in the
index, and gives a conflicted file as a combined diff of its stages,
not as the file on disk. We still get the diffs of both kinds from git, never by
reading the files ourselves. Git compares the working tree after its
clean filters and conversions: `core.autocrlf`, the `text`, `eol`,
`ident` and `working-tree-encoding` attributes, and filter drivers such
as git-lfs. Lines read from disk would have carriage returns, secrets
or a file's whole contents where git stores LF line endings, `REDACTED`
or a git-lfs pointer, and staging some of them would put those in the
index.

So `diff_new_files` puts the files in a scratch index of their own and
diffs that:

1. `git add -N --force --pathspec-from-file=- --pathspec-file-nul`, with
   `GIT_INDEX_FILE` naming a file in a new temporary folder. `-N`
   records each path and its mode but no contents. `--force` adds a
   conflicted file that the ignore rules match, which git still tracks.
   The paths come on stdin, so there can be any number of them.
2. `git diff-files -p` with the unstaged diff's arguments and the same
   `GIT_INDEX_FILE`. The scratch index holds nothing else, so the diff
   lists exactly these files, as new ones, with git's binary test and
   the modes git would record: `120000` for a symlink, whose contents are
   the path it points to, and `100755` for an executable file, unless
   `core.fileMode` is false.

The temporary folder is outside the repository, so loading never writes
to it, and two loads never share an index. `-c core.splitIndex=false`
keeps git from putting part of the scratch index in the git directory.
Both commands are reads to `Git`, so they stay out of the command log.

A folder, such as a repository inside the working tree, which the status
lists with a slash at the end, is left out. So is a path that isn't on
disk, such as a file that both sides of a merge deleted, because
`git add` fails as a whole for a path it can't find. If `git add` fails
anyway, as it would for a file deleted since `git status` ran, the files
show no contents until the watcher's reload. When only some paths can't
be added, such as ones outside a sparse checkout, git still writes the
index, and the diff shows the rest.

Git reads attributes for this from `.gitattributes` files on disk, and
from the index only where there's no such file on disk. The scratch
index has none, so a `.gitattributes` that is only in the index, as in
a sparse checkout, doesn't apply to these files.

Git reads each file and runs its clean filters on it, binary files
too, which costs more than reading the start of a file to see that it's
binary. Only the first 200 untracked files are diffed, so that stays
bounded.

The parser gives each file as added. `untracked_file` and
`conflicted_file` turn them into the sections' files, and the text of a
file is its added lines. Untracked files get the line limit, and
conflicted files don't, because there's no "show anyway" for them.

## What a selection turns into

The cursor and the line selection in the detail pane become a `Unit`:

- `Section`: everything in one section.
- `File` and `Files`: whole files, by path.
- `Hunk`: one hunk as the detail pane shows it, with the diff it came
  from. That's a range of git's hunks. Usually it holds one, but the
  user can join hunks by moving their edges (see "Moving the edges of
  hunks" in `diffs.md`). The patch still holds git's hunks as git gave
  them, so moving edges never changes what we pass to `git apply`.
- `Lines`: some changed lines, as `(hunk, line)` indexes into the diff
  they came from.

A unit can wait in a menu or a confirmation dialog while the status
reloads. So it names files by path, never by their place in a list. A
hunk or line unit keeps an `Arc` of its `FileDiff`, and the patch is
built from that copy. If the file has changed since then, `git apply`
refuses the patch, and the user sees git's error. That is better than
applying lines the user never saw.

Discarding a whole section asks first. When that dialog opens,
`run_cmd` turns the `Section` unit into a `Files` unit with the paths the
dialog names. A file that appears while the dialog is open is left alone.

Files, sections and stage-all go through plain git commands:

| Action | Command |
| --- | --- |
| Stage files | `git add -A -- <paths>` |
| Unstage files | `git restore --staged -- <paths>`, with the old path of a rename |
| Unstage all | `git reset -q` |
| Discard tracked files | `git restore --worktree -- <paths>` |
| Discard untracked files | `git clean -f -q -- <paths>` |

Before the first commit there is nothing to restore from, so unstaging
uses `git rm --cached -r -f -q` instead. `--cached` keeps the files on
disk, and `-f` stops git from refusing when the file changed after it was
staged.

Git reads paths on the command line as patterns. `ops::pathspec` adds
`:(literal)` to any path with `*`, `?`, `[` or `\` in it, or one that
starts with a colon, so a command only touches the file we mean.

## Staged renames

A staged rename or copy is one file, which the new path names, as
everywhere else. Its diff turns the old file in HEAD into the new one
in the index. A rename also deletes the old path in the index, and
`FileDiff::renamed_from` gives that path. A copy leaves the file it was
copied from alone. Git only finds copies of files that changed too, so
that file is usually listed on its own as well.

Unstaging the whole file undoes the rename. `apply_unit` adds the old
path of each renamed file to the paths it gives `git restore --staged`,
so the old file comes back in the index and the new one leaves it.
Unstaging a copy only names the copy. The old path is looked up in the
list the user sees when the command runs, not when the menu opened.

Unstaging hunks or lines changes the file where it is now. A patch with
two paths would move the file back, or patch the file it was copied
from. So `apply_lines` gives the patch the new path on both sides. The
rename stays staged, and once every line is unstaged, the file is
renamed without changes.

"Show anyway" runs the staged diff again with both paths, because git
only pairs a renamed file with one that is in the pathspec as well. It
also has to find the file with the same status. A file that git copied
from one that it also renamed to a third path comes back as the rename,
because the third path isn't in the pathspec. Then nothing is shown,
rather than the wrong kind of change.

A file renamed or copied without changes has no `index` line in the
diff, so it has no modes and no blob ids, and no texts are read for
it. It has no lines to highlight anyway. The diff doesn't say whether
it's binary either, so we ask (see "Limits").

## Building a partial patch

Hunks and lines go through `build_patch`, which writes a patch with only
the selected changes, and `apply_lines`, which feeds it to `git apply`.
Staging applies it to the index with `--cached`. Unstaging applies it to
the index in reverse. Discarding applies it to the working tree in
reverse.

The trick is the one `git add -p` and `git gui` use. When we apply a
patch forward, the target file still has every line the diff removes.
So an unselected `-` line becomes context, and an unselected `+` line is
left out. In reverse, the target is the new side of the diff, and the
rule flips. An unselected `+` line becomes context, and an unselected `-`
line is left out.

Here is a hunk:

```diff
@@ -1,4 +1,4 @@
 a
-b
-c
+B
+C
 d
```

This is the patch for staging only `-b` and `+B`:

```diff
@@ -1,4 +1,4 @@
 a
-b
+B
 c
 d
```

Git's diff puts every removed line of a run before every added one. In
that order, this patch would put ` c` before `+B` and stage `c` before
`B`, although `B` took the place of `b`. A patch has to keep the lines
of each side in order, but it can mix the two sides however it likes,
and that decides where the picked lines land among the ones that become
context. So when both lines of a row of the side-by-side view are
picked, `line_order` puts them next to each other in the patch, and the
added line takes the place of the removed one. A removed line shares a
row with the added line that the word marks pair it with (see "Word
marks" in `diffs.md`), and between those pairs, the other lines of the
run share rows in order. Here `b` goes with `B`, and `c` with `C`.

The other lines of the run keep git's order. An added line whose row
partner stays has no line to take the place of, so it goes after the
removed lines around it, as the unified view shows it. Staging only `+B`
and `+C` gives `a`, `b`, `c`, `B`, `C`, `d`.

`build_patch` then writes new hunk headers. On the side the patch applies
to, a hunk starts where the original hunk did. On the other side, it
moves by however many lines the earlier hunks in the patch added or
removed. We also pass `--recount`, so git counts the lines in each hunk
itself.

If the file doesn't exist on the side the patch applies to, the header
always says that the patch creates it. That happens when you stage lines
of an untracked file, or unstage or discard lines of a deleted one. The
file then holds only the lines you picked. The other way round, the
patch only deletes the file, or changes its mode, when every changed
line is selected. Otherwise the file stays, with the lines you didn't
pick.

A patch that deletes a file and is applied in reverse creates the file.
`git apply` then ignores the `deleted file mode` line and always makes a
plain file, so an executable would lose its executable bit. So when
`build_patch` writes such a patch, it adds a `new mode` line with the
same mode, which git does use.

### Bytes, not text

Diff lines are kept as display text, with bad UTF-8 replaced. When a
line isn't valid UTF-8, `DiffLine` also keeps its original bytes in
`raw`. Patches are built from `DiffLine::bytes`, so they match the file
exactly. The same goes for CRLF line endings, which stay in the line.

File names are bytes everywhere, and never display text (see
`running-git.md`). A patch header gets the name as it is, quoted the
way git quotes it with `core.quotePath` off. A `Unit` that names files
holds their bytes, so two names that only differ in bytes that aren't
UTF-8 stay apart, although they look the same on screen.

### The last line of a file

A line without a trailing newline must be the last line on its side of a
patch. Picking part of a change at the end of the file can break that.
Say the old file ends in `c` without a newline, and the new one adds the
newline. The diff removes `c` and adds `c`. Unstaging only the `-c` line
would need a `c` without a newline followed by another line, which isn't
a file. `build_patch` refuses such a selection and asks the user to
select the whole change at the end of the file.

### Patches without context

With `context_lines = 0`, the diffs have no context lines at all. Then
`git apply` can't check where a hunk belongs, and it refuses the patch
unless we pass `--unidiff-zero`. Without context, git places each hunk by
the start in its header, so that start has to be exact.

If the user sets `diff.interHunkContext`, git joins hunks that are that
close together, even with `-U0`. A joined hunk has context lines in the
middle but none at its ends. `git apply` then wants the hunk to sit at
the end of the file, because a hunk with context only lacks it there.
So `apply_lines` passes `--unidiff-zero` whenever every hunk starts and
ends with a changed line, rather than only when there is no context at
all. With more context, only a hunk that covers the whole file looks
like that.

There is one more wrinkle there. For an empty range, a hunk header
usually gives the line before it. But `git apply` guesses where a hunk
goes from the start of the side it applies towards, and takes that
number as it is. For a hunk that only removes lines, that guess is one
line too early. If the line there has the same text, git removes that
one instead. Usually that changes nothing. But if the removed line is
the last one and has no newline, git also drops the newline from the
line before it. `range_start` gives the exact line on that side to avoid
this.

### Conflicts

Line staging isn't offered for conflicted files. They are resolved by
taking one side or by marking the file as resolved.

`take_side` looks at the unmerged index entries with `git ls-files
--unmerged`. Stage 2 is our version and stage 3 is theirs. If the chosen
side has an entry, it checks out that side and stages it. If it doesn't,
that side deleted the file, so taking it means `git rm`. "Mark as
resolved" stages the file as it is.

## Reverting changes from a commit

The pane can revert the changes of a commit, a stash or a comparison
in the working tree, one file, hunk or line selection at a time. `.V`
in the detail pane does this. It isn't `git revert`, which reverts whole
commits and commits the result. `revert_at_cursor` in `src/app/cmd.rs`
turns the selection into `Cmd::RevertChanges`, which holds the commit's
`FileDiff` and the lines, so it works like a `Unit` that waits in a
menu. A file becomes all of its changed lines. Submodules aren't
offered, because `git apply` leaves them alone in the working tree.

The patch is the one discarding would build, applied to the working
tree in reverse (`ApplyMode::Revert`). It goes to the working tree only,
and the result shows up as unstaged changes. The working tree needn't
match the commit. `git apply` finds each hunk by its context lines, at
another line number if it has to, so later commits that moved the lines
don't matter. If the lines around a change, or the change itself, are
different now, git refuses the whole patch and the file stays as it was.

A commit's diff can rename or copy a file, like the staged diff. The
file changes where it is now, for the same reasons as unstaging (see
"Staged renames"). The other rules are those of `build_patch`: reverting every line of a file that
the commit added deletes it, reverting lines of a file that the commit
deleted creates it with those lines, and a change of mode is only
reverted with all of the file's lines.

## Stashing one file

`.S` stashes the file the cursor is in, staged and unstaged changes
together, and puts the file back the way it is in HEAD. `ops::stash_file`
does this.

`git stash push -- <path>` isn't enough. It only resets that file, but
the stash it makes still holds everything that is staged. Applying the
stash later brings back staged changes to other files, even ones the
user has thrown away since. So we build the stash ourselves, in a
scratch index in `.git/tergi/`. The commits are laid out the way git
lays out a stash, so `git stash` and the sidebar treat it like any
other:

- The index commit is HEAD with the file's index entry, or without the
  file if the index has none.
- The stash commit is that, with the file as it is on disk. An untracked
  file isn't in it.
- An untracked file goes in a third commit on its own, like
  `--include-untracked` does.

`git stash store` adds the stash to the list. Only then do we reset the
file, with `git restore --source=HEAD --staged --worktree`, or
`git clean` for an untracked file. If resetting fails, the file is left
as it was, and nothing is lost.

A staged rename has two paths, and `stash_file` takes both. Each of
them goes through the steps above, so the index commit holds the
deletion of the old path as well as the new one, and applying the stash
renames the file again. Stashing only the new path would leave the old
one deleted in the index. As for unstaging, the app looks the old path
up when the command runs (see "Staged renames").

The stash is named after the message, or after the file's path, the
new one of a rename. Whitespace in
the name is squeezed into single spaces, the way the reflog that lists
stashes does it anyway. A name that isn't UTF-8 gets replacement
characters, because git would read it as Latin-1.

Conflicted files and submodules are refused. So are files without
changes, and repositories without a commit.

## After an operation

Each of these runs through `App::spawn_op`, so only one runs at a time.
When it finishes, the app reloads the working directory. The detail pane
puts the cursor back on the same file and hunk by path (see
`background-work.md`), and the line selection is cleared.

## Tests

- `tests/staging.rs` stages, unstages and discards lines with the real
  git. It covers selections across hunks, new and deleted files, missing
  newlines, CRLF, unusual paths and files that aren't UTF-8, and staged
  renames and copies. `every_selection_with_every_context_size` tries
  every selection of a few small diffs with context sizes from 0 up.
  `binary_files_without_changes` checks the binary flag of renames,
  copies and mode changes, by NUL bytes and by attributes.
  `diffs_follow_the_users_diff_settings` checks that the staged and
  unstaged hunks are `git diff`'s with each `diff.algorithm` and
  `diff.indentHeuristic`, and that the commit's are `git show`'s.
- `tests/patch_props.rs` makes random files and random edits, picks
  random lines, applies them with `apply_lines`, and checks the index or
  working tree against a small model. The model works out the rows of
  the side-by-side view from the word pairs in its own way, puts the
  lines of each row that is picked whole next to each other, and also
  says when a selection should be refused. A second test,
  `staging_in_steps`, runs a random sequence of steps on several files
  that can have staged and unstaged changes at once. Each step stages,
  unstages or discards a section, a file, a hunk or some lines through
  the functions in `ops.rs`. After each step it checks HEAD, the index and the working
  tree against the model, and checks what `Workdir::load` lists. Git
  often finds a staged rename between two of the files, and then the
  model takes the old side from the file it came from. Run
  them with `PROPTEST_CASES=5000` after changing `patch.rs`, `ops.rs` or
  `workdir.rs`. Their saved failures are in
  `proptest-regressions/patch_props.txt`.
- `tests/path_props.rs` makes files with odd names, such as names with
  spaces, quotes, tabs, newlines or ` b/` in them, and names that aren't
  UTF-8. It gives each file
  random versions in HEAD, the index and the working tree, including
  binary files, symlinks and executables. Then it checks the paths,
  modes and texts in `Workdir` against git's `-z` output, with the
  renames that git finds in the staged changes, stages or unstages a
  line or all lines of each file, and checks the paths that
  `commit::load` gives for a commit.
- `tests/ops.rs` covers pattern-like paths, modes of untracked
  executables and symlinks, taking a side when one side deleted the
  file, and unstaging before the first commit.
- `tests/filters.rs` sets up git's clean filters and conversions, a
  textconv driver, the `diff` attribute and git-lfs. It checks that
  untracked and conflicted files show what git would add, and that
  staging lines of an untracked file stores that. Files whose required
  filter fails, or that can't be read, show git's error, and the others
  keep their diffs. The git-lfs test skips itself where git-lfs isn't
  installed.
- `tests/conflict_props.rs` gives a few files random versions in a base
  commit and two branches, and merges them. The versions are text,
  binary and executable files, symlinks, folders and missing files, so
  the merge leaves every kind of conflict. When a file meets a symlink
  or a folder, git moves one of them to a path like `f~other`. The test
  takes a random side on each unmerged path. Then it checks that the
  index and the working tree have the entry that git recorded for that
  side, or no file if the side has none, and that `Workdir::load` lists
  no conflicts.
- `tests/stash_file_props.rs` makes the files of `path_props.rs` and
  stashes one of them, or two at once, as for a rename. It checks that
  the other files are left alone, that the stash commits hold only those
  paths, and that popping the stash puts them back on disk.
- `tests/revert.rs` reverts hunks and lines of commits that later
  commits and unstaged changes built on, of a renamed file, and of
  added and deleted files, and checks that git refuses lines that
  changed since. `reverts_a_hunk_and_lines_of_a_commit` in
  `tests/ui.rs` does it with the keys.
- `tests/ui.rs` checks that unstaging a staged rename puts back the old
  file, and that stashing one stashes both paths. It checks that a file
  or hunk waiting in the discard dialog
  stays the same one after a reload, and that discarding a section
  spares files that show up later.
  `stages_and_discards_files_whose_names_are_not_utf8` stages one of two
  files whose names look the same on screen, and discards a third, in a
  repository whose own path isn't UTF-8.

## Known gaps

- A file that `git add -N` added in place of a deleted one shows up
  as an added file and a deleted file, not as an unstaged rename.
- Untracked files past the first 200 show no contents until you ask for
  them one at a time.
- A selection that splits a change to the last line of a file is
  refused rather than staged.
- A file whose deletion is staged, but which is still on disk as an
  untracked file, can be stashed but not popped again. Git won't put
  the untracked file back over the version from HEAD. `git stash -u`
  has the same problem.
- Conflicted files show their whole text as added lines. There is no
  three-way view, and you can't stage parts of them.
- Reverting never moves or deletes a file that the commit renamed or
  copied. Reverting all the lines of a copy leaves a file with the
  text of the one it was copied from.
- Reverting needs the context lines to match exactly. There is no
  three-way merge, as `git revert` has, for lines that changed since.
