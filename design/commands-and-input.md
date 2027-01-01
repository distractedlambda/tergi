# Commands, keys and the mouse

Everything the user can do in tergi works from the keyboard and the
mouse, and most things also show up in a right-click menu, the `?` help,
the hint bar and the command palette. This document explains how one
list of actions drives all of these, how dialogs work, and how mouse
clicks find what they hit.

Commands and actions are in `src/app/cmd.rs`. Key and mouse handling is
in `src/app/input.rs`. Layout and hit regions are recorded in
`src/ui/draw.rs`.

## Commands

`Cmd` lists every action the user can take, such as `Stage(Unit)`,
`Reword(ObjectId)` or `Fetch`. A command carries everything it needs as
data. It can then wait in a menu or a dialog, and still mean the same
thing when it finally runs. `App::run_cmd` runs a command.

A command never holds a row number or a list index, because the lists
can change while it waits. It holds a commit id, a ref name or a path
instead. `background-work.md` explains why.

## One list of actions

Each pane builds a list of `ActionDef`s from its current selection:
`history_actions`, `detail_actions`, `sidebar_actions`, plus fixed lists
for the message box, the editor for reword and squash messages, the
planner, and splitting a commit (`split_actions`, see
`rewriting-history.md`). `App::actions` picks the list for
the focused pane. While a commit is being split, `split::allows` also
filters every list, and `run_cmd` refuses the commands it doesn't
allow. `global_actions` adds the ones that work everywhere,
such as the palette and quit. `repo_actions` lists the git operations on
the whole repository, such as fetch, push and stage all.

An `ActionDef` has an optional key, a label, a command, the `via` that
says what comes before its key, and three flags:

- `enabled`: whether it can run now. Disabled actions are shown greyed
  out in menus.
- `menu`: whether it appears in the right-click menu.
- `hint`: whether it appears in the hint bar at the bottom.

`via` is one of three things. The keys of `Direct` actions work by
themselves. These are movement keys like `l` and `h`, Space for
folding in the detail pane and selecting commits in the history, `v`
for selecting lines or commits, and the global keys. `Dot`
actions act on the selection. Their keys only work in the menu that `.`
and the right mouse button open, so that letters like `d` can't clash
with movement. `Comma` actions are the
ones in `repo_actions`. Their keys work in the git menu that `,` opens.
The planner is the exception. Its actions are `Direct` and also in its
right-click menu, because setting actions on its rows is all it does.

That one list is used in six places:

- **Keys.** `handle_key` looks the key up in the focused pane's list,
  then in the global list. It runs the first enabled match whose `via`
  is `Direct`.
- **The right-click menu.** `open_context_menu` shows the pane's actions
  that have `menu` set. The `.` key opens the same menu near the
  selected row.
- **The git menu.** `,` runs `Cmd::RepoMenu`, which shows
  `repo_actions`. It works in every pane, whatever is selected there,
  and in the planner. Only the text boxes take it as text.
- **The hint bar.** `draw_bottom` shows the actions with `hint` set, as
  many as fit, and each one can be clicked. Each key is shown with what
  comes before it, such as `.r` or `,F` (`ActionDef::keys_label`).
  The global hints go at the right end, so that a pane with many hints
  can't push them off.
- **The help menu.** `?` shows `all_actions`, which is the pane's list
  plus the global one and the git menu. A command that is in more than
  one appears once if its key is the same. The help menu shows each key
  with what comes before it. Pressing a key there runs nothing, because
  a key can mean one thing after `.` and another after `,`.
- **The command palette.** Ctrl+P shows the enabled actions from
  `all_actions` and filters them with `util::fuzzy_score`.

Because the lists are built from the selection, the labels can say what
an action will do. The detail pane says "Stage hunk" or "Discard lines"
depending on what the cursor is on.

