# terdiff, a viewer for differences

terdiff shows the differences between two files or two folders. It is
tergi's detail pane on its own: the same rows, keys, mouse, folds, hunk
edges, side-by-side view, word marks and syntax colors, with what it
compares in place of a commit. It is one of terkit's tools
(`terkit.md`), and it follows the files as they change, so it can show
a diff beside the editor that makes it.

The code is in `src/terdiff/`: the two sides and the commands that work
in `mod.rs`, reading and diffing them in `load.rs`, watching them in
`watch.rs`, and the command line in `run.rs`. The rest is tergi's
`App`, which runs as terdiff when `App::terdiff` is set.

## tergi's App without a repository

The detail pane isn't a widget of its own. Moving through it, folding,
the hunk edges, the sticky header, the menus and the palette are all
methods of `App`, and drawing it reads the whole `App`. So terdiff
doesn't build another viewer around the pane. It runs the whole `App`,
with `App::terdiff` holding what it compares (`Terdiff`), and the App
leaves out everything about a repository:

- `App::start` calls `start_terdiff`, which watches the two sides
  instead of the repository, and shows `Source::Paths` in the pane. It
  opens no store, so folds aren't saved, and reads no rebase or merge
  state.
- `App::refresh`, which every change, a focus gained, and the return
  from the editor go through, loads the comparison again and nothing
  else.
- The App still needs a `Repo`. `Repo::folder` makes one for the folder
  terdiff runs in, which needn't be in a repository. Git runs there
  only to find the user's editor, as `git var GIT_EDITOR` does outside
  a repository too.
- `layout` gives the detail pane the whole body, with no sidebar,
  history or splitter, so nothing else draws or takes clicks, and the
  focus stays in the pane. `h`, the left arrow and Esc at the files have
  no history to go back to.
- `terdiff::allows` lists the commands that work: moving, folding,
  edges, the view and the theme, the settings that matter to a diff,
  "Show anyway", the editor, and quitting. `global_actions` keeps only
  those, `repo_actions` has none, and `run_cmd` ignores the rest, as it
  does while a commit is split (`rewriting-history.md`). So `,`, `@`,
  Tab and the number keys do nothing, and the help and the palette
  list only what works. `r` compares again, as `,r` refreshes in tergi.
- The pane's own actions for `Source::Paths` are moving around and
  opening the file in the editor. Lines can't be selected, since
  nothing acts on them.

`App::terdiff` is the one thing to check for terdiff's ways. The
alternative, making the pane a widget that terdiff and tergi both hold,
would mean taking it apart from the App, and every change to the pane
would have to keep the two in step.

## What it compares

`Paths` holds the two sides, as `Side`s, and what to call them:

- A **file** is read again on each load. If it's gone, the side has no
  file, so the file shows up as added or deleted until it's back. That
  also covers a moment in the middle of an editor's save.
- A **folder** is compared with the other side's folder, file by file.
  A file or folder inside it that can't be read is in the list with the
  reason in place of a diff (`FileDiff::error`), and the rest is still
  compared. What the other side has in such a folder isn't listed,
  because it would look as if only that side had it.
- **Nothing**, from `/dev/null`, is a side without a file. `git
  difftool` gives `/dev/null` for the old side of an added file and
  the new side of a deleted one.
- **Read** is what a pipe or standard input held: `-`, or the
  `/dev/fd/63` of the shell's `<(...)`. Those can be read only once,
  so `Paths::new` reads them when terdiff starts, before it takes the
  terminal, and every load uses that. When standard input isn't a
  terminal, the keys come from elsewhere, as in terdown
  (`terminal-input.md`).

When one side is a folder and the other a file, the file is compared
with the file of the same name in the folder, as `diff` does. Every
path has to be there when terdiff starts, so that a typo is an error on
the command line rather than an empty diff.

The sides' names are the paths as given, or `--label`s, which name
the old side and then the new one, as `diff --label` does. An empty
label leaves the path, because `git difftool` gives `$MERGED` empty
when it compares folders, and so one setting works for both (see
"Using it with git" below). Two files are one file in the pane, with
the names as its old and new path. The language to color it in comes
from the new name, so a label also names the language of a temporary
file or a pipe.

