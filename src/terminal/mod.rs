//! Terminal setup and teardown, and reading the terminal's input.
//!
//! Crossterm and ratatui draw, but we read the input ourselves, so that
//! we can read the terminal's answers and reports too
//! (`design/terminal-input.md`).

pub mod parse;
pub mod reader;
pub mod session;

use std::io::{Stdout, Write, stdout};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Result;
use crossterm::cursor::SetCursorStyle;
use crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
    EnableFocusChange, EnableMouseCapture, Event, KeyboardEnhancementFlags,
    PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use crate::theme::TerminalColors;
use crate::ui::textarea::Mode;
use parse::{Answers, Expect, Input};
use reader::Reader;

pub type Term = Terminal<CrosstermBackend<Stdout>>;

static KEYBOARD_ENHANCED: AtomicBool = AtomicBool::new(false);

/// Whether we take the mouse (`Mouse::Capture`), which `enter` needs to
/// know each time.
static MOUSE_CAPTURED: AtomicBool = AtomicBool::new(false);

/// What a tool does with the mouse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mouse {
    /// We get the mouse's clicks, moves and wheel. The terminal can't
    /// select text then, except with Shift held in most terminals.
    Capture,
    /// The terminal keeps the mouse, so it can select text, and turns the
    /// wheel into arrow keys (`ALTERNATE_SCROLL`).
    Wheel,
}

/// Whether we saved the terminal's title before setting our own, so
/// `restore` has to put it back.
static TITLE_SAVED: AtomicBool = AtomicBool::new(false);

pub fn setup(mouse: Mouse) -> Result<Term> {
    MOUSE_CAPTURED.store(mouse == Mouse::Capture, Ordering::Relaxed);
    enable_raw_mode()?;
    enter()?;
    let mut t = Terminal::new(CrosstermBackend::new(stdout()))?;
    clear(&mut t)?;
    Ok(t)
}

/// Clear the screen, and make the next frame draw all of it. Ratatui's
/// `Terminal::clear` asks the terminal where the cursor is first, and
/// crossterm would read the answer, along with any keys that come before
/// it.
fn clear(term: &mut Term) -> Result<()> {
    execute!(term.backend_mut(), Clear(ClearType::All))?;
    // Swapping resets the buffer that becomes current, so swapping twice
    // resets both.
    term.swap_buffers();
    term.swap_buffers();
    Ok(())
}

/// The mode in which the terminal reports switching between a dark and
/// a light color scheme, from Contour
/// (https://contour-terminal.org/vt-extensions/color-palette-update-notifications/).
const SCHEME_REPORTS: u16 = 2031;

/// The mode in which a terminal sends the up and down arrow keys for the
/// mouse wheel on the alternate screen, when it isn't reporting the
/// mouse, from xterm. Many terminals do that without being asked.
/// We save the mode first (XTSAVE) and put it back (XTRESTORE), so a
/// terminal that does it anyway keeps doing it for the next program.
const ALTERNATE_SCROLL: u16 = 1007;

fn enter() -> Result<()> {
    let mut out = stdout();
    execute!(
        out,
        EnterAlternateScreen,
        EnableBracketedPaste,
        EnableFocusChange
    )?;
    if MOUSE_CAPTURED.load(Ordering::Relaxed) {
        execute!(out, EnableMouseCapture)?;
    } else {
        write_raw(&format!(
            "\x1b[?{ALTERNATE_SCROLL}s\x1b[?{ALTERNATE_SCROLL}h"
        ));
    }
    write_raw(&format!("\x1b[?{SCHEME_REPORTS}h"));
    Ok(())
}

/// Turn on the kitty keyboard protocol (supported by ghostty, kitty,
/// foot, WezTerm and others), once the terminal has answered its question
/// in a query. It lets us tell Esc apart from Alt sequences without a
/// delay, and see keys like Ctrl+Enter.
pub fn enhance_keyboard() -> Result<()> {
    if !KEYBOARD_ENHANCED.swap(true, Ordering::Relaxed) {
        execute!(
            stdout(),
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )?;
    }
    Ok(())
}

pub fn restore() {
    let mut out = stdout();
    set_pointer("default");
    set_title(None);
    if KEYBOARD_ENHANCED.swap(false, Ordering::Relaxed) {
        let _ = execute!(out, PopKeyboardEnhancementFlags);
    }
    write_raw(&format!("\x1b[?{SCHEME_REPORTS}l"));
    if !MOUSE_CAPTURED.load(Ordering::Relaxed) {
        write_raw(&format!("\x1b[?{ALTERNATE_SCROLL}r"));
    }
    let _ = execute!(
        out,
        DisableMouseCapture,
        DisableBracketedPaste,
        DisableFocusChange,
        LeaveAlternateScreen,
        SetCursorStyle::DefaultUserShape,
        crossterm::cursor::Show
    );
    let _ = disable_raw_mode();
    let _ = out.flush();
}

/// Put the terminal back after `restore`, for example after running an
/// editor.
pub fn resume(term: &mut Term) -> Result<()> {
    enable_raw_mode()?;
    enter()?;
    clear(term)
}

