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

## A very long last line without a newline crashes debug builds

When the last line of a file has no newline and is about 65,500 columns
wide or wider, drawing it adds up columns in a `u16` and overflows. In
a debug build tergi panics with "attempt to add with overflow". In a
release build the sum wraps around. Lines of more than 65,536 columns
don't panic, but the `⏎̸` mark lands in the middle of the text.

To see it, run `python3 -c "print('y' * 65530, end='')" > big.txt` in a
repository and open tergi. Minified files often look like this.

The cause is in `LineCx::unified` in `src/ui/draw.rs`, which computes
`tx + 2 + w` with `w` cast to `u16`. `LineCx::inline` does the same.

## One unreadable untracked file hides the contents of all the others

When tergi can't read one untracked file, every untracked file shows
`+0 −0` and "No content changes". Conflicted files go through the same
code.

To see it, write two untracked files, run `chmod 000` on one of them,
and open tergi as a user other than root.

The cause is `diff_new_files` in `src/git/workdir.rs`. It diffs all of
the files with one git command, which fails as a whole, and takes the
failure for an empty diff.

## One unreadable changed file keeps the whole status from loading

When a tracked file has changed and tergi can't read it, loading the
working directory fails with "Reading status failed: git diff-files
failed: … cannot hash a". The pane keeps what it showed before, and no
other change shows up until the file can be read again. `git status`
lists all of the changes in the same repository.

To see it, commit a file `a`, change it, run `chmod 000 a`, and open
tergi as a user other than root.

The cause is `Workdir::load` in `src/git/workdir.rs`, which gets the
diffs of all the files from one `git diff-files -p`. That stops at the
file it can't read.

## Rewriting fails with `rebase.autoSquash` and an `amend!` commit

With `rebase.autoSquash` set to `true` and an `amend!` commit among the
commits to replay, every rewrite fails, such as rewording a commit. The
error is "The commits to rebase changed since tergi planned this
rebase", though nothing changed.

To see it, set `rebase.autoSquash`, make a few commits, make one more
with `git commit --fixup=amend:<commit>`, and reword one before it.

Git's todo list then has a line `fixup -C <id>`. `commit_of` in
`src/git/rebase.rs` takes the word after the command as the commit id,
so it gets `-C`, and the list doesn't match the plan.

## A process that a hook leaves running blocks tergi

When a hook starts a process in the background that keeps the hook's
output open, the operation seems to go on until that process ends.
tergi shows the spinner all that time and refuses other operations,
although git itself finished long ago. In a shell, git returns at once.

To see it, put `sleep 30 &` in `.git/hooks/post-commit` and commit.

The cause is in `src/git/cli.rs`. `Git::exec` uses `wait_with_output`,
and `Git::run_streaming` reads to the end of the output too. Both wait
until every process that holds the pipes has closed them, not until git
exits.

## New tags without a message fail with `tag.gpgSign`

With `tag.gpgSign` set to `true`, "New tag here…" always fails with
"git tag failed: fatal: no tag message?".

Git then makes a signed tag, which has to have a message, and opens an
editor for it. `create_tag` in `src/git/ops.rs` gives git no message,
and the editor that tergi sets for git leaves it empty.

## Unstaging all before the first commit fails if nothing is staged

In a repository without commits and with nothing staged, "Unstage all"
shows the error "git rm failed: fatal: pathspec '.' did not match any
files". Once there is a commit, the same command does nothing and says
nothing.

To see it, run `git init` in an empty folder, open tergi, and press `,`
and `u`.

The cause is `unstage_all` in `src/git/ops.rs`. Without a HEAD it runs
`git rm --cached -r -f -q .`, which fails if the index is empty.

## Esc right before another sequence turns that one into letters

In a terminal without the kitty keyboard protocol, such as tmux, Esc
comes as a single ESC byte. If a key or a mouse report that starts with
ESC too arrives in the same read, which a slow connection makes likely,
the parser takes both ESC bytes as one Esc. The rest of the second
sequence then counts as typed keys. Two quick Escs count as one.

To see it, focus the message box and send tergi the bytes
`1b 1b 5b 3c 33 35 3b 31 30 3b 35 4d` at once, which is Esc and then a
mouse movement. Besides leaving the box, that focuses the sidebar,
because of the `1` in the mouse report.

The cause is `parse_event` in `src/terminal/parse.rs`, which reads ESC
ESC as one Esc key. Crossterm's parser, which it was copied from, does
the same.

## Errors over several lines show `�` in the status bar

When a background load fails and git's error has more than one line,
the status bar shows `�` for each line break, as in "git diff-files
failed:�error: open("a")…�fatal: cannot hash a".

An unreadable changed file shows it (see "One unreadable changed file
keeps the whole status from loading").

The cause is in `src/app/mod.rs`, where the errors of loading the refs,
the status, a comparison and a commit go to `set_status` as they are.
terdown and tess put theirs on one line with `util::one_line`.

## Side-by-side diffs don't show a missing newline at the end

In the unified view, `⏎̸` marks a last line without a newline. The
side-by-side view has no mark. When only that newline was added or
removed, the two sides of the changed line look the same, and nothing
says what the change is.

To see it, commit a file made with `printf 'a\nb'`, change it with
`printf 'a\nb\n'`, and press `t` in the detail pane.

`LineCx::half` in `src/ui/draw.rs` never looks at `no_eol`, as
`LineCx::unified` and `LineCx::inline` do.

## "New branch" shows the full commit id in a SHA-256 repository

In a repository made with `git init --object-format=sha256`, "New
branch here…" on a commit says "Created at" and then all 64 digits of
the id. In other repositories, it shows the short id.

`short_name` in `src/app/cmd.rs` only shortens names of 40 hex digits.

## One unreadable file stops terdiff from comparing two folders

When terdiff compares two folders and can't read one of the files in
them, it shows no differences at all, only the error "Comparing failed:
could not read …" in the status bar. A folder inside them that it can't
read does the same. `diff -r` reports the file and goes on with the
rest.

To see it, make two folders with a few different files, run `chmod 000`
on one file, and compare the folders with terdiff as a user other than
root.

The cause is in `src/terdiff/load.rs`, where `load` and `list` return
the first error. So a file that is deleted after `list` found it and
before `load` reads it should stop the comparison too, but nobody has
tried that.

## Rewording a message with CRLF line ends shows `�`

When a commit's message has CRLF line ends, the editor for "Reword"
shows `�` at the end of each line. The detail pane shows the message
without them. Saving the new message with git's default cleanup turns
the line ends into LF, so nothing odd is left in the commit.

To see it, commit with `git commit --cleanup=verbatim` and a message
that has CRLF line ends, and reword the commit.

`TextArea::set_text` in `src/ui/textarea.rs` splits the text at `\n`
and leaves each `\r` in place. `insert_str`, which pastes go through,
turns `\r\n` into `\n`.
