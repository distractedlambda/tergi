# Tergi

Tergi is yet another terminal Git client. It comes with
[terdown](#terdown), a reader for Markdown documents,
[terdiff](#terdiff), which compares two files or folders, and
[tess](#tess), a pager with syntax colors.

> [!WARNING]
> This project is vibe-coded; essentially all code (and much of the documentation) is AI-written. Testing is limited to my own personal use, and the automated test suite (which was written by Claude).

## What? Why?

I wanted a git client that worked exactly the way I liked, while natively supporting terminal-based workflows. In an ordinary world this would be no more than a passing wish, but we live in a strange time of suspiciously-cheap and surprisingly-competent coding agents.

This is a tool for myself first and foremost, but I'm keeping the code public ~~to get free time on GitHub Actions runners~~ in case others share my odd sensibilities.

Functionality may change or break, without notice, according to my whims. If you want something to work differently, fork Tergi and set your own agent on it!

### Similarities with [Sublime Merge][1]

You may notice some striking similarities between Tergi and Sublime Merge. This is not an accident; Sublime Merge was my daily driver until I ~~created~~ had Claude create Tergi. The starting point for Tergi's design was essentially "Sublime Merge as a TUI".

With that said, **Tergi is not intended to be a Sublime Merge clone**. Functionality has diverged wherever I wanted something to work differently, and Sublime Merge has many features that Tergi does not. More importantly, Sublime Merge is a polished and supported software product that in turn financially supports real human developers. **If you want a better Git client and don't happen to need a TUI, please consider [Sublime Merge][1]**.

## Building

You need a recent stable Rust toolchain and `git` on your `PATH`.

```sh
cargo install --path .
terkit --install
```

Tergi comes in terkit, one executable with several terminal tools in
it, the way busybox has many commands in one. `cargo install` installs
terkit, and `terkit --install` puts a link next to it for each tool,
such as `tergi`, which runs that tool. Give it a folder to put the
links somewhere else, as in `terkit --install ~/.local/bin`. Without
the links, `terkit tergi` runs tergi. `terkit --help` lists the tools.

CI also builds binaries on every push, for macOS on Apple silicon and for
Linux on x86_64 and aarch64. The Linux binaries link musl statically, so
they run on any distribution. Each push to `main` gets a build on the
[Releases](https://github.com/distractedlambda/tergi/releases) page,
tagged `build-` and the first 12 digits of the commit hash. Builds of
other branches are on each run's page under the Actions tab. Each
tarball holds terkit and the links to it.

## Running

```sh
tergi            # the repository in the current directory
tergi path/to/repo
```

## The window

- The **sidebar** on the left lists branches, remotes, tags and stashes.
  Click a ref to jump to it in the history. Double-click a branch to
  check it out.
- The **history** in the middle shows the commit graph. Each commit
  takes two rows: the summary and its labels, then the author, the date
  and the short commit id. The first entry is the working directory,
  with a line down to the commit that is checked out. Any commits in
  between, such as those of a branch that is ahead, are to the right of
  that line.
  Each stash shows up on top of the commit it was made on.
- The **detail pane** on the right shows the selected commit with its
  full diff. For the working directory, it shows the commit message box
  and your changes, grouped into conflicts, untracked, unstaged and
  staged files. While several commits are selected, it shows the
  changes between the first and the last of them. When a line was only
  edited a little, the unified diff shows it once, with the removed
  and added words in red and green, rather than as a removed line and
  an added one. Commit messages are drawn as Markdown, with their
  paragraphs wrapped to the text width (see below), or to the pane
  when it's narrower. Their trailers, such as
  `Signed-off-by:`, keep their lines, and editing a message shows it as
  it was written.
- The **top bar** shows the repository, the current branch and its
  upstream, and what tergi is busy with. When terkit is updated while
  tergi runs, it says so at the right end, since tergi has to be
  restarted to use the new version.

Drag the dividers between panes to resize them. Press `z` to zoom the
focused pane, so that it fills the window between the top and bottom
bars, and `z` again to get the others back. Moving to another pane, such
as with `l`, zooms that one instead. When a rebase, merge,
cherry-pick, revert or `git am` stops partway, a banner appears with
Continue, Skip and Abort buttons. It stays when you commit a conflicted
cherry-pick or revert yourself while there are more commits to go.

## Mouse

- Click to select, and double-click to open or check out.
- In the history, Ctrl-click adds a commit to the selection or takes it
  out, and Shift-click selects every commit from the selected one to the
  one you click.
- Right-click anything for a menu of what you can do with it.
- Drag over diff lines to select them, then right-click them to stage,
  unstage or discard them, or to revert them when they are part of a
  commit.
- Drag a hunk's header up to show more lines above it, or down to hide
  them. The thin bar under each hunk does the same for the lines below
  it. A hunk that grows into the next one joins it.
- Scroll with the wheel. Hold Shift to scroll the file or commit message
  under the pointer sideways. Each one keeps its own position, and it
  stops once the end of its longest line is in view.
- In the rebase planner, drag commits to reorder them.
- Click a key in the bottom bar to run it.

## Keys

The keys work like vim's. Movement keys work by themselves. Actions on
the selected item come after `.`, which opens the menu for it. Git
operations on the whole repository come after `,`, which opens a menu
of them in every pane, the rebase planner too. Both menus list their
keys, and Esc closes them. An action has the same key in every menu
that offers it. An item with `▸` opens a submenu beside it. Its key,
Enter, `l` or the right arrow opens it, and `h`, the left arrow or Esc
goes back.

The focused pane has a colored border. The bottom bar shows the most
useful keys for it. Press `?` for the full list, or Ctrl+P to search
for any command by name.

| Key | What it does |
| --- | --- |
| `h` / `l`, arrows | Move to the pane on the left or right |
| `j` / `k`, arrows | Move down and up |
| `g` / `G` | Go to the top or bottom |
| Ctrl+D / Ctrl+U | Move by half a page |
| Tab, `1` `2` `3` | Switch panes |
| `.` | Open the menu for the selected item |
| `,` | Open the git menu |
| `?` | Show all keys |
| Ctrl+P | Command palette |
| `t` | Switch between unified and side-by-side diffs |
| `@` | Show the git commands tergi has run |
| `z` | Zoom the focused pane, or show all panes again |
| Ctrl+B | Show or hide the sidebar |
| `q` | Quit |

### The detail pane

The detail pane has three levels. At first, `j` and `k` move between
files, and the commit message and details at the top. `l`, the right
arrow or Enter goes into the selected file's hunks, where `j` and `k`
move from hunk to hunk, on into the next file. Another press goes into
the hunk's lines, where `j` and `k` go on into the next hunk too, unless
you are selecting lines. `h`, the left arrow or Esc goes back out one
level, and `h` or the left arrow from the files goes back to the
history.

| Key | What it does |
| --- | --- |
| Space | Fold or unfold the file |
| `Z` | Fold or unfold all files |
| `v` | Start selecting lines. Esc ends the selection. |
| Shift+Up / Shift+Down | Select lines |
| Shift+Left / Shift+Right | Scroll the file or commit message sideways |
| `]` `[` / `}` `{` | Next and previous file or hunk |
| `K` / `J` | Move the hunk's top edge up or down |
| Ctrl+J / Ctrl+K | Move the hunk's bottom edge down or up |
| `.=` | Put the file's hunks back the way git shows them |
| Enter | On a parent commit, jump to it. On a large diff, show it. |

The commit message is selected as a whole, from the keys or by clicking
any of its lines. In the working directory, `k` from the first section,
or `g`, selects the message box, and Esc in the box goes back out to it. A
click in the box still starts editing it.

| Key | What it does |
| --- | --- |
| `.y` | Copy the message's first line |
| `.Y` | Copy the whole message |
| `.a` / `.i` | Edit the message, with the cursor at its end or its start. On a commit, this rewords it. |

Moving the edges of a hunk shows the unchanged lines around it, or
hides its context lines. This only changes what you see. When two
hunks meet, they become one, and staging it stages both. The edges stay
where you put them when the working directory reloads.

While you scroll through a file in the detail pane, its header stays at
the top, so you can still see which file the lines are from. Click it
to fold the file.

tergi remembers which files you folded, even after you quit. Each
commit has its own folds. In the working directory, staged and unstaged
changes have separate folds. When you stage a whole file, its staged
changes stay folded if its unstaged changes were, and the other way
around when you unstage it.

In the working directory:

| Key | What it does |
| --- | --- |
| `.` Space | Stage or unstage the file, hunk or selected lines |
| `.d` | Discard (asks first) |
| `.S` | Stash the file, with its staged and unstaged changes |
| `.o` | Open the file in your editor |

When git finds that a staged file was renamed, it shows up once, with
both names. Unstaging the file undoes the rename, and stashing it
stashes the rename, while unstaging some of its lines leaves it
renamed. Like `git diff --cached`, this follows your `diff.renames`
setting.

In a commit, a stash or a comparison of two commits:

| Key | What it does |
| --- | --- |
| `.V` | Revert the file, hunk or selected lines in the working directory |
| `.o` | Open the file in your editor |

Reverting takes the changes back out of the files in the working
directory, and leaves them unstaged so you can look them over. The
commit needn't be the latest one. It works as long as the lines around
each change are still there, even if they have moved. If they aren't,
nothing changes, and you see git's error. A file that the commit
renamed stays where it is now.

### The git menu

| Key | What it does |
| --- | --- |
| `,F` / `,p` / `,P` | Fetch, pull, push |
| `,S` | Stash your changes |
| `,a` / `,u` | Stage all, unstage all |
| `,c` | Write a commit message. Ctrl+Enter or Ctrl+S commits. |
| `,A` | Toggle amend |
| `,w` | Show the working directory |
| `,r` | Refresh |
| `,C` / `,s` / `,X` | Continue, skip or abort a rebase, merge, cherry-pick, revert or `git am` that stopped |

In the message box, `,` types a comma, Esc leaves the box, and Alt+A
toggles amend.

The boxes for commit messages, which are the message box, the reword,
squash and split editors and the planner's message dialog, draw a faint
line in the 73rd column, so you can see where to break lines, as Vim's
`colorcolumn=+1` does with `textwidth=72`. The detail pane wraps the
messages it draws as Markdown to the same width. Set `text_width` in the
config file to move it, or to 0 to hide it and wrap drawn messages to
the pane. tergi doesn't break lines
for you while you type, but vim's `gq` does on request (see below).

### Vim keys in text boxes

Set `vim_keys = true` in the config file, or run "Use vim keys in text
boxes" from the command palette, to write commit messages with vim's
keys. They work in the message box, the reword and squash editors, and
the other text boxes with more than one line. One-line prompts and the
palette keep their usual keys, and Esc cancels them, as on vim's command
line.

Each box starts in insert mode, where keys type as usual. Esc goes to
normal mode, which has:

- the motions `h` `j` `k` `l`, the arrows, `w` `b` `e` `W` `B` `E`,
  `0` `^` `$` `|`, Home and End, `gg` `G`, `f` `F` `t` `T` `;` `,`,
  `{` `}`, `+` `-` and Enter, Space and Backspace;
- the operators `d`, `c` and `y` with any of those motions, `dd` `cc`
  `yy`, and the text objects `iw` `aw` `iW` `aW`;
- `x` `X` `D` `C` `s` `S` `Y` `p` `P` `J` `~` `r`, counts, `u` and
  Ctrl+R;
- `gq` with any motion, `gqq` and `gqgq`, which break lines to fit the
  text width and join the lines of each paragraph, and `gw`, which does
  the same but leaves the cursor where it was;
- `i` `a` `I` `A` `o` `O` to go back to insert mode;
- `v` and `V` to select characters or whole lines.

In visual mode, the motions and `iw` `aw` `iW` `aW` move one end of the
selection, and `o` goes to the other end. `d` `x` `c` `s` `y` `J` `~`
`u` `U` `r` `p` `P` work on the selection, and `X` `D` `C` `S` `R` `Y`
on its whole lines. `gq` and `gw` format its lines. `I` and `A` insert
before or after it. `v` and `V`
switch between the two kinds of selection, the same key again leaves
visual mode, and so does Esc.

`ZZ`, `:wq` and `:x` commit or save, as Ctrl+Enter does. `ZQ`, `:q` and
Esc in normal mode leave the message box, or cancel the editor or
dialog. The mode shows at the right of the box's title, and in
terminals that can change it, the cursor is a block in normal mode and
a bar in insert mode. The one-line prompts and the palette, which
are always typing, get the bar too.

Deletes and yanks go into one register that all the boxes share. It's
not the system clipboard. There's no block selection (Ctrl+V), no `gv`,
no `.` to repeat, no named registers, no search and no counts before
`i`, `a`, `o` or `v`. The
keys follow Neovim's defaults where Vim's differ, so `Y` yanks to the
end of the line, and `G` and `dd` keep the cursor's column.

`gq` formats as Neovim does in a git commit message: paragraphs end at
blank lines, and a list item, a line that starts with `-`, `*` or `+`
or a number and `.`, `)`, `:`, `]` or `}`, followed by a space, starts
a paragraph of its own. The item's other lines are indented to line up
with its text, and an indented paragraph keeps its indent. Without a
text width, `gq` breaks lines at 79 columns, as Vim does.

### On a commit in the history

| Key | What it does |
| --- | --- |
| `.r` | Reword |
| `.s` / `.f` | Squash or fix up into the parent |
| `.d` | Drop |
| `.e` | Stop at the commit so you can edit it |
| `.E` | Edit the commit's contents: take it off the branch with its changes staged and its message in the message box |
| `.S` | Split the commit in two: pick the changes that go into a new commit before or after it |
| `.` Ctrl+K / Ctrl+J | Move the commit up or down |
| `.A` | Amend the staged changes into this commit |
| `.i` | Open the rebase planner from this commit |
| `.b` / `.t` | New branch or tag here |
| `.B` | The menu of the branch whose head is the commit, as in the sidebar. With several, a menu of them, each with its own. |
| `.T` | The same for the tags at the commit |
| `.` Space | Check out the commit, detaching HEAD |
| `.C` / `.V` | Cherry-pick or revert |
| `.F` | Fast-forward the current branch to here, if the commit is ahead of it |
| `.R` | Rebase the current branch onto this commit |
| `.X` | Reset the current branch to here |
| `.y` | Copy the hash |

Reword and squash open the message for editing at the top of the detail
pane, where the commit's message is normally shown. Ctrl+Enter saves it
and Esc cancels.

On the working directory, the first entry of the history, `.c`, `.a`,
`.u` and `.S` write a commit message, stage or unstage everything, and
stash your changes, as in the git menu.

On a stash, in the history or the sidebar, `.` Space applies it, `.g`
pops it and `.d` drops it. `.H` hides it from the history, or shows it
again.

In the sidebar, Space folds a section. On a branch or a remote branch,
`.` Space checks it out, `.b` makes a new branch there and `.R` rebases
the current branch onto it, as on a commit in the history, and `.M`
merges it into the current branch. `.m` renames a branch, and `.d`
deletes it, after asking. If git won't delete it because it isn't fully
merged, tergi asks again whether to delete it anyway. `.H` hides the
selected branch or remote branch from the history, or shows it again.
`.F` on a remote fetches just that remote, from a dialog that only asks
whether to prune. On a tag, `.P` pushes it to the remote that `git push`
would push to, `.b` makes a new branch there, and `.d` deletes it.

### On several commits in the history

Press `v` to start selecting a range of commits, then move with `j` and
`k`. Shift with the arrow keys, or Shift with a click, selects a range
too. Space adds the commit under the cursor to the selection, or takes
it out, and so does Ctrl with a click. While no range is running, `j`
and `k` move without changing the selection, so you can pick commits
that aren't next to each other.

A range adds to the commits you picked before it. While it runs, Space
keeps it, so that moving no longer changes it, and `v` cancels it. Esc
ends the whole selection, and so does a click without Shift or Ctrl.

| Key | What it does |
| --- | --- |
| `.s` | Squash them into one commit, with a new message |
| `.f` | Fix them up into the oldest, keeping its message |
| `.d` | Drop them |
| `.C` / `.V` | Cherry-pick or revert them |
| `.y` | Copy their hashes |

Squash, fixup and drop only work on commits of the current branch.
Squash and fixup move the selected commits down to the oldest of them,
past the commits in between, which keep their order. That can make the
rebase stop with conflicts, as it would if you reordered the commits by
hand.

While commits are selected, the detail pane shows the changes from the
commit at the bottom of the selection to the one at the top, whatever
is selected in between. They can
be on different branches, so this is how you compare any two commits.
It compares the two snapshots, as `git diff A B` does. So the changes
that the bottom commit made itself aren't part of it. Click the `From`
or `To` line to copy that commit's hash.

## Hiding branches and stashes

Hide a branch with `.H` in the sidebar when its commits get in the way.
Its commits leave the history, unless another ref you can see leads to
them, and its label goes away. The sidebar still lists it, with a `⊘` in
front. Press `.H` on it again to bring it back, or run "Show all hidden
branches and stashes" from the command palette.

Stashes work the same way. Press `.H` on one in the sidebar or the
history to hide it. tergi remembers which stash it was even when pushing
or dropping other stashes changes its `stash@{n}` name.

The checked out branch can't be hidden, since HEAD shows its commits
anyway. tergi remembers hidden branches for each repository, even when
the branch is deleted, so a remote branch you hid stays hidden when a
fetch brings it back. They are saved in
`~/.local/share/tergi/state.redb`, or under `XDG_DATA_HOME` if you set
it, and not in the repository.

## Rewriting history

The single-commit actions above run `git rebase -i` for you, without
opening an editor. The rebase planner (`.i`) lets you plan several
changes at once. Set an action for each commit with `p`, `r`, `s`, `f`,
`d` or `e`, reorder with Ctrl+J and Ctrl+K or the mouse, and press
Enter to run it. Esc cancels the plan. tergi asks for the new messages
for rewords and squashes before it starts.

Local changes are stashed during a rebase and restored at the end.

`.E` edits what a commit contains. tergi takes the commit off the
branch, stages its changes and puts its message in the message box, so
you can unstage or change what you like before you commit again. The
new commit keeps the old one's author and author date. For the latest
commit this is a soft reset, and your other changes stay where they
are. For an older one, tergi starts a rebase that stops at the commit,
and committing continues it once nothing is left to commit. To split
the commit, leave part of it unstaged: the rebase waits until you have
committed the rest too.

`.S` splits a commit in two without touching your index or working
tree. The detail pane shows the commit, and the other panes fade until
you are done. Pick files, hunks or lines with Space (or select lines
with `v` first), then press `b` to put them in a new commit before the
commit, or `a` to put them in one after it. You write the new commit's
message, which starts with the commit's `Co-authored-by` lines. The
rest of the changes keep the commit's message, and both commits keep
its author and author date. Esc stops without changing anything. Since
Space picks changes here, `f` folds or unfolds the file. While
splitting, a renamed file shows as a deleted file and an added one.

Ranges that contain merge commits are refused, because tergi doesn't
try to recreate merges.

If a rebase stops on a conflict, the conflicted files appear at the top
of the working directory. Resolve each one from its menu with `.O`
(ours) or `.T` (theirs), or edit it and mark it resolved with `.M`.
Then press `,C` to continue, or `,X` to abort. The banner's
buttons do the same.

## Remotes and passwords

`,F` opens the fetch dialog, which has a box to check for each remote
and one for `--prune`. Move with `j` and `k`, check or uncheck with
Space or a click, and press `F` again, or Enter, to fetch. The dialog
starts with the choices of the last fetch, even in a new run of tergi.
It remembers them for each repository, in the same place as the hidden
branches. A remote added since then starts out checked. Fetching one
remote from the sidebar shares the prune choice with this dialog.

`,P` opens the push menu for the checked out branch. `P` pushes it to
its upstream and `f` force pushes it with `--force-with-lease`. A
branch without an upstream asks which remote to push to first, and the
branch it creates there becomes the upstream. New branches start
without one, even when made from a remote branch. `t` opens a dialog
that pushes to any one of the remotes, or to all of them. Enter on a
remote pushes there. It has a `--set-upstream` box, to make the branch
on that remote the new upstream, and a `--force-with-lease` box. They
start out unchecked each time, except that the upstream box is checked
for a branch without an upstream.

Set upstream (`.u` on a branch in the sidebar) takes a name like
`origin/main`. If the remote has no such branch yet, tergi offers to
push the branch there to create it.

Fetch, pull and push run the `git` command, so your credential helpers,
SSH config and hooks all work as usual. tergi never asks for passwords
or passphrases itself. Store HTTPS credentials in a credential helper,
and load SSH keys into ssh-agent. If git or ssh needs to ask for
something, the operation fails and the error says what it wanted. The
same happens when ssh meets a host it doesn't know yet. Connect to it
once with `ssh` in a terminal to add its key to `known_hosts`.

If you have set `SSH_ASKPASS` to a graphical program, ssh uses it for
its questions.

GPG and SSH signing work if your agent can ask for the passphrase
without the terminal, for example with a graphical pinentry. A
terminal pinentry such as `pinentry-curses` can't draw while tergi
owns the screen.

## Watching for changes

tergi watches the working tree and the `.git` directory and refreshes
by itself when files change, including changes made by other programs.
On Linux it skips ignored directories such as `target/` and
`node_modules/`, so it doesn't use up inotify watches on them. If
watching fails, tergi falls back to checking every few seconds and says
so in the status bar. It also refreshes whenever the terminal window
gets focus.

## Coming back after the terminal restarts

Some terminals, such as [Rex](https://www.superlogical.com/rex/docs),
can start the programs in their panes again after the terminal itself
restarts. tergi tells such a terminal how to open it again, with the
[Program Resume Protocol](https://www.superlogical.com/rex/docs/build/program-resume):
the command is `tergi` and the full path of the repository. It takes
the command back when you quit with `q`, but not when it ends because
the terminal closed. Only the repository comes back, not the selection
or a commit message you were writing.

Rex only runs a command that a rule in its config trusts. This rule
trusts tergi in any repository under your home directory:

```lua
rex.set("resume.trust.tergi", {
  command = { "tergi", rex.match.under("~") },
})
```

A rule with `detect = true` doesn't help, because Rex prefers the
command tergi reports. If you start tergi by its path rather than from
your `PATH`, the command has that path, and the rule has to name it.

## The terminal's tab

tergi sets the terminal's title, which most terminals show on the tab,
to the repository, its branch and what's going on in it:

```
tergi: project (main) · rebasing 2/5 · 1 conflict · Pull…
```

An operation shows up there once it has run for half a second. When
tergi quits, or runs your editor, or stops for Ctrl+Z, it gives the
terminal its old title back. Terminals without xterm's title stack, such
as Rex and Ghostty, go back to their default title instead. Set
`terminal_title = false` to leave the title alone.

tergi also tells the terminal what it's doing, with the
[Program Status Protocol](https://www.superlogical.com/rex/docs/build/program-status):
working on an operation, done with one that took a few seconds, failed,
or waiting for you to finish a rebase, merge, cherry-pick, revert or
`git am`.
In Rex, a tab that isn't focused shows a spinner or a mark for it.
Done and failed last until you next press a key or click in tergi.
Terminals that don't know the protocol ignore it.

## Configuration

tergi reads `~/.config/tergi/config.toml` on Linux. On macOS it uses
the same path under `~/.config`. Every setting is optional.

```toml
theme = "one-half-dark" # "terminal" in Rex; see the list below
context_lines = 3       # lines of context around each change
tab_width = 4
relative_dates = true   # "3 days ago" instead of a date in the history
rainbow_identifiers = true  # give each name in code a color of its own
vim_keys = false        # vim's keys in commit messages, see above
text_width = 72         # where commit messages wrap and their guide goes, 0 for none
terminal_title = true   # name the repository and branch in the terminal's title
```

You can also change each setting from the command palette (Ctrl+P).
The commands are "Choose theme…", "Set context lines…", "Set tab
width…", "Set commit message width…", "Show full dates in history" (or "Show relative dates in
history"), "Color identifiers by name" (or "Stop coloring
identifiers by name"), "Use vim keys in text boxes" (or "Stop
using vim keys in text boxes"), and "Stop setting the terminal's title"
(or "Set the terminal's title"). tergi saves the change to the config file. It only rewrites the line for that setting,
so your comments and the rest of the file stay as they are.

tergi watches the config file while it runs, so edits you make by hand
take effect right away. If an edit leaves the file broken, for example
with a TOML syntax error or a theme that doesn't exist, tergi keeps the
settings it had and says so in the status bar. If the config file is a
symlink, tergi writes to the file the link points to.

## Themes

Each theme uses the colors that a popular color scheme publishes, and
syntax colors that follow the scheme's own. For now, only C, C++,
CMake, Groovy, HTML, Java, JavaScript, HipHop.js, TypeScript, JSON, Kotlin, Python, Rust, Scala, Swift, shell scripts, fish scripts,
Dockerfiles, Makefiles, Zig, LLVM IR, Lua, Verilog, SystemVerilog, VHDL, Racket, Rhombus, Scribble, Emacs Lisp, TeX, LaTeX, TOML, YAML,
XML, Markdown and `.gitignore` files get syntax colors, and so do XML DTDs. To try them out, press Ctrl+P and run "Choose theme…". The
theme changes as you move through the list. Press Enter to keep one
and save it to the config file, or Esc to go back.

Names in C, C++, CMake, Groovy, Java, JavaScript, HipHop.js, TypeScript, Kotlin, Python, Rust, Scala, Swift, shell, fish,
Dockerfile, Makefile, Zig, LLVM IR, Lua, Verilog, SystemVerilog, VHDL, Racket, Rhombus, Scribble and Emacs Lisp code get a color picked from
the name itself, so each use of a variable has the same color. So do the keys in JSON, TOML
and YAML files, the names that the declarations of an XML DTD declare or use, and
the names of LaTeX's environments. Keywords keep their own color. Each
theme has its own set of these colors. To draw the other names in the
text color instead, set `rainbow_identifiers = false`.

| Name in the config | Theme |
| --- | --- |
| `ayu-dark`, `ayu-mirage`, `ayu-light` | [Ayu](https://github.com/ayu-theme/ayu-colors) |
| `catppuccin-latte`, `catppuccin-frappe`, `catppuccin-macchiato`, `catppuccin-mocha` | [Catppuccin](https://catppuccin.com) |
| `dracula` | [Dracula](https://draculatheme.com) |
| `everforest-dark`, `everforest-light` | [Everforest](https://github.com/sainnhe/everforest) |
| `gruvbox-dark`, `gruvbox-light` | [Gruvbox](https://github.com/morhetz/gruvbox) |
| `kanagawa-wave`, `kanagawa-dragon`, `kanagawa-lotus` | [Kanagawa](https://github.com/rebelot/kanagawa.nvim) |
| `nord` | [Nord](https://www.nordtheme.com) |
| `one-half-dark`, `one-half-light` | [One Half](https://github.com/sonph/onehalf) |
| `rose-pine`, `rose-pine-moon`, `rose-pine-dawn` | [Rosé Pine](https://rosepinetheme.com) |
| `solarized-dark`, `solarized-light` | [Solarized](https://ethanschoonover.com/solarized) |
| `tokyo-night`, `tokyo-night-storm`, `tokyo-night-moon`, `tokyo-night-day` | [Tokyo Night](https://github.com/folke/tokyonight.nvim) |

`dark` and `light` also work. They mean `one-half-dark` and
`one-half-light`.

### The terminal's colors

The `terminal` theme ("Terminal" in the menu) takes its colors from the
terminal: its text and background colors, and its 16 ANSI colors.
tergi asks the terminal for them when it starts, when you come back
from an editor or from Ctrl+Z, when the terminal reports that it
switched between a dark and a light theme, and when tergi gets the
focus back. So the theme changes with the terminal's, at the latest
when you come back to tergi. A terminal that doesn't report all of
these colors gets One Half Dark's.

In [Rex](https://www.superlogical.com/rex/docs), `terminal` is the
default, so tergi matches the theme you chose in the app unless your
config names another one. tergi knows it's in Rex from
`TERM_PROGRAM=rex`. Other terminals report colors too, but often only
their built-in ones, so there you have to choose `terminal` yourself.

## terdown

terdown shows a Markdown document in the terminal, drawn the way tergi
draws commit messages, with syntax colors for the code in it.

```sh
terdown README.md
git show main:README.md | terdown
terdown docs   # pick from the documents in a folder
terdown        # or in the current one
```

It wraps the text to the terminal, but no wider than 100 columns (see
below), and reads the file again whenever it changes, so it can show a
document beside the editor you're writing it in. Headings come after
`#` marks that say their level, links are followed by their addresses,
and GitHub's alerts, such as `> [!NOTE]`, get a label and a color.

| Key | What it does |
| --- | --- |
| `j` / `k`, arrows, Enter | Scroll by a line |
| Space / `b`, Page Down / Page Up | Scroll by a page |
| `d` / `u`, Ctrl+D / Ctrl+U | Scroll by half a page |
| `g` / `G`, Home / End | Go to the top or the bottom |
| `}` / `{` | Go to the next or the previous heading |
| `h` / `l`, left and right arrows | Scroll sideways, for wide code and tables |
| `0` | Scroll all the way back to the left |
| `/` / `?` | Search down or up |
| `n` / `N` | Go to the next match, or the one before |
| Tab / Shift+Tab | Go to the next link, or the one before |
| Enter | Follow the link that Tab went to |
| Backspace, Ctrl+O | Go back to where you followed a link from, or to the folder |
| `r` | Read the file again |
| Esc | Clear the search and the link, or if there's none, go back to the folder or quit |
| `q` | Quit |

A search looks through the text as it's drawn, so it finds a link's
text and address but not the `*` around a word, and it finds a phrase
even where a line wraps in the middle of it. It ignores case unless
what you type has a capital letter. As you type, the view goes to the
first match, every match gets a yellow background, and the bar counts
them. Enter keeps the search, Esc goes back to where you were, and
Enter with nothing typed searches for the last thing again. `n` goes
on from the match it's at, or from the top of the screen if you've
scrolled away from it.

Links to other Markdown files open in terdown, and Backspace comes back.
They work as they do on GitHub: a path starts from the document's
folder, or from the top of the repository if it starts with `/`, a
folder opens its README, and the part after `#` goes to the heading
with that anchor. `terdown --anchor usage README.md` starts at a
heading too.

A click on a link follows it too, and the wheel scrolls, sideways with
Shift. Dragging selects text, which terdown copies to the clipboard
when you let go, through the terminal (OSC 52), so the terminal has to
allow that. Rex does, and so do most others, some only after a setting.
A paragraph comes out on one line, without the list markers and quote
bars in front of it. Most terminals still select text their own way
with Shift held. When its output isn't a terminal, terdown prints the
document as plain text.

For a folder, terdown shows a tree of the Markdown files in it and in
its folders. Enter or a click opens a file, and Esc comes back to the
tree. A folder's README comes first. In a git repository, the tree
leaves out what git ignores, and anywhere else, hidden folders.
Repositories inside the folder start folded. The tree fills as files are
found, and follows files that come and go.

| Key | What it does in the tree |
| --- | --- |
| `j` / `k`, arrows | Go down or up |
| Space / `b`, `d` / `u`, `g` / `G` | Go by a page or half a page, or to an end |
| Enter | Open the file, or fold or open the folder |
| `l` / `h`, right and left arrows | Open the folder or file, or fold the folder or go out to it |
| `Z` | Fold all folders, or open them all |
| `/` | Show only the files whose paths have some text in them |
| `r` | Look for files again |
| Esc | Clear the filter, or quit if there's none |
| `q` | Quit |

The first file that the filter finds is selected as you type, the arrows
go to the others, and Enter opens one. It ignores case as a search does.
When its output isn't a terminal, `terdown docs` prints the paths of the
files instead.

In Rex, Ctrl+click opens a link in a new terdown in a new pane to the
right, and Ctrl+Shift+click in one below. The same goes for files in the
tree. A link to a web page opens in
the browser of the computer that shows Rex, even over SSH. Outside Rex,
terdown opens only documents, and Ctrl+click follows a link in place.

terdown uses tergi's config file, for the theme and for
`rainbow_identifiers` and `terminal_title`. It has a setting of its
own:

```toml
[terdown]
text_width = 100  # where documents wrap, 0 for the terminal's width
```

It never changes the file, and it picks up changes to it as tergi does.

## terdiff

terdiff shows the differences between two files, or between two
folders, the way tergi's detail pane shows a commit. It's that pane on
its own, with the same word marks, syntax colors and side-by-side view
(`t`), and it reads the files again whenever they change, so it can
show a diff beside the editor that makes it.

```sh
terdiff old.rs new.rs
terdiff before/ after/
terdiff <(git show main:src/lib.rs) src/lib.rs
```

The keys and the mouse work as in [the detail pane](#the-detail-pane),
except that there's no history to go back to. `.o` opens the file on
the new side in your editor, `r` compares again, and `q` quits.

When one side is a folder and the other a file, the file is compared
with the one of the same name in the folder, as `diff` does.
`/dev/null` stands for no file, so the other file shows up as added or
deleted. `-` is standard input. In folders, links to files count as the
files, and `.git` folders are left out.

`--label` names a side in place of its path, as `diff --label` does:
the first time for the old side, the second for the new one. The name
also picks the language to color a file in. That's what `git difftool`
needs, since it gives one side as a temporary file:

```ini
[diff]
    tool = terdiff
[difftool "terdiff"]
    cmd = terdiff --label "$MERGED" --label "$MERGED" "$LOCAL" "$REMOTE"
```

Then `git difftool` shows each changed file in turn, and `git difftool
-d` shows them all at once. terdiff uses tergi's config file, for the
theme and the other settings of the detail pane.

## tess

tess is a pager, like less. It shows a file, or text piped to it, with
less's and vim's keys. It doesn't wrap long lines: they go on past the
edge of the terminal, and the view scrolls sideways to them. It colors
code the way tergi does.

```sh
tess src/main.rs
cargo build 2>&1 | tess
git show main:src/lib.rs | tess -l rust
```

A file's name, or its `#!` line, picks the language to color it in.
Text from a pipe has no name, so `-l` (`--lang`) names its language: a
name or an extension, such as `rust`, `rs`, `python` or `toml`, as
Markdown's code blocks name them. `-l text` turns the colors off.
The bar shows the language. `-N` (`--line-numbers`) numbers the lines.

| Key | What it does |
| --- | --- |
| `j` / `k`, arrows, Enter | Scroll by a line |
| Space / `b`, Page Down / Page Up | Scroll by a page |
| `d` / `u`, Ctrl+D / Ctrl+U | Scroll by half a page |
| `g` / `G`, Home / End | Go to the top or the end |
| `h` / `l`, left and right arrows | Scroll sideways |
| `H` / `L` | Scroll sideways by half the screen |
| `0` / `$` | Scroll all the way to the left, or to the end of the longest line on screen |
| `/` / `?` | Search down or up |
| `n` / `N` | Go to the next match, or the one before |
| `#` | Show or hide line numbers |
| `r` | Read the file again |
| Esc | Clear the search, or quit if there's none |
| `q` | Quit |

A number before `j`, `k`, `h`, `l` or the arrows repeats them, as in
vim: `20j` scrolls 20 lines. Before `g` or `G`, it goes to that line,
as in less: `120g`.

Text from a pipe shows as it comes. Once you go to the end, the view
stays there as more comes, the way `tail -f` does, until you scroll up.
tess reads a file again whenever it changes, and keeps your place, or
stays at the end if you were there.

Search works as in terdown: it ignores case unless what you type has a
capital letter, the view goes to the first match as you type, and Enter
with nothing typed searches for the last thing again. A match doesn't
go past the end of a line, and there's no count of the matches.

The wheel scrolls, sideways with Shift, and dragging selects text,
which tess copies to the clipboard when you let go, as terdown does.
When its output isn't a terminal, tess copies its input there as it
is, as less does.

tess uses tergi's config file, for the theme, `tab_width`,
`rainbow_identifiers` and `terminal_title`, and picks up changes to it
as tergi does.

## Limitations

- tergi opens one repository at a time.
- There is no search, file history or blame yet.
- Merge conflicts are resolved by picking a side or editing the file.
  There is no three-way merge view.
- terdiff doesn't look for renamed files in folders, and can't show a
  patch, such as `git diff` prints, since it needs the whole files.
- tess shows escape sequences in its text, such as the colors of
  `git log --color`, as they are, and it reads all of a pipe, so a pipe
  that never ends fills the memory.

## License

MIT. See [LICENSE](LICENSE).

[1]: https://www.sublimemerge.com