/// Ask the terminal for its text and background colors (OSC 10 and 11)
/// and its 16 ANSI colors (OSC 4), and with `keyboard`, whether it has
/// the kitty keyboard protocol. The answers come back from the `Parser`
/// as one `Input::Answers`, once the terminal has answered the question
/// we ask last, for its primary device attributes (DA1). Every terminal
/// answers that one, and terminals answer in the order we ask.
pub fn query(expect: &Expect, keyboard: bool) {
    let mut query = String::new();
    if keyboard {
        query.push_str("\x1b[?u");
    }
    query.push_str("\x1b]10;?\x1b\\\x1b]11;?\x1b\\");
    for i in 0..16 {
        query.push_str(&format!("\x1b]4;{i};?\x1b\\"));
    }
    query.push_str("\x1b[c");
    // Before the terminal can answer.
    expect.start();
    write_raw(&query);
}

/// How long to wait for the terminal's colors before drawing the first
/// frame. Answers that come later are used when they come.
pub const ANSWER_WAIT: Duration = Duration::from_millis(500);

/// What a tool gets of something the terminal sent, once `take` has done
/// the rest.
#[derive(Debug)]
pub enum Took {
    Event(Event),
    /// The terminal answered a query with its colors, or without all of
    /// them.
    Colors(Option<TerminalColors>),
    Nothing,
}

/// Deal with something the terminal sent. A tool's main loop passes on
/// what comes back.
pub fn take(input: &mut Reader, i: Input) -> Result<Took> {
    Ok(match i {
        Input::Event(e) => {
            // Rex tells us when its theme switches between dark and light,
            // but not when it changes to another dark one. The user may
            // have changed it while away.
            if e == Event::FocusGained {
                input.ask(false);
            }
            Took::Event(e)
        }
        Input::Scheme(_) => {
            input.ask(false);
            Took::Nothing
        }
        Input::Answers(a) => Took::Colors(answered(input, &a)?),
    })
}

/// Use the answers to a query, and give the colors in them.
pub fn answered(input: &mut Reader, answers: &Answers) -> Result<Option<TerminalColors>> {
    if input.answered() && answers.keyboard {
        enhance_keyboard()?;
    }
    Ok(answers.colors)
}

pub fn install_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore();
        prev(info);
    }));
}

/// Set the mouse pointer shape with OSC 22, using CSS cursor names.
/// Terminals that don't know the sequence ignore it.
pub fn set_pointer(shape: &str) {
    write_raw(&format!("\x1b]22;{shape}\x1b\\"));
}

/// Set the terminal's title, or with `None` give back the one it had.
///
/// The title goes out as OSC 0, which sets both the window title and the
/// icon name, because some terminals take the tab's title from one and
/// some from the other. Before the first title, xterm's `CSI 22;0 t`
/// saves the terminal's own title on its title stack, and `CSI 23;0 t`
/// brings it back. Many terminals, Rex among them, have no title stack.
/// So before that, an empty title tells them to go back to their default
/// one, which is usually better than leaving ours in place. WezTerm
/// shows an empty title as an empty tab instead, so it doesn't get one.
/// `design/tabs.md` explains this.
pub fn set_title(title: Option<&str>) {
    match title {
        Some(title) => {
            let mut s = String::new();
            if !TITLE_SAVED.swap(true, Ordering::Relaxed) {
                s.push_str("\x1b[22;0t");
            }
            // The title comes from the repository's name and its branch,
            // and anything that ends the sequence early must go.
            let title: String = title.chars().filter(|c| !c.is_control()).collect();
            s.push_str(&format!("\x1b]0;{title}\x1b\\"));
            write_raw(&s);
        }
        None => {
            if !TITLE_SAVED.swap(false, Ordering::Relaxed) {
                return;
            }
            let wezterm = std::env::var_os("TERM_PROGRAM").is_some_and(|p| p == "WezTerm");
            let empty = if wezterm { "" } else { "\x1b]0;\x1b\\" };
            write_raw(&format!("{empty}\x1b[23;0t"));
        }
    }
}

/// Set the shape of the text cursor for a text box's vim mode: a block
/// in normal mode and a bar in insert mode, as Neovim draws them. Outside
/// vim's modes it's the user's own shape.
pub fn set_cursor_shape(mode: Option<Mode>) {
    let style = match mode {
        Some(Mode::Normal | Mode::Visual | Mode::VisualLine) => SetCursorStyle::SteadyBlock,
        Some(Mode::Insert) => SetCursorStyle::SteadyBar,
        None => SetCursorStyle::DefaultUserShape,
    };
    let _ = execute!(stdout(), style);
}

/// Copy text to the clipboard with OSC 52, which works over SSH too.
pub fn copy(text: &str) {
    write_raw(&format!(
        "\x1b]52;c;{}\x07",
        crate::util::base64(text.as_bytes())
    ));
}

/// Write an escape sequence straight to the terminal, for things ratatui
/// doesn't cover.
pub fn write_raw(s: &str) {
    let mut out = stdout();
    let _ = out.write_all(s.as_bytes());
    let _ = out.flush();
}