An action has the same key in every list that offers it, so that its
key only has to be learned once. `.` Space checks out, `.b` makes a
new branch and `.R` rebases the current branch onto what is selected,
whether that is a commit, a branch or a remote branch, and `.S` on the
working directory's row stashes the changes as `,S` does. Case
tells related actions apart: `.b` and `.t` make a branch or a tag at a
commit, and `.B` and `.T` open the menus of the branches and tags that
are already there. A key in a menu can be any key but plain `j`, `k`
and `q`, which `overlay_key` takes for moving and closing first.

## Esc

Esc backs out of whatever is open. In a text box it cancels or leaves
the box, and in a menu or dialog it closes it. In the planner it
cancels the plan. In the history it ends a selection of commits. In the
detail pane, it first ends a line selection and then backs out one
level, like `h`, until the cursor is at the file level. `diffs.md`
explains the levels. Elsewhere it does nothing. The git menu has its
own key, `,`, so that it opens the same way however deep the cursor is
and whatever is selected.

Leaving the message box for the detail pane, with Esc, Ctrl+C or
Shift+Tab, puts the cursor on the box's row there (`App::set_focus`),
so that `j` goes on into the files and `.a` goes back in. A click in
the box edits it where the click was.

To add a feature, add a `Cmd` variant, put an `ActionDef` for it in the
right pane's list, and handle it in `run_cmd`. Its key, menu entry, help
entry and palette entry then all come from that one place.

## Vim keys

With `vim_keys` on, the text boxes with more than one line take vim's
keys (`ui/textarea/vim.rs`). Each `TextArea` keeps a `vim::State` with
its mode, the command being typed and its undo history, and the
callers pass `App::register` to `TextArea::handle_key_with`, so that
all the boxes share one register. Single-line boxes and the palette
ignore it and stay modeless. Insert mode hands most keys to the
modeless `TextArea::handle_key`, so typing works the same either way.

A box starts in insert mode. The dialogs and the reword editor make a
new `TextArea` each time they open. The message box lives on, so
`handle_input` puts it back in insert mode once it loses the focus, and
`TextArea::clear` after a commit starts it over with nothing to undo,
unless the text was changed while the commit ran (`background-work.md`).
Normal mode answers Esc, `ZQ` and `:q` with `Outcome::Cancel`, and
`ZZ`, `:wq` and `:x` with `Outcome::Submit`, so the callers handle them
as they handle Esc and Ctrl+Enter. In insert mode, Esc only changes the
mode, so `App::actions` drops the Esc hint there. `App::cursor_mode`
tells the main loop which cursor shape to ask for. It's the box's mode,
or insert mode for a one-line prompt or the palette, which are always
typing. It's apart from `App::vim_mode`, which stays `None` for those,
because Esc there still closes them.

The code follows Vim's own functions, and their comments name them:
`fwd_word`, `end_word`, `findpar`, `current_word`, `do_pending_operator`,
`op_delete`, `do_put`, `do_join` and others. It copies their odd corners
too, such as `cw` on a word acting like `ce`, an exclusive motion that
ends at the start of a line stopping at the end of the line before, and
`d}` taking whole lines. `curswant`, the column that `j` and `k` aim for, is brought up to
date before each key, as Vim's `normal_check` does. Undo keeps the whole
text before each change, which is simple and fast enough for commit
messages, and puts the cursor where Vim's `u_undoredo` would. `emptied`
stands for Vim's `ML_EMPTY`, the flag for a buffer whose lines were all
deleted, which changes what later deletes put in the register.

