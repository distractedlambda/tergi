//! Terminal setup and teardown.

use std::io::{Stdout, Write, stdout};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;
use crossterm::cursor::SetCursorStyle;
use crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
    EnableFocusChange, EnableMouseCapture, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use crate::ui::textarea::Mode;

pub type Term = Terminal<CrosstermBackend<Stdout>>;

static KEYBOARD_ENHANCED: AtomicBool = AtomicBool::new(false);

/// Whether we saved the terminal's title before setting our own, so
/// `restore` has to put it back.
static TITLE_SAVED: AtomicBool = AtomicBool::new(false);

pub fn setup() -> Result<Term> {
    enable_raw_mode()?;
    enter()?;
    let mut t = Terminal::new(CrosstermBackend::new(stdout()))?;
    t.clear()?;
    Ok(t)
}

fn enter() -> Result<()> {
    let mut out = stdout();
    execute!(
        out,
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste,
        EnableFocusChange
    )?;
    // The kitty keyboard protocol (supported by ghostty, kitty, foot, WezTerm
    // and others) lets us tell Esc apart from Alt sequences without a delay,
    // and see keys like Ctrl+Enter.
    if crossterm::terminal::supports_keyboard_enhancement().unwrap_or(false) {
        execute!(
            out,
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )?;
        KEYBOARD_ENHANCED.store(true, Ordering::Relaxed);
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
    term.clear()?;
    Ok(())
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
