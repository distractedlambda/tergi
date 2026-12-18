# Settings and themes

tergi has a few settings, which live in a TOML file that both the user
and tergi can change. This document explains how the file is read,
saved and watched, and how a theme is built from a published color
palette.

The settings are in `src/config.rs` and the themes in `src/theme.rs`.
Asking the terminal for its colors is in `src/terminal.rs`.
The app's side is `apply_config` and `change_config` in
`src/app/mod.rs`.

## The file

The file is `config.toml` in a `tergi` folder under the user's config
folder, as the etcetera crate picks it. On both Linux and macOS that is
`~/.config/tergi/config.toml`, unless `XDG_CONFIG_HOME` says otherwise.

```toml
theme = "one-half-dark"
context_lines = 3
tab_width = 4
relative_dates = true
rainbow_identifiers = true
vim_keys = false
text_width = 72
terminal_title = true
```

Every setting is optional. A missing setting takes its default, and so
does one the user removes from the file while tergi runs. The default
theme is `terminal` in Rex and `one-half-dark` elsewhere
(`Theme::default_id`, and see "The terminal's colors" below).

### Reading

`Config::parse` reads the text with serde. Numbers out of range are
brought into range, not rejected. The tab width goes from 1 to 16, the
context lines from 0 to 50, and the text width of commit messages from
0, which means none, to 500. `Config::check` then makes sure the
theme exists, which serde can't check.

At startup, `Config::load` never fails:

- A missing file gives the defaults.
- A file that isn't valid TOML gives the defaults, and the status bar
  shows the error.
- An unknown theme only resets the theme. The other settings are kept,
  and the status bar lists the themes that exist.

### Saving

Settings changed from the command palette are written back to the file.
`change_config` applies the new settings and then calls `Config::save`
with the old and new settings. Saving only writes the settings that
changed, and it edits the file with toml_edit rather than writing it out
from scratch. The user's comments, the order of the keys and any keys
we don't know about stay as they were. A comment on the same line as a
changed value is kept too.

Some details:

- If the file isn't valid TOML, saving refuses and says so. We can't
  edit a broken file without losing something.
- The new text is written to a temporary file next to the real one and
  renamed over it. Then the watcher, or another copy of tergi, never
  reads a half-written file. The temporary file gets the real file's
  permissions first.
- If the path is a symlink, for example into a dotfiles repository, we
  write to the file it points to. Renaming over the link would replace
  it with a plain file.
- If the folder doesn't exist yet, saving creates it.

Saving happens while the app handles the event, not in the background.
Writing one small file is quick, and doing it right away means the file
always matches the app's settings by the time the watcher reads it.

### Watching

`config::watch` watches the folder that holds the file, and the folder
of the file a symlink points to, if it is one. It only reacts to events
for files with the config file's name, and it ignores access events,
which our own reads cause.

Editors often save in several steps. So after an event, the watcher
waits until nothing has happened for 100 ms before it reads the file.

What happens next depends on the file:

- If it parses and its theme exists, the app gets the new settings. If
  they differ from the current ones, `apply_config` uses them and the
  status bar says so.
- If it's broken, or names an unknown theme, the app keeps the settings
  it has. The status bar shows the first line of the error.
- If it's missing, nothing happens. While an editor saves, the file can
  be gone for a moment.

The folder has to exist before it can be watched. If it doesn't exist
at startup, the app tries again after the first save creates it.

### Applying

`apply_config` only redoes what depends on the settings that changed. A
new theme swaps the colors. New context
lines reload the working directory and the commit on screen. The tab
width, the date style, rainbow identifiers and the terminal's title are
read every frame, so they need nothing else. A new text width goes to the commit message
boxes that are open, since each `TextArea` keeps its own for `gq`.
Drawing reads it too, and rewraps the message in the detail pane when
it changes, as it does when the pane's width changes.

## Themes

Each theme comes from a color scheme whose authors published its
palette, such as Catppuccin, Gruvbox or Solarized. The README lists
them all. `dark` and `light` in the config mean the One Half themes.

Each palette also has a `Syntax`, which gives a color to each kind of
token that the lexers find (see `diffs.md`). Operators and punctuation
can have no color, which leaves them in the text color. These colors
are written out by hand. They come from the scheme's TextMate theme,
the one bat and Sublime Text use, or from its VS Code theme, which uses
the same scopes. Each kind has the color that theme gives the scope
that comes closest, such as `constant.character.escape` for escapes.
Kanagawa's TextMate theme only covers one of its three variants, so its
colors come from the highlight groups of its Neovim theme instead. A
`Syntax` also has the color of `entity.name.function`. No token gets
it, but it helps set the colors for identifiers.

A palette is a `Palette`: a background, a few surface shades, text in
three strengths, an accent, red, yellow, green and magenta, and eight
colors for the graph lanes. Each palette's comments note the names its
authors gave those colors.

A palette doesn't cover everything we draw. There is no color for the
background of an added line, for example. `Theme::build` makes those by
mixing two palette colors, much as an editor draws a color at partial
opacity. An added line's background is 10% green over the background,
and a hunk header's is halfway between the background and a surface
shade.