Visual mode keeps the selection's fixed end in `State::visual` and the
other end at the cursor. As in Vim, the cursor can go past the last
character there, onto the line break, which `check_cursor` and
`coladvance` allow in visual mode as they do in insert mode. The keys
that act on a selection go through `visual_region`, which is the visual
part of Vim's `do_pending_operator`: it turns the selection into the
start, end and `Oap` of a region, with a line break in it becoming the
start of the next line, and leaves visual mode. Then `apply_op`, which
the operators after motions use too, deletes, changes or yanks it.
`Oap::visual` turns off what Vim does only for motions, such as `d}`
taking whole lines. `p` in visual mode deletes the selection and puts
the register in its place, following Vim's `nv_put` and the parts of
`do_put` it uses. `TextArea::render` draws the selection, with one more
cell where it takes a line break, from `vim::selected`. A paste or
`set_text` leaves visual mode first, so the selection is always on the
text.

`gq` and `gw` format lines, as Vim's `op_format`, `format_lines` and
`internal_format` do, with the settings that Neovim's gitcommit
ftplugin gives: 'textwidth' is the box's `TextArea::text_width`, or 79
without one, as Vim's `comp_textwidth` makes it for `gq`.
'formatoptions' comes to `tjln`, so there's no formatting of comments,
and 'formatlistpat' is gitcommit's `^\s*\d\+[\]:.)}]\s\+\|^\s*[-*+]\s\+`,
which `number_indent` matches by hand. 'joinspaces' is off. Formatting
also acts as if 'autoindent' and 'expandtab' were on, though typing
doesn't indent, so an indented paragraph keeps its indent and the
indents it makes are spaces. Each paragraph, which ends at a blank
line or before a list item, is joined into one line, which is then
broken at the last blanks that fit. The first line after the break of
a list item lines up with the item's text, and the others follow the
line before them. The code keeps Vim's odd corners: a paragraph that
grows past three times the width is formatted before the rest is
joined, `gqq` formats one line without joining it to the next, and a
word too long to fit breaks at the first blanks after it. `gq` leaves
the cursor on the first non-blank of the last line it formatted. `gw`
follows the cursor's position through each break and join, as Vim's
`mark_col_adjust` moves its `saved_cursor`, and puts it back there.
Undo puts the cursor back where `gq` was typed, if that is among the
lines it worked on, which Vim saves for undo even where nothing
changed. `Change::range` records them for `place_in_range`, which
follows `u_undoredo` more closely than the guess that other changes
need. Comment leaders aren't recognized, since the box doesn't know
git's comment character.

One thing is on purpose not as in Vim. Vim's normal mode puts the
cursor on the last column of a tab, and caches that column in a way
that later commands can see stale. The text box draws the cursor on the
first column, so the vim code takes that column, as Vim does with
`'list'` set.

`tests/vim_props.rs` checks all this against Neovim. It makes random
text, a random cursor and register, and random keys, runs them in a
`TextArea` and in `nvim --headless` with `tests/vim_props.lua`, and
compares the text, the cursor and the register. It skips itself when
there's no `nvim`, and the dev image has one. The Lua script sets the
options that make Neovim behave like the text box (`tabstop=4`,
`noautoindent`, `list` and others), and the comments in both files
explain the keys the test leaves out because Neovim's answer depends
on things a person typing wouldn't see, such as Home and `|`, and `A`
in visual mode. Unit
tests in `vim.rs` cover those, and the keys that leave the box.

`gq` and `gw` get cases of their own, with longer lines of words,
indents, list markers and blank lines, and a text width from 5 to 30,
so that lines break often. For them the Lua script sets gitcommit's
'formatoptions' and 'formatlistpat', and 'autoindent' and
'expandtab', which would change what typing does, so these cases type
nothing. Neovim gets their commands one at a time, as a person types
them, and the script calls `winrestview()` between them. Formatting
can leave a stale column in Neovim's cursor cache, which the next `j`
or `gg` would use, and that clears it.

## The guide in message boxes