## Loading

`Source::Paths` loads like a commit: `request_commit` asks the detail
worker, which runs `terdiff::load` on a blocking thread, and the result
comes back as `AppEvent::Commit`. `load` gives a `CommitDetail`, so
that everything that reads a commit's files and texts reads these too.
Only its files and texts mean anything. Its id is the null id, and its
message and people are empty, which nothing reads for
`Source::Paths`: `Detail::rebuild` builds no header for it, since the
top bar names what's compared.

Each file goes through `diff_contents` in `src/terdiff/diff.rs`. Git
diffs everything else, but the files that terdiff compares needn't be in
a repository, so it diffs them itself. `diff_texts` splits both sides
into lines, runs imara-diff's histogram algorithm with its line
post-processing, and groups the changes into hunks with `context` lines
around them. Two changes share a hunk when the gap between them is at
most twice the context, which is what git does. Hunk headers and line
numbers follow the same rules as in `git diff`, and the hunks go through
`realign` (`diffs.md`). The lines that count as changed can still differ
from git's. Even git's histogram algorithm sometimes picks other lines
than imara-diff's. For example, git turns `e c é` into `é e é` by
replacing the first two lines, while imara-diff adds one line and
removes another. A property test, `hunks_turn_old_into_new`, checks that
applying the hunks to the old text gives the new text. A side with a NUL
byte in its first 8000 bytes is binary, and a diff over the line limit
is too large, as git's are in tergi.

A side's mode is git's: `100755` when the file can be run, `100644`
otherwise, and `120000` for a symbolic link. Its id is the one git gives
its contents in a SHA-256 repository, which tells
`FileDiff::same_contents` whether only the mode changed. Files whose
sides are the same aren't in the comparison at all, and with no files
left, the pane says so.

A diff that is too large shows the notice, as in a commit. Enter there
sets `Terdiff::full` and loads everything again without the limit.
From then on every load is without it, since the files will change
again.

### Folders

`list` walks each folder, and the comparison has the files in either
one, by their paths inside it, sorted as a commit's are. Renames aren't
looked for. In a folder:

- A symbolic link to a file counts as the file. `git difftool
  --dir-diff` fills the new side's folder with links to the working
  tree's files, which would otherwise all show up as changed into
  links.
- A link to a folder, or to nothing, is compared by where it points,
  as git stores links, and isn't followed. Following links to folders
  could go around in a circle.
- A folder named `.git` is left out, since it holds a repository
  rather than its files, and a folder that is a checkout would
  otherwise show every object and log.
- Pipes, sockets and devices are left out. Reading a pipe would wait
  for something to write to it.

## Following changes

`terdiff::watch` watches the sides, and the App starts it in
`start_terdiff`. A file is watched through its folder, for its name
and for the name of the file a link points to, as `config::watch_file`
does, since editors often save by renaming another file over it. A
folder is watched with everything in it, except for changes inside
`.git`. In Linux, inotify forgets a folder once it's deleted, so the
folder that holds it is watched too, for its name alone. Once the
folder has been made again, the watcher watches it again, before it
reports the change, so that nothing written after the next load reads
it goes unseen. FSEvents, in macOS, follows paths, and goes on by
itself. The future that `watch` returns owns the watcher, and the App
runs it among its tasks. Reading the files causes access events, our
own loads among them, so those don't count. Once the changes settle (`config::QUIET`),
the watcher sends the event that the repository's watcher sends, and
`refresh` loads the comparison again. Without a watcher, the status
bar says so, and the App polls every few seconds, as tergi does
(`watching.md`).

Loads run one at a time, which `Terdiff::load` keeps track of, as
`Reload` does for the refs (`background-work.md`). The detail worker
drops a running load when a newer one comes, which is right for a
commit the user moved away from. But a file that an editor saves over
and over would then keep every load from finishing.

A load that follows an earlier one keeps the pane as it was: the event
handler doesn't put back the starting folds, and `Detail::rebuild`
keeps the cursor on its file and line by path as usual. Hunk edges
stay where they were as long as the file is there. If a load fails
after one has succeeded, the status bar says why, and the pane keeps
what it had.