Palette accents are made to be text colors, so text drawn on top of them
is often hard to read. Backgrounds for selections, word marks and ref
labels go through `tint` instead. It mixes in up to some share of the
color, but less if the text would lose too much contrast compared with
the plain background. It never goes below a floor, so the color still
shows. Some palettes, such as Solarized, have little contrast to spare,
and this is what keeps their selections readable.

The guide in commit message boxes (`commands-and-input.md`) is drawn
in `guide`, which is halfway between the border color and the faint
text. It has to show on the plain background, on a dialog's and on an
unfocused selection, which is the border color.

Each theme also has up to 16 colors for rainbow identifiers, which
`identifier_colors` makes from its syntax colors while tergi compiles.
`diffs.md` explains how.

Everything is 24-bit color.

### The terminal's colors

The `terminal` theme is built from the colors the terminal reports
instead of a published palette. `terminal::query_colors` asks for the
text color (OSC 10), the background (OSC 11) and the 16 ANSI colors
(OSC 4, one query each), and `parse_colors` reads the answers into a
`TerminalColors`. It gives none unless all 18 are there. Rex, for
example, answers OSC 10 and 11 only once the app has given the terminal
a theme. Otherwise it would report its built-in colors, which aren't
any theme the user chose.

Crossterm can't read these answers. Its parser takes `ESC ]` for Alt
plus the key `]`, and the rest of the answer for more keys. So the
query runs before crossterm reads anything: in `terminal::setup`, before
`enter` asks whether the terminal supports the kitty keyboard protocol,
and in `terminal::resume`, after the editor or a Ctrl+Z, while the
`EventStream` is dropped. It reads the terminal itself, one byte at a
time so that it takes nothing after the answers, until the answer to
a DA1 query sent last. Every terminal answers DA1, and in order, so
that ends the wait at once. A terminal that doesn't is given a second.
Keys typed during the wait are lost. To time out, it sets `VMIN` to 0
and `VTIME` to a tenth of a second for the duration, which works on
both Linux and macOS, whose `poll` doesn't support terminals.

The app keeps the colors in `App::terminal_colors`, and
`set_terminal_colors` rebuilds the theme when it is the terminal one.
Without colors, the terminal theme has the default theme's colors but
keeps its id, so the menu and the config still say `terminal`.

`terminal_palette` turns the colors into a `Palette`:

- The background, the text color and the accents are the terminal's.
  The accent is blue, and the graph lanes are blue, yellow, green,
  magenta, red, cyan, dim text and text, as in One Half.
- Each accent is the normal ANSI color, unless that has less than 3:1
  contrast with the background and its bright twin has more and the same
  hue. Dark palettes often have a dark normal blue. Solarized's bright
  colors are mostly grays, which is why the hue has to match.
- The panel, bar and surface shades, borders, buttons, dim and faint
  text mix the text color into the background, in about the shares the
  published palettes use: 5% for the panel and bar, 10% for the surface,
  20% for borders, 33% for buttons under the mouse, 75% for dim text
  and 45% (55% on light backgrounds) for faint text.
- Code gets the colors One Half gives it, since all of One Half's
  syntax colors are ANSI colors in its terminal palettes: green
  strings, cyan escapes, magenta keywords and operators, blue
  functions, and yellow for the rest. Comments are bright black when
  that is readable (2:1) but fainter than the text (at most 60% of its
  contrast), and faint text otherwise.
- The identifier colors are worked out from these with
  `identifier_colors`, at run time instead of while compiling.

Rex can also tell a program when its theme switches between light and
dark (mode 2031, `CSI ? 997 ; n n`), but tergi can't use that with
crossterm. Its parser waits for more of a `CSI ?` sequence until a `u`
or `c` arrives, so after the report it would swallow every key until
the user typed one of those. So the colors only change at startup and
when tergi comes back to the foreground.

### Previewing

The theme menu (`Choose theme…` in the palette) switches themes as you
move through it, without saving. `set_theme` changes the colors. The
highlighter only stores the kind of each token, and drawing looks up
the colors, so nothing has to be highlighted again. Closing the menu
without choosing puts the saved theme back. Choosing one saves it like
any other setting. `commands-and-input.md` explains how menus preview.

## Tests

- `src/config.rs` has unit tests for parsing and clamping, unknown
  themes, saving only what changed while keeping comments, creating the
  file and its folder, leaving a broken file alone, writing through a
  symlink, and the watcher.
- `src/theme.rs` checks that every theme can be found by its id, and
  that text on every mixed background keeps enough contrast. Those
  checks also cover the terminal theme for the colors of a few
  terminals, and `the_terminal_theme_takes_the_terminals_colors` checks
  how it picks them.
- `src/terminal.rs` checks reading the terminal's answers.
- `tests/ui.rs` has `settings_follow_the_config_file`,
  `palette_commands_change_and_save_settings`,
  `the_theme_menu_previews_themes` and
  `the_terminal_theme_follows_the_terminals_colors`.

## Known gaps

- Only these settings exist. Keys, colors and the layout can't be
  configured.
- Published palettes don't all meet the usual contrast guidelines. We
  keep their colors anyway, and only make sure the backgrounds we mix
  don't make things worse.
- There is no fallback for terminals without 24-bit color.
- The terminal theme doesn't follow the terminal while tergi runs, only
  when it starts or comes back from an editor or Ctrl+Z. Following it
  would take reading the terminal's input without crossterm's parser.