A `TextArea` with a `text_width` draws a line, `│` in the theme's
`guide` color, in the column after that width, as Vim's
`colorcolumn=+1` marks it. The app sets the width from the
`text_width` setting on every box that edits a commit message: the
message box, the editor for rewording, squashing and splitting, and
the planner's message dialog, which are all the boxes with more than
one line. `apply_config` updates the boxes that are open when the
setting changes. `TextArea::render` draws the guide after the text and
relative to the sideways scroll. It leaves out the rows of lines that
reach past it: there it would be a `│` between two words, which looks
like one more character, and the long line shows that it's long by
itself. It keeps the background of its cells, so the visual selection
still shows through. The terminal cursor is drawn on top of it.

## Confirming

Commands that can lose work ask first. `run_cmd` calls `confirm_for`,
which returns a title, a message and a button label for commands such as
discarding changes, dropping a commit, a hard reset, deleting a branch,
tag or stash, and aborting a rebase. If it returns one, `run_cmd` opens
a `Confirm` dialog whose button runs `Cmd::Confirmed(the command)`, and
`run_cmd` runs that one without asking again.

The message names what will be lost, such as the files a discard will
throw away. Some commands are adjusted before the dialog opens, so the
dialog and the action agree. Discarding a whole section turns into
discarding the files the dialog lists (see `staging.md`).

Some commands only find out that they need to ask again once git has
refused. Deleting a branch asks once, then runs `git branch -d`, which
deletes only a branch that is fully merged. Git decides that against
the branch's upstream or HEAD, by rules that have changed between
versions, so tergi doesn't check it itself. When git refuses, the
operation fails with a `Refused` error, which says why and holds the
command that forces it: `Cmd::DeleteBranch` with its flag set, which
runs `git branch -D`. `on_op_done` doesn't count that as a failure. It
calls `offer_force`, which puts the reason in the status bar and opens
a second `Confirm` dialog with the question `confirm_for` has for the
forcing command. That comes after the user may have moved on. If a menu
or dialog opened in the meantime, the question would go on top of it,
and a key meant for that one, such as Enter, would answer it. So then
only the status bar says why the branch is still there.

## Names in dialogs

The text of a dialog draws the names of branches, remotes, tags,
commits, stashes and files in the color of code in commit messages
(`Theme::code`), and the words around them in the dialog's text color.
The text is a `Prose` (`src/ui/prose.rs`), in which the code that
builds the dialog marks each name as it puts it in:

```rust
prose!["This deletes ", Name(b), " on ", Name(r), " for everyone."]
```

Names are never found by reading them back out of a string, because a
ref name, a path or a stash message can have any character in it. A
stash is named by its message, without quotes. The color shows where
it starts and ends, as code spans in commit messages don't show their
backticks. `draw.rs` picks the colors while it draws, so a dialog that
is open when the theme changes, as when the config file is edited,
gets the new ones. `Prose::wrap` breaks the text into lines at spaces,
and `text::put_prose` draws each line.

The message of a `Confirm` dialog, the hint of an `Input` box, the
headings of the fetch and push dialogs and the text of a `Message` are
all `Prose`. A `Message` mostly shows an error from git, which stays
plain. The errors that the app writes itself and that name something,
such as a branch that isn't checked out any more, are `Prose`
themselves. `Prose` implements `std::error::Error`, so they go through
`anyhow` like any other error, and `App::show_error` keeps their names
with `Prose::from_error`. Menus, the titles in dialog frames, the rows
of the fetch and push dialogs, the hint bar and the status bar draw
names plainly.

## Overlays

Menus and dialogs are `Overlay`s, kept as a stack in `App::overlays`.
Only the top one gets keys and clicks. The kinds are:

- `Menu`: a list of actions, for right-click menus, the pull and push
  menus, help and the theme picker.
- `Confirm`: a yes or no question.
- `Input`: a text box with a `Purpose` that says what to do with the
  text, such as naming a branch.
- `Fetch`: the fetch dialog, a list of boxes to check, for all remotes
  or for one (`running-git.md`). Its rows are `Target::Checkbox`es. Space or a
  click checks one, and `F` or Enter fetches, as its Fetch button
  (`Cmd::SubmitInput`) does.
