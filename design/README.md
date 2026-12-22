# Design notes

These documents explain how tergi works inside, and why. Each one covers
one part of the program. It names the files the code is in, explains
the choices that aren't obvious from the code, lists the tests, and ends
with the known gaps.

- [terkit.md](terkit.md): the one executable that every tool is in, and
  how it picks a tool.
- [terdown.md](terdown.md): terdown, the reader for Markdown documents.
- [terdiff.md](terdiff.md): terdiff, which shows the differences
  between two files or folders in tergi's detail pane.
- [tess.md](tess.md): tess, the pager.

The rest are about tergi.

- [background-work.md](background-work.md): the event loop, background
  tasks, and how state survives reloads. Start here.
- [running-git.md](running-git.md): how tergi runs git, fetch, pull and
  push, and why git never prompts.
- [history.md](history.md): reading the refs, hiding branches, walking
  the history, and laying out the commit graph.
- [diffs.md](diffs.md): commit and working directory diffs, the rows of
  the detail pane, word marks and syntax highlighting.
- [staging.md](staging.md): loading the working directory, staging,
  unstaging and discarding files, hunks and lines, and reverting them
  from commits.
- [rewriting-history.md](rewriting-history.md): rewording, squashing,
  reordering and the rebase planner.
- [commands-and-input.md](commands-and-input.md): commands and actions,
  menus and dialogs, vim keys in text boxes, and how clicks find their
  target.
- [config-and-themes.md](config-and-themes.md): the config file and how
  themes are built.
- [watching.md](watching.md): refreshing when files change.
- [resuming.md](resuming.md): telling the terminal how to bring tergi
  back after it restarts.
- [tabs.md](tabs.md): the terminal's title, and telling the terminal
  whether tergi is working, done, failed or waiting for the user.
- [text-width.md](text-width.md): measuring and drawing text.
- [terminal-input.md](terminal-input.md): reading keys, mouse events,
  and the terminal's answers and reports.