## The window

The top bar names the two sides, the new one after an arrow. After
them come the counts: how many files differ, for folders, and how many
lines were added and removed. A name that's too long is cut from its
start, since a path's end says the most (`ui::text::truncate_start`).
Each name gets at most half of the room that the counts leave, so the
counts show however long the paths are. Only in a narrow window, where
the names would get shorter than `TOPBAR_NAME_MIN`, are the counts cut
off instead.

The terminal's title is `terdiff:` and the last parts of the two
names, or one of them when they're the same or the other side is
nothing (`Paths::title`). The command that brings terdiff back after
the terminal restarts names both sides by their full paths, with the
labels before them (`resuming.md`). A side that was a pipe or standard
input can't be read again, so then terdiff reports `clear` instead, as
terdown does for standard input. terdiff reports no program status,
since it has no operations.

## Using it with git

Git runs a diff tool once for each file, as `git difftool`, or once
for two folders that hold the files on each side, as `git difftool
-d`. This setting works for both:

```ini
[difftool "terdiff"]
    cmd = terdiff --label "$MERGED" --label "$MERGED" "$LOCAL" "$REMOTE"
```

For one file, `$LOCAL` is often a temporary file, which the labels
name by the file's path in the repository. For folders, `$MERGED` is
empty, so the labels leave the folders' paths. With `--dir-diff`, the
new side holds links to the working tree's files, which terdiff reads
through (see "Folders").

## Tests

- The unit tests in `src/terdiff/mod.rs` check what each path on the
  command line stands for, the names and labels, the files that the
  editor opens, the commands that start terdiff again, the titles, and
  the paths that can't be compared.
- Those in `src/terdiff/load.rs` compare two files, a file with
  nothing and with a file that went away, two folders with files
  added, removed, changed and the same, modes, links, binary files,
  large diffs, what was read once, and files and folders that can't be
  read.
- Those in `src/terdiff/watch.rs` check that changes deep in a folder
  count, that changes in `.git` and next to the folders don't, that a
  file counts by its name, also when an editor saves by renaming, and
  that a folder that is deleted and made again is watched again.
- `truncate_start_fits` in `src/ui/text.rs` checks that a path cut
  from its start fits and keeps its end.
- `tests/terdiff.rs` runs the executable on a pseudo-terminal: it shows
  two files and their change after a save, sets the title, reports how
  to start it again and clears that when it quits, compares folders,
  and reads a pipe. Its other tests drive the App as terdiff with
  `Ui::terdiff`: the pane is the whole window, the keys that would
  leave it do nothing, and the menus offer only what `allows`. Long
  names in the top bar leave room for the counts. A change to the
  files loads them again and keeps the folds and the cursor, "Show
  anyway" lasts across changes, and the editor opens the new side's
  file.
- `tests/terkit.rs` checks terdiff's help, and that a missing path is
  an error before terdiff takes the terminal.
- `terdiff_sessions` in `tests/ui_props.rs` takes random steps in
  terdiff, as `random_sessions` does in tergi, while files change on
  both sides and a side goes away or turns into a file. After each
  step it checks that the focus stays on the pane, and that nothing
  that needs a repository can be clicked or has started.

## Known gaps

- Folders are compared without looking for renames, so a moved file
  shows up as one file deleted and another added.
- In Linux, a file stops being watched once the folder that holds it
  is deleted, even if it's made again. Folders on the two sides
  don't.
- The files that links in a folder point to aren't watched. With `git
  difftool -d`, an edit to the working tree shows up only after `r`,
  the editor that `.o` opened closes, or the terminal gives terdiff the
  focus back.
- Each change reads every file in both folders again, and there are no
  rules to leave files out, such as `.gitignore`'s, so a folder with
  build output in it is slow to compare.
- terdiff can't read a patch, such as `git diff` prints. The pane needs
  the whole text of both sides, for the hunk edges and the syntax
  colors.
- There's no three-way view for `git mergetool`.
- Lines can't be selected or copied.
- When its output isn't a terminal, terdiff still draws, unlike
  terdown, which prints plain text.