- `Push`: the dialog that pushes a branch to one remote or all of them.
  It is drawn like the fetch dialog, with `draw_choices`, but its list
  is one to choose from, and its two boxes come after it. Space or a
  click chooses a remote or checks a box, Enter on a remote pushes
  there, and `P` or its Push button pushes to the chosen one.
- `Palette`: the command palette.
- `Log`: the command log.
- `Message`: an error or other long message.

A menu that the mouse opens appears at the pointer, or below the button
that opened it, if there is one. A menu that the keyboard opens appears in the middle of
the screen, like the dialogs do. `App::by_mouse` says whether the input
being handled came from the mouse. The one exception is the right-click
menu. The `.` key opens it next to the selected row, because the menu
acts on that row.

Menus, the dialogs with lists, the palette and the planner keep how far
they are scrolled in a `ListScroll` (`src/ui/list.rs`). The wheel moves
it freely within the list, and can leave the selected row behind, as in
the history and the other panes. Code that moves the selection calls
`reveal`, which brings the row back into view. How many rows fit is only
known once a list is drawn, so drawing calls `fit` with the number. That
keeps the offset within the list, shows the selected row in the list's
first frame, and keeps it on the screen through a resize, unless the
user had scrolled away from it.

In a short window, the lists get shorter, down to one row. When that
isn't enough for the fetch and push dialogs, `draw_choices` leaves out
the blank lines and scrolls the options along with the list. Then it
leaves out the heading, and then the buttons. `DialogRoom` shares out
the lines of the other dialogs in the same way: first the blank lines
go, then an input box's hint, and the buttons only when nothing else
would fit. A question that still doesn't fit ends with `…`. The planner
leaves out the blank lines, the help and then the heading, so that it
always has rows. In a narrow window, menus
and the palette leave out keys, and dialogs the Cancel button.

A menu can preview its items. The theme menu sets `preview` to
`Cmd::RevertTheme`. Moving through the items runs each one's
`Cmd::preview`, which switches the theme without saving it. Closing the
menu without choosing runs `RevertTheme`, which puts the saved theme
back.

A menu item can open a submenu. Its command is `Cmd::Submenu`, which
holds the submenu's title and items, and it is drawn with a `▸` after
its key. Choosing it, by its key, Enter, `l`, the right arrow or a click,
pushes the submenu on top of the menu, which stays open under it, with
`Menu::submenu` set. The submenu is drawn beside the item that opened
it, to the right of the menu if it fits there and to the left
otherwise, so a menu has to have been drawn once (`Menu::area`) before
a submenu of it is placed well. Esc, `h` or the left arrow closes only
the submenu. Choosing anything else in it closes it and the menus it
is a submenu of (`close_menus`) before the command runs. The history
uses submenus, on `B` and `T`, for the branches and the tags at the
selected commit (`branches_action` and `tags_action`, through
`ref_submenu`): one branch gets one submenu with the same actions as
its row in the sidebar, and several get a `Branches` submenu with one
submenu for each. Tags work the same way, under `Tags`. Run from anywhere else, such as the palette,
`Cmd::Submenu` opens an ordinary menu.

Only the top menu records hits, as for any other overlay. A click that
misses it, but lands on a menu that it is a submenu of, closes the
submenus above that one and chooses the item under the click there
(`click_outside_menu`). A click outside all of them closes them all.

`submit_dialog` does what the top dialog is for and closes it, for its
key and its button alike. If that starts an operation while another one
runs, the dialog stays open as it is, with "Please wait" in the status
bar. `submit_edit` does the same for the message editor, and
`planner_start` for the planner. `Purpose::starts_op` says which input
boxes run an operation.

