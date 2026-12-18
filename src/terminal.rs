//! Terminal setup and teardown.

use std::io::{IsTerminal as _, Stdout, Write, stdout};
use std::os::fd::AsFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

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

use crate::theme::TerminalColors;
use crate::ui::textarea::Mode;

pub type Term = Terminal<CrosstermBackend<Stdout>>;

static KEYBOARD_ENHANCED: AtomicBool = AtomicBool::new(false);

/// Whether we saved the terminal's title before setting our own, so
/// `restore` has to put it back.
static TITLE_SAVED: AtomicBool = AtomicBool::new(false);

/// Set up the terminal, and ask it for its colors.
pub fn setup() -> Result<(Term, Option<TerminalColors>)> {
    enable_raw_mode()?;
    // Before crossterm starts reading, which `enter` does.
    let colors = query_colors();
    enter()?;
    let mut t = Terminal::new(CrosstermBackend::new(stdout()))?;
    t.clear()?;
    Ok((t, colors))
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
/// editor. Its colors may have changed in the meantime, so we ask again.
pub fn resume(term: &mut Term) -> Result<Option<TerminalColors>> {
    enable_raw_mode()?;
    let colors = query_colors();
    enter()?;
    term.clear()?;
    Ok(colors)
}

/// How long to wait for the terminal's answers.
const QUERY_TIMEOUT: Duration = Duration::from_secs(1);

/// Ask the terminal for its text and background colors (OSC 10 and 11)
/// and its 16 ANSI colors (OSC 4). Gives none if it doesn't report all
/// of them. Rex reports them only once the app has given the terminal a
/// theme.
///
/// This must run in raw mode while crossterm isn't reading the terminal.
/// Its parser takes OSC answers for keys, Alt+] followed by the text of
/// the answer. So we read the answers ourselves, up to the answer to a
/// primary device attributes query (DA1) that we send last. Every
/// terminal answers that one, and answers come in the order they were
/// asked for. Keys typed in the meantime are lost.
pub fn query_colors() -> Option<TerminalColors> {
    // Crossterm reads from standard input when it is a terminal, and from
    // /dev/tty otherwise.
    let stdin = std::io::stdin();
    let tty;
    let fd = if stdin.is_terminal() {
        stdin.as_fd()
    } else {
        tty = std::fs::File::open("/dev/tty").ok()?;
        tty.as_fd()
    };
    use rustix::termios::{OptionalActions, SpecialCodeIndex, tcgetattr, tcsetattr};
    let saved = tcgetattr(fd).ok()?;
    // Make each read give up after a tenth of a second without input.
    let mut timed = saved.clone();
    timed.special_codes[SpecialCodeIndex::VMIN] = 0;
    timed.special_codes[SpecialCodeIndex::VTIME] = 1;
    tcsetattr(fd, OptionalActions::Now, &timed).ok()?;
    let mut query = String::from("\x1b]10;?\x1b\\\x1b]11;?\x1b\\");
    for i in 0..16 {
        query.push_str(&format!("\x1b]4;{i};?\x1b\\"));
    }
    query.push_str("\x1b[c");
    write_raw(&query);
    let mut answers = Vec::new();
    let deadline = Instant::now() + QUERY_TIMEOUT;
    let mut byte = [0];
    while !ends_with_device_attributes(&answers) && Instant::now() < deadline {
        // One byte at a time, so we don't take keys typed after the last
        // answer away from crossterm.
        match rustix::io::read(fd, &mut byte) {
            Ok(1) => answers.push(byte[0]),
            Ok(_) | Err(rustix::io::Errno::INTR | rustix::io::Errno::AGAIN) => {}
            Err(_) => break,
        }
    }
    let _ = tcsetattr(fd, OptionalActions::Now, &saved);
    parse_colors(&answers)
}

/// Whether `bytes` end with an answer to DA1, `CSI ? 62 ; 22 c` or the
/// like.
fn ends_with_device_attributes(bytes: &[u8]) -> bool {
    if bytes.last() != Some(&b'c') {
        return false;
    }
    let Some(start) = bytes.iter().rposition(|&b| b == 0x1b) else {
        return false;
    };
    let Some(params) = bytes[start..].strip_prefix(b"\x1b[?") else {
        return false;
    };
    params[..params.len() - 1]
        .iter()
        .all(|b| b.is_ascii_digit() || *b == b';')
}

/// The colors in the terminal's answers to `query_colors`, if they're all
/// there. Anything else in `bytes`, such as keys typed in the meantime,
/// is left out.
pub fn parse_colors(bytes: &[u8]) -> Option<TerminalColors> {
    let (mut fg, mut bg, mut ansi) = (None, None, [None; 16]);
    let mut rest = bytes;
    while let Some(start) = rest.windows(2).position(|w| w == b"\x1b]") {
        rest = &rest[start + 2..];
        // An OSC string ends with ST, which is ESC \, or with BEL.
        let Some(end) = rest.iter().position(|&b| b == 0x07 || b == 0x1b) else {
            break;
        };
        let body = &rest[..end];
        rest = &rest[end..];
        let Ok(body) = std::str::from_utf8(body) else {
            continue;
        };
        let mut fields = body.split(';');
        match (fields.next(), fields.next(), fields.next()) {
            (Some("10"), Some(spec), None) => fg = parse_color(spec),
            (Some("11"), Some(spec), None) => bg = parse_color(spec),
            (Some("4"), Some(i), Some(spec)) => {
                if let Some(slot) = i.parse::<usize>().ok().and_then(|i| ansi.get_mut(i)) {
                    *slot = parse_color(spec);
                }
            }
            _ => {}
        }
    }
    let mut colors = [0; 16];
    for (c, a) in colors.iter_mut().zip(ansi) {
        *c = a?;
    }
    Some(TerminalColors {
        fg: fg?,
        bg: bg?,
        ansi: colors,
    })
}

/// A color as terminals report them, in X11's forms: `rgb:` with one to
/// four hex digits for each channel, or `#` with the same number for each.
/// Some terminals add an alpha channel with `rgba:`, which we ignore.
fn parse_color(spec: &str) -> Option<u32> {
    // A channel's value scaled from `digits` hex digits to 8 bits.
    let channel = |hex: &str| {
        let digits = u32::try_from(hex.len())
            .ok()
            .filter(|d| (1..=4).contains(d))?;
        let value = u32::from_str_radix(hex, 16).ok()?;
        let most = (1 << (4 * digits)) - 1;
        Some((value * 255 + most / 2) / most)
    };
    let channels: Vec<u32> = if let Some(rgb) = spec.strip_prefix("rgb:") {
        rgb.split('/').map(channel).collect::<Option<_>>()?
    } else if let Some(rgba) = spec.strip_prefix("rgba:") {
        rgba.split('/')
            .take(3)
            .map(channel)
            .collect::<Option<_>>()?
    } else {
        // In this form, the digits are the high bits of each channel.
        let hex = spec.strip_prefix('#')?;
        let n = hex.len() / 3;
        if hex.len() % 3 != 0 || !(1..=4).contains(&n) || !hex.is_ascii() {
            return None;
        }
        (0..3)
            .map(|i| {
                let v = u32::from_str_radix(&hex[i * n..(i + 1) * n], 16).ok()?;
                Some(if n == 1 { v * 17 } else { v >> (4 * (n - 2)) })
            })
            .collect::<Option<_>>()?
    };
    match channels[..] {
        [r, g, b] => Some(r << 16 | g << 8 | b),
        _ => None,
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_colors_in_each_form() {
        assert_eq!(parse_color("rgb:2828/2c2c/3434"), Some(0x282c34));
        assert_eq!(parse_color("rgb:28/2c/34"), Some(0x282c34));
        assert_eq!(parse_color("rgb:f/0/8"), Some(0xff0088));
        assert_eq!(parse_color("rgb:fff/000/800"), Some(0xff0080));
        assert_eq!(parse_color("rgba:2828/2c2c/3434/ffff"), Some(0x282c34));
        assert_eq!(parse_color("#282c34"), Some(0x282c34));
        assert_eq!(parse_color("#f08"), Some(0xff0088));
        assert_eq!(parse_color("#28002c003400"), Some(0x282c34));
        for bad in [
            "",
            "rgb:",
            "rgb:12/34",
            "rgb:12/34/56/78",
            "rgb:12345/0/0",
            "rgb:gg/0/0",
            "#12345",
            "red",
        ] {
            assert_eq!(parse_color(bad), None, "{bad}");
        }
    }

    /// The answers Rex gives, with keys typed in the middle of them.
    #[test]
    fn finds_the_colors_in_the_answers() {
        let mut answers =
            b"\x1b]10;rgb:3838/3a3a/4242\x1b\\x\x1b]11;rgb:fafa/fafa/fafa\x07".to_vec();
        for i in 0..16 {
            answers.extend(format!("\x1b]4;{i};rgb:{i:02x}{i:02x}/0000/ffff\x1b\\").bytes());
        }
        answers.extend(b"\x1b[?62;22c");
        assert!(ends_with_device_attributes(&answers));
        let c = parse_colors(&answers).expect("colors");
        assert_eq!((c.fg, c.bg), (0x383a42, 0xfafafa));
        assert_eq!(c.ansi[0], 0x0000ff);
        assert_eq!(c.ansi[15], 0x0f00ff);
        // Without a theme, Rex leaves out the text and background colors.
        let start = answers
            .windows(4)
            .position(|w| w == b"\x1b]4;")
            .expect("OSC 4");
        assert_eq!(parse_colors(&answers[start..]), None);
        // So does a terminal that doesn't know OSC 4.
        let end = answers
            .windows(4)
            .position(|w| w == b"\x1b]4;")
            .expect("OSC 4");
        assert_eq!(parse_colors(&answers[..end]), None);
    }

    #[test]
    fn recognizes_the_end_of_the_answers() {
        assert!(ends_with_device_attributes(b"\x1b[?62;22c"));
        assert!(ends_with_device_attributes(
            b"\x1b]11;rgb:0/0/0\x1b\\\x1b[?1;2c"
        ));
        assert!(!ends_with_device_attributes(b"\x1b[?62;22"));
        assert!(!ends_with_device_attributes(b"abc"));
        assert!(!ends_with_device_attributes(b"\x1b]4;1;c"));
    }
}