What the user wrote is kept in `App::draft` until the operation is done.
If the operation fails, `reopen_draft` opens it again under the error,
as it was: the plan of a rebase, a message in the editor, or an input
box. The user may have opened something else while the operation ran. So
a message whose commit isn't shown any more opens in a dialog instead,
a dialog goes under the ones that are open, and a plan waits in
`App::failed_plan` until no editor, split or other plan is open. A
rebase that stopped partway hasn't failed, and goes on with its own
copies of the messages. A split keeps its message itself, and so does
the message box.

An input box always ends with `submit_input` or `cancel_input`.
Cancelling the message for a reword or squash in the planner turns the
row back into a pick.

## Drawing and hit testing

`ui::draw::draw` works in two phases.

First, `layout` works out where everything goes and stores the
rectangles in `App::areas`. That covers the sidebar, the history, the
detail pane, the message box and the planner. Keyboard handling needs
these too, for example to know how far a page down should move. Layout
also brings scroll offsets back into range after a resize or a reload.

`z` zooms the focused pane (`Cmd::ToggleZoom`): it gets all of
`Areas::body`, which leaves the top bar, the banner and the hint bar in
place, because operations report their results and errors there. The app
only keeps a flag, `App::zoomed`, and not which pane it was. The zoomed
pane is always the one that takes the keys, so moving the focus while
zoomed shows the pane it moves to, and the focus can't end up on a pane
that isn't on the screen. `App::hidden_by_zoom` works out which panes
are hidden. The editor for commit messages counts as the detail pane,
and the planner hides every other pane. A hidden pane's frame is empty,
so nothing there is drawn, scrolled or clicked, but its inside keeps the
size it would have if it were the zoomed one. Code that scrolls the
history to a commit while the detail pane is zoomed then gets it right
for when the history shows. While a pane is zoomed, the hint bar has a
hint for `z`, which says that the other panes are only hidden. Ctrl+B
ends the zoom if that hides the sidebar, since it's asking for it.
terdiff has one pane and no zoom.

The sidebar hides itself in a window of less than 100 columns, unless
the user showed it, and always in one of less than 40
(`App::sidebar_shown`). If it has the focus then and isn't zoomed, the
focus moves to the history, as when Ctrl+B hides it.
`App::leave_hidden_sidebar` does this after every event, because more
than the window's width can put the focus on a hidden sidebar: ending a
zoom does, and so does the message editor when it closes and gives the
focus back to the pane that had it.

The history and the detail pane are at least 22 columns wide. When that
leaves the detail pane with nothing inside its border, the two share the
place (`Areas::narrow`), and the one that takes the keys shows, as if it
were zoomed. `App::hidden` covers both cases.

The message box needs more than 8 lines in the detail pane. In a shorter
one it only shows while it has the focus, and then it takes up to two
thirds of the pane, like the editor for commit messages. Otherwise the
user would type into a box that isn't on the screen.

When the width of the detail pane changes, the commit message can wrap
to more or fewer rows. `layout` then scrolls so that the cursor's row
stays at the same place on the screen.

Then everything is drawn. Each thing that reacts to the mouse is
recorded in `App::hits` as a rectangle and an `input::Target`, while it
is drawn. Targets are rows (`HistoryRow(i)`, `DocRow(i)` and so on),
buttons that carry a `Cmd`, the dividers between panes, menu items, and
text boxes. The only buttons are in dialogs, the hint bar and the banner
for an operation that stopped. Everything else is done from a menu.

`target_at` looks up a click in that list, from the end, so whatever was
drawn last wins. Drawing a dialog clears the list first, so while a
dialog is open, nothing behind it can be clicked or lit up by the mouse.
A dialog also records its whole area as `Target::Overlay`. A click
inside the dialog that misses its buttons then does nothing, instead of
closing it.

So anything clickable has to be added to `hits` when it is drawn. A
button that is drawn but not recorded can't be clicked, and one that is
recorded but covered by something drawn later can't be reached either.

The mouse pointer shape comes from the same list. `pointer_shape` gives
a hand over buttons, a text cursor over text boxes and a resize arrow
over dividers. The main loop sends it to the terminal with OSC 22 when
it changes.

### Clicks

- A left click selects. Two clicks on the same cell within 400 ms count
  as a double click, which opens or checks out.
- A right click selects the row and opens its menu. A right click on
  one of the selected lines or commits keeps the selection, so the menu
  acts on all of them.
- Shift with a click in the history selects the commits from the
  selected one to the one clicked, on top of the commits picked before.
  Ctrl with a click adds the commit to the selection or takes it out
  (`rewriting-history.md` explains the two parts of the selection). A
  click without either ends the selection.
- Dragging over diff lines selects them. Dragging past the top or bottom
  edge scrolls (see "Scrolling during a drag").
- Dragging a hunk's header or the bar under it moves that edge of the
  hunk (see "Moving the edges of hunks" in `diffs.md`).
- Dragging a divider resizes the panes. Dragging a planner row moves it.
- Clicks are looked up in the hits of the last frame. The main loop
  always draws right before it takes a click, so the hits are up to date
  (see "Bursts of input" in `terminal-input.md`). Clicks on detail rows
  that are gone do nothing all the same.
- A diagonal swipe on a trackpad scrolls both ways at once. So after a
  scroll step on one axis, steps on the other axis are ignored for
  100 ms (`ui::wheel`). Shift with the wheel counts as sideways.
- Clicking outside a menu, the palette or the command log closes it.
  Clicking outside a dialog that asks something, such as a confirmation
  or a text box, does nothing. Then the question isn't lost by
  accident. The same goes for the reword and squash message editor in
  the detail pane (see `rewriting-history.md`).

### Scrolling during a drag

A drag that selects lines or text scrolls at the edges, so that it can
select more than a screen. tergi, terdown and tess share the rules for
that, in `EdgeScroll` (`src/ui/edge.rs`).

The terminal only reports the mouse when it gets to another cell. If
each report scrolled a line, moving along an edge would scroll wildly,
and holding the mouse still wouldn't scroll at all. So it goes by time.
The first step comes as the mouse gets to the edge, and then there's one
every 40 ms for as long as it's held there. `drag_due` says when the next
step is due, and the main loop waits for that along with everything else
and calls `drag_on`, which does what another report of the mouse in the
same place would do.

In terdown and tess, the top line of the text is an edge too, because
the mouse can't go above it. A drag can also start there, to select part
of that line. So an edge that a drag starts at doesn't scroll until the
mouse has left it once. The same goes for the blank columns and the line
numbers beside the text in tess.

Letting go stops the scrolling, and so does a key, the window losing the
focus, or a report that the mouse moved without a button, in case the
terminal never said that the button came up.

## The terminal

`terminal::setup` turns on raw mode, the alternate screen, mouse capture,
bracketed paste and focus events. If the terminal supports the kitty
keyboard protocol, it also asks for unambiguous key codes. Then Esc
works without a delay, and keys like Ctrl+Enter can be told apart from
Enter. The main loop asks for a block cursor in vim's normal mode and a
bar in its insert mode. `terminal::restore` undoes all of this, and puts
back the user's cursor shape. It also runs from the
panic hook, so a crash doesn't leave the terminal in raw mode.

Paste arrives as one event and goes into whichever text box has focus.
Focus events make the app refresh, since the user often changed
something in another window. Copying a commit hash uses OSC 52, so it
works over SSH too. `App::handle` never writes to the terminal itself.
It leaves the text in `App::clipboard`, and the main loop writes it
out.

## Tests

`tests/ui.rs` drives the app with real key and mouse events and finds
click targets through `App::hits`. These tests are about the rules
above:

- `clicks_behind_a_dialog_are_ignored` and
  `buttons_under_a_dialog_do_not_light_up`.
- `actions_on_the_selection_need_a_dot_first`,
  `esc_backs_out_one_level_at_a_time`,
  `comma_opens_the_git_menu_everywhere` and
  `menus_from_the_keyboard_open_in_the_middle`.
- `the_detail_pane_moves_by_file_then_hunk_then_line`,
  `moving_by_hunks_opens_folded_files` and
  `moving_by_lines_opens_folded_files`, for the levels.
- `right_click_selects_without_activating` and
  `right_click_in_the_planner_opens_one_menu`.
- `a_branch_at_a_commit_has_a_submenu`,
  `several_branches_at_a_commit_have_a_submenu_each` and
  `tags_at_a_commit_have_submenus`, for submenus.
- `an_action_has_the_same_key_in_every_menu`, which compares the keys
  in a commit's menu with those in the menus of the branches and the tag
  at it, and those on the working directory's row with the git menu.
  It also checks that no menu has two items on one key.
  `space_in_the_menu_checks_out_a_commit` checks that `.` Space checks
  out, while Space by itself selects.
- `deleting_a_merged_branch_asks_once`,
  `deleting_an_unmerged_branch_asks_again` and
  `no_second_question_on_top_of_a_menu_opened_meanwhile`, for the
  question after git refuses.
- `the_theme_menu_previews_themes` and
  `palette_commands_change_and_save_settings`.
- `draws_at_any_size`, which draws the main screens and dialogs at
  many small sizes to catch layout code that panics.
- `dialogs_fit_in_a_short_window`,
  `a_text_box_keeps_its_cursor_in_a_short_window` and
  `a_short_window_shows_rows_of_the_plan`.
- `names_in_dialogs_are_drawn_like_code`, which also changes the theme
  while a dialog is open. The unit tests in `ui/prose.rs` check that
  `Prose::wrap` breaks lines as plain text was broken before, and keeps
  the names where they were, and that `Prose::from_error` writes an
  error as `{:#}` does.
- `clicks_on_detail_rows_that_are_gone_do_nothing`.
- `a_sidebar_that_a_narrow_window_hides_loses_the_focus`,
  `a_zoomed_sidebar_keeps_the_focus_in_a_narrow_window` and
  `closing_the_message_editor_gives_no_focus_to_a_hidden_sidebar`.
- `the_message_box_shows_while_it_has_the_focus` and
  `a_narrow_window_shows_the_pane_with_the_focus`.
- `zooming_a_pane_hides_the_others`,
  `zooming_the_planner_hides_the_sidebar`,
  `zooming_keeps_the_cursor_in_place` and
  `zooming_and_folding_in_a_split`.
- `fetch_asks_which_remotes_and_remembers_the_choices`, which also
  opens the app again to see that the choices are kept.
- `dialogs_stay_open_while_another_operation_runs`, with the same for
  the planner, the message editor, the editor of a split and selections
  in the tests beside it, and `settings_can_change_while_an_operation_runs`.
- `a_plan_opens_again_when_its_rebase_fails`,
  `a_message_opens_again_when_its_rebase_fails` and
  `a_name_that_is_taken_can_be_changed`, for operations that fail.

`tests/ui_props.rs` runs random sessions. It sends random keys, clicks
and right clicks on random entries in `App::hits`, drags, scrolls,
pastes and resizes, and runs random commands from the palette. It
checks that only the top dialog's targets are left in `App::hits` while
a dialog is open, that menus and the palette select an item that
exists, that a submenu is always on top of a menu, and that a zoomed
pane is the one that takes the keys and fills the window.

## Known gaps

- The vim keys have no block selection, no `gv`, no `.` repeat, no
  named registers, no search, no marks and no counts before `v` or the
  commands that start insert mode. A paste in normal mode isn't an undo
  step of its own.

- Keys can't be changed.
- The errors that the code in `src/git/` writes, such as "The new
  message for commit … is empty.", draw the names in them plainly. That
  code doesn't use the types of the UI.
- The hint bar shows as many hints as fit and drops the rest. There is
  no sign that some are missing.
