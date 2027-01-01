//! Making sense of what the terminal sends: keys, mouse events, pastes,
//! focus changes, and its answers and reports.
//!
//! Crossterm has a parser of its own, but it can't read what tergi asks
//! the terminal (`design/terminal-input.md`). It takes the answer to an
//! OSC query for Alt+] and more keys, and a `CSI ?` report that it doesn't
//! know, such as a color scheme report, makes it wait for a `u` or `c`
//! that never comes, swallowing the keys after it. So we parse the input
//! ourselves. The parsing of keys and mouse events comes from crossterm
//! 0.29 (`src/event/sys/unix/parse.rs`), whose license follows.
//!
//! > MIT License
//! >
//! > Copyright (c) 2019 Timon
//! >
//! > Permission is hereby granted, free of charge, to any person obtaining
//! > a copy of this software and associated documentation files (the
//! > "Software"), to deal in the Software without restriction, including
//! > without limitation the rights to use, copy, modify, merge, publish,
//! > distribute, sublicense, and/or sell copies of the Software, and to
//! > permit persons to whom the Software is furnished to do so, subject to
//! > the following conditions:
//! >
//! > The above copyright notice and this permission notice shall be
//! > included in all copies or substantial portions of the Software.
//! >
//! > THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
//! > EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
//! > MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND
//! > NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE
//! > LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION
//! > OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION
//! > WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers, MediaKeyCode,
    ModifierKeyCode, MouseButton, MouseEvent, MouseEventKind,
};

use crate::theme::TerminalColors;
use crate::util;

/// Something the terminal sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    /// A key, a mouse event, a paste or a focus change.
    Event(Event),
    /// The terminal switched to a dark or a light color scheme. It
    /// reports that once mode 2031 is on.
    Scheme(Scheme),
    /// The answers to a query that `terminal::query` sent. They are
    /// complete once the terminal has answered its last question, which
    /// asks for the primary device attributes (DA1).
    Answers(Answers),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scheme {
    Dark,
    Light,
}

/// What the terminal answered to a query.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Answers {
    /// Its colors, if it reported all of them.
    pub colors: Option<TerminalColors>,
    /// Whether it answered the kitty keyboard protocol's question, which
    /// only terminals with the protocol do.
    pub keyboard: bool,
}

/// How long after a query we take `ESC ]` for the start of an answer.
const EXPECT_FOR: Duration = Duration::from_secs(5);

/// Whether answers to a query are on their way, which the main thread
/// sets when it sends one. Until then, `ESC ]` means Alt+], which is what
/// a terminal without the kitty keyboard protocol sends for it. After
/// that, it starts an answer to an OSC query. The answer to the last
/// question ends the wait, and so does a timeout, in case the terminal
/// never answers.
#[derive(Debug, Default)]
pub struct Expect(Mutex<Option<Instant>>);

impl Expect {
    pub fn start(&self) {
        *self.lock() = Some(Instant::now() + EXPECT_FOR);
    }

    pub fn end(&self) {
        *self.lock() = None;
    }

    fn active(&self) -> bool {
        self.lock().is_some_and(|until| Instant::now() < until)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Instant>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Turns the bytes the terminal sends into `Input`s.
#[derive(Debug)]
pub struct Parser {
    /// The bytes of the sequence that isn't complete yet.
    buffer: Vec<u8>,
    /// The answers so far to the query on its way.
    answers: Partial,
    expect: Arc<Expect>,
}

/// The answers to a query that have come so far.
#[derive(Debug, Default)]
struct Partial {
    fg: Option<u32>,
    bg: Option<u32>,
    ansi: [Option<u32>; 16],
    keyboard: bool,
}

impl Partial {
    /// Take in the text of an answer to an OSC query.
    fn osc(&mut self, body: &[u8]) {
        let Ok(body) = std::str::from_utf8(body) else {
            return;
        };
        let mut fields = body.split(';');
        match (fields.next(), fields.next(), fields.next()) {
            (Some("10"), Some(spec), None) => self.fg = parse_color(spec),
            (Some("11"), Some(spec), None) => self.bg = parse_color(spec),
            (Some("4"), Some(i), Some(spec)) => {
                if let Some(slot) = i.parse::<usize>().ok().and_then(|i| self.ansi.get_mut(i)) {
                    *slot = parse_color(spec);
                }
            }
            _ => {}
        }
    }

    fn finish(self) -> Answers {
        let ansi: Option<Vec<u32>> = self.ansi.into_iter().collect();
        let ansi = ansi.and_then(|a| <[u32; 16]>::try_from(a).ok());
        let colors = match (self.fg, self.bg, ansi) {
            (Some(fg), Some(bg), Some(ansi)) => Some(TerminalColors { fg, bg, ansi }),
            _ => None,
        };
        Answers {
            colors,
            keyboard: self.keyboard,
        }
    }
}

impl Parser {
    pub fn new(expect: Arc<Expect>) -> Parser {
        Parser {
            buffer: Vec::with_capacity(256),
            answers: Partial::default(),
            expect,
        }
    }

    /// Parse `bytes`, adding what they complete to `out`. `more` says
    /// whether more input is already waiting after them. A lone Esc at the
    /// end is the Esc key only if none is, since it could start a
    /// sequence.
    pub fn advance(&mut self, bytes: &[u8], more: bool, out: &mut Vec<Input>) {
        let osc = self.expect.active();
        for (i, &b) in bytes.iter().enumerate() {
            if b == ESC && self.buffer == [ESC] {
                // No sequence starts with two of them, so the first was
                // the Esc key, and this one may start a sequence.
                self.take(Parsed::Event(Event::Key(KeyCode::Esc.into())), out);
                self.buffer.clear();
            }
            self.buffer.push(b);
            let more = i + 1 < bytes.len() || more;
            match parse_event(&self.buffer, more, osc) {
                Ok(None) => continue,
                Ok(Some(parsed)) => self.take(parsed, out),
                // Drop what we can't make sense of, and start again with
                // the next byte.
                Err(Invalid) => {}
            }
            self.buffer.clear();
        }
    }

    fn take(&mut self, parsed: Parsed, out: &mut Vec<Input>) {
        match parsed {
            Parsed::Event(e) => out.push(Input::Event(e)),
            Parsed::Scheme(s) => out.push(Input::Scheme(s)),
            Parsed::Osc(body) => self.answers.osc(&body),
            Parsed::KeyboardFlags => self.answers.keyboard = true,
            Parsed::DeviceAttributes => {
                self.expect.end();
                let answers = std::mem::take(&mut self.answers).finish();
                out.push(Input::Answers(answers));
            }
        }
    }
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
        let value = util::hex(hex)?;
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
                let v = util::hex(&hex[i * n..(i + 1) * n])?;
                Some(if n == 1 { v * 17 } else { v >> (4 * (n - 2)) })
            })
            .collect::<Option<_>>()?
    };
    match channels[..] {
        [r, g, b] => Some(r << 16 | g << 8 | b),
        _ => None,
    }
}

/// What a complete sequence means.
#[derive(Debug, PartialEq)]
enum Parsed {
    Event(Event),
    Scheme(Scheme),
    /// The text of an OSC string.
    Osc(Vec<u8>),
    /// The answer to the kitty keyboard protocol's question.
    KeyboardFlags,
    /// The answer to DA1.
    DeviceAttributes,
}

/// A sequence that can't be parsed.
#[derive(Debug, PartialEq)]
struct Invalid;

/// What `bytes` mean, none if they could still be the start of a longer
/// sequence, or `Invalid`.
type Parse = Result<Option<Parsed>, Invalid>;

const ESC: u8 = 0x1b;

/// The longest OSC string we wait for. Answers to color queries are about
/// 30 bytes.
const MAX_OSC: usize = 1024;

/// The longest report we wait for.
const MAX_REPORT: usize = 256;

fn key(key: impl Into<KeyEvent>) -> Option<Parsed> {
    Some(Parsed::Event(Event::Key(key.into())))
}

/// Parse the bytes of one sequence. `more` says whether more input is
/// already waiting, and `osc` whether `ESC ]` starts an answer to a query.
fn parse_event(buffer: &[u8], more: bool, osc: bool) -> Parse {
    let Some(&first) = buffer.first() else {
        return Ok(None);
    };
    match first {
        ESC => {
            let Some(&second) = buffer.get(1) else {
                return Ok(if more { None } else { key(KeyCode::Esc) });
            };
            match second {
                b'O' => parse_ss3(buffer),
                b'[' => parse_csi(buffer),
                b']' if osc => parse_osc(buffer),
                _ => parse_event(&buffer[1..], more, false).map(|parsed| match parsed {
                    Some(Parsed::Event(Event::Key(mut k))) => {
                        k.modifiers |= KeyModifiers::ALT;
                        key(k)
                    }
                    other => other,
                }),
            }
        }
        b'\r' => Ok(key(KeyCode::Enter)),
        b'\t' => Ok(key(KeyCode::Tab)),
        0x7f => Ok(key(KeyCode::Backspace)),
        // In raw mode, \n is Ctrl+J.
        c @ 0x01..=0x1a => Ok(key(KeyEvent::new(
            KeyCode::Char((c - 0x1 + b'a') as char),
            KeyModifiers::CONTROL,
        ))),
        c @ 0x1c..=0x1f => Ok(key(KeyEvent::new(
            KeyCode::Char((c - 0x1c + b'4') as char),
            KeyModifiers::CONTROL,
        ))),
        0 => Ok(key(KeyEvent::new(
            KeyCode::Char(' '),
            KeyModifiers::CONTROL,
        ))),
        _ => Ok(parse_utf8_char(buffer)?.and_then(|c| key(char_key(KeyCode::Char(c))))),
    }
}

/// A key with Shift for an uppercase character.
fn char_key(code: KeyCode) -> KeyEvent {
    let modifiers = match code {
        KeyCode::Char(c) if c.is_uppercase() => KeyModifiers::SHIFT,
        _ => KeyModifiers::empty(),
    };
    KeyEvent::new(code, modifiers)
}

/// `ESC O` and a letter, which some terminals send for arrows, Home, End
/// and F1 to F4.
fn parse_ss3(buffer: &[u8]) -> Parse {
    let Some(&third) = buffer.get(2) else {
        return Ok(None);
    };
    let code = match third {
        b'D' => KeyCode::Left,
        b'C' => KeyCode::Right,
        b'A' => KeyCode::Up,
        b'B' => KeyCode::Down,
        b'H' => KeyCode::Home,
        b'F' => KeyCode::End,
        val @ b'P'..=b'S' => KeyCode::F(1 + val - b'P'),
        _ => return Err(Invalid),
    };
    Ok(key(code))
}

fn parse_csi(buffer: &[u8]) -> Parse {
    let Some(&third) = buffer.get(2) else {
        return Ok(None);
    };
    let event = match third {
        b'[' => match buffer.get(3) {
            None => None,
            Some(&val @ b'A'..=b'E') => Some(Event::Key(KeyCode::F(1 + val - b'A').into())),
            Some(_) => return Err(Invalid),
        },
        b'D' => Some(Event::Key(KeyCode::Left.into())),
        b'C' => Some(Event::Key(KeyCode::Right.into())),
        b'A' => Some(Event::Key(KeyCode::Up.into())),
        b'B' => Some(Event::Key(KeyCode::Down.into())),
        b'H' => Some(Event::Key(KeyCode::Home.into())),
        b'F' => Some(Event::Key(KeyCode::End.into())),
        b'Z' => Some(Event::Key(KeyEvent::new_with_kind(
            KeyCode::BackTab,
            KeyModifiers::SHIFT,
            KeyEventKind::Press,
        ))),
        b'M' => return parse_csi_normal_mouse(buffer),
        b'<' => return parse_csi_sgr_mouse(buffer),
        b'I' => Some(Event::FocusGained),
        b'O' => Some(Event::FocusLost),
        b';' => return parse_csi_modifier_key_code(buffer),
        // P, Q and S for the kitty keyboard protocol, which leaves out the
        // 1 in `CSI 1 P` when no modifiers are pressed.
        b'P' => Some(Event::Key(KeyCode::F(1).into())),
        b'Q' => Some(Event::Key(KeyCode::F(2).into())),
        b'S' => Some(Event::Key(KeyCode::F(4).into())),
        b'?' | b'>' | b'=' => return parse_csi_report(buffer),
        b'0'..=b'9' => {
            if buffer.len() == 3 {
                None
            } else {
                // The final byte of a CSI sequence is from 64 to 126, so
                // keep reading anything else.
                let last = buffer[buffer.len() - 1];
                if !(64..=126).contains(&last) {
                    None
                } else {
                    if buffer.starts_with(b"\x1b[200~") {
                        return parse_csi_bracketed_paste(buffer);
                    }
                    match last {
                        b'M' => return parse_csi_rxvt_mouse(buffer),
                        b'~' => return parse_csi_special_key_code(buffer),
                        b'u' => return parse_csi_u_encoded_key_code(buffer),
                        // We never ask for the cursor position, so this is
                        // F3 with modifiers rather than its answer.
                        _ => return parse_csi_modifier_key_code(buffer),
                    }
                }
            }
        }
        _ => return Err(Invalid),
    };
    Ok(event.map(Parsed::Event))
}

/// A report or an answer: `CSI` with `?`, `>` or `=`, then parameters and
/// intermediate bytes, then a final byte. We read up to the final byte
/// even when we don't know the report, so that none of it turns into
/// keys.
fn parse_csi_report(buffer: &[u8]) -> Parse {
    let last = buffer[buffer.len() - 1];
    if buffer.len() == 3 || (0x20..=0x3f).contains(&last) {
        return if buffer.len() > MAX_REPORT {
            Err(Invalid)
        } else {
            Ok(None)
        };
    }
    if !(0x40..=0x7e).contains(&last) {
        return Err(Invalid);
    }
    let params = &buffer[3..buffer.len() - 1];
    match (buffer[2], last, params) {
        // `CSI ? flags u`, the kitty keyboard protocol's flags.
        (b'?', b'u', _) => Ok(Some(Parsed::KeyboardFlags)),
        // `CSI ? 62 ; 22 c` or the like.
        (b'?', b'c', _) => Ok(Some(Parsed::DeviceAttributes)),
        (b'?', b'n', b"997;1") => Ok(Some(Parsed::Scheme(Scheme::Dark))),
        (b'?', b'n', b"997;2") => Ok(Some(Parsed::Scheme(Scheme::Light))),
        _ => Err(Invalid),
    }
}

/// An OSC string, the answer to an OSC query: `ESC ]`, the text, and ST
/// (`ESC \`) or BEL.
fn parse_osc(buffer: &[u8]) -> Parse {
    let n = buffer.len();
    match buffer[n - 1] {
        0x07 => Ok(Some(Parsed::Osc(buffer[2..n - 1].to_vec()))),
        b'\\' if n >= 4 && buffer[n - 2] == ESC => Ok(Some(Parsed::Osc(buffer[2..n - 2].to_vec()))),
        // Escape starts nothing else inside an OSC string.
        _ if n >= 4 && buffer[n - 2] == ESC => Err(Invalid),
        _ if n > MAX_OSC => Err(Invalid),
        _ => Ok(None),
    }
}

fn next_parsed<T: std::str::FromStr>(iter: &mut dyn Iterator<Item = &str>) -> Result<T, Invalid> {
    iter.next()
        .ok_or(Invalid)?
        .parse::<T>()
        .map_err(|_| Invalid)
}

fn modifier_and_kind_parsed(iter: &mut dyn Iterator<Item = &str>) -> Result<(u8, u8), Invalid> {
    let mut sub_split = iter.next().ok_or(Invalid)?.split(':');
    let modifier_mask = next_parsed::<u8>(&mut sub_split)?;
    if let Ok(kind_code) = next_parsed::<u8>(&mut sub_split) {
        Ok((modifier_mask, kind_code))
    } else {
        Ok((modifier_mask, 1))
    }
}

fn parse_modifiers(mask: u8) -> KeyModifiers {
    let modifier_mask = mask.saturating_sub(1);
    let mut modifiers = KeyModifiers::empty();
    if modifier_mask & 1 != 0 {
        modifiers |= KeyModifiers::SHIFT;
    }
    if modifier_mask & 2 != 0 {
        modifiers |= KeyModifiers::ALT;
    }
    if modifier_mask & 4 != 0 {
        modifiers |= KeyModifiers::CONTROL;
    }
    if modifier_mask & 8 != 0 {
        modifiers |= KeyModifiers::SUPER;
    }
    if modifier_mask & 16 != 0 {
        modifiers |= KeyModifiers::HYPER;
    }
    if modifier_mask & 32 != 0 {
        modifiers |= KeyModifiers::META;
    }
    modifiers
}

fn parse_modifiers_to_state(mask: u8) -> KeyEventState {
    let modifier_mask = mask.saturating_sub(1);
    let mut state = KeyEventState::empty();
    if modifier_mask & 64 != 0 {
        state |= KeyEventState::CAPS_LOCK;
    }
    if modifier_mask & 128 != 0 {
        state |= KeyEventState::NUM_LOCK;
    }
    state
}

fn parse_key_event_kind(kind: u8) -> KeyEventKind {
    match kind {
        2 => KeyEventKind::Repeat,
        3 => KeyEventKind::Release,
        _ => KeyEventKind::Press,
    }
}

fn parse_csi_modifier_key_code(buffer: &[u8]) -> Parse {
    let s = std::str::from_utf8(&buffer[2..buffer.len() - 1]).map_err(|_| Invalid)?;
    let mut split = s.split(';');
    split.next();
    let (modifiers, kind) =
        if let Ok((modifier_mask, kind_code)) = modifier_and_kind_parsed(&mut split) {
            (
                parse_modifiers(modifier_mask),
                parse_key_event_kind(kind_code),
            )
        } else if buffer.len() > 3 {
            let digit = (buffer[buffer.len() - 2] as char)
                .to_digit(10)
                .ok_or(Invalid)?;
            (parse_modifiers(digit as u8), KeyEventKind::Press)
        } else {
            (KeyModifiers::NONE, KeyEventKind::Press)
        };
    let code = match buffer[buffer.len() - 1] {
        b'A' => KeyCode::Up,
        b'B' => KeyCode::Down,
        b'C' => KeyCode::Right,
        b'D' => KeyCode::Left,
        b'F' => KeyCode::End,
        b'H' => KeyCode::Home,
        b'P' => KeyCode::F(1),
        b'Q' => KeyCode::F(2),
        b'R' => KeyCode::F(3),
        b'S' => KeyCode::F(4),
        _ => return Err(Invalid),
    };
    Ok(key(KeyEvent::new_with_kind(code, modifiers, kind)))
}

fn translate_functional_key_code(codepoint: u32) -> Option<(KeyCode, KeyEventState)> {
    let keypad = match codepoint {
        57399 => Some(KeyCode::Char('0')),
        57400 => Some(KeyCode::Char('1')),
        57401 => Some(KeyCode::Char('2')),
        57402 => Some(KeyCode::Char('3')),
        57403 => Some(KeyCode::Char('4')),
        57404 => Some(KeyCode::Char('5')),
        57405 => Some(KeyCode::Char('6')),
        57406 => Some(KeyCode::Char('7')),
        57407 => Some(KeyCode::Char('8')),
        57408 => Some(KeyCode::Char('9')),
        57409 => Some(KeyCode::Char('.')),
        57410 => Some(KeyCode::Char('/')),
        57411 => Some(KeyCode::Char('*')),
        57412 => Some(KeyCode::Char('-')),
        57413 => Some(KeyCode::Char('+')),
        57414 => Some(KeyCode::Enter),
        57415 => Some(KeyCode::Char('=')),
        57416 => Some(KeyCode::Char(',')),
        57417 => Some(KeyCode::Left),
        57418 => Some(KeyCode::Right),
        57419 => Some(KeyCode::Up),
        57420 => Some(KeyCode::Down),
        57421 => Some(KeyCode::PageUp),
        57422 => Some(KeyCode::PageDown),
        57423 => Some(KeyCode::Home),
        57424 => Some(KeyCode::End),
        57425 => Some(KeyCode::Insert),
        57426 => Some(KeyCode::Delete),
        57427 => Some(KeyCode::KeypadBegin),
        _ => None,
    };
    if let Some(code) = keypad {
        return Some((code, KeyEventState::KEYPAD));
    }
    let code = match codepoint {
        57358 => KeyCode::CapsLock,
        57359 => KeyCode::ScrollLock,
        57360 => KeyCode::NumLock,
        57361 => KeyCode::PrintScreen,
        57362 => KeyCode::Pause,
        57363 => KeyCode::Menu,
        57376..=57398 => KeyCode::F((codepoint - 57376 + 13) as u8),
        57428 => KeyCode::Media(MediaKeyCode::Play),
        57429 => KeyCode::Media(MediaKeyCode::Pause),
        57430 => KeyCode::Media(MediaKeyCode::PlayPause),
        57431 => KeyCode::Media(MediaKeyCode::Reverse),
        57432 => KeyCode::Media(MediaKeyCode::Stop),
        57433 => KeyCode::Media(MediaKeyCode::FastForward),
        57434 => KeyCode::Media(MediaKeyCode::Rewind),
        57435 => KeyCode::Media(MediaKeyCode::TrackNext),
        57436 => KeyCode::Media(MediaKeyCode::TrackPrevious),
        57437 => KeyCode::Media(MediaKeyCode::Record),
        57438 => KeyCode::Media(MediaKeyCode::LowerVolume),
        57439 => KeyCode::Media(MediaKeyCode::RaiseVolume),
        57440 => KeyCode::Media(MediaKeyCode::MuteVolume),
        57441 => KeyCode::Modifier(ModifierKeyCode::LeftShift),
        57442 => KeyCode::Modifier(ModifierKeyCode::LeftControl),
        57443 => KeyCode::Modifier(ModifierKeyCode::LeftAlt),
        57444 => KeyCode::Modifier(ModifierKeyCode::LeftSuper),
        57445 => KeyCode::Modifier(ModifierKeyCode::LeftHyper),
        57446 => KeyCode::Modifier(ModifierKeyCode::LeftMeta),
        57447 => KeyCode::Modifier(ModifierKeyCode::RightShift),
        57448 => KeyCode::Modifier(ModifierKeyCode::RightControl),
        57449 => KeyCode::Modifier(ModifierKeyCode::RightAlt),
        57450 => KeyCode::Modifier(ModifierKeyCode::RightSuper),
        57451 => KeyCode::Modifier(ModifierKeyCode::RightHyper),
        57452 => KeyCode::Modifier(ModifierKeyCode::RightMeta),
        57453 => KeyCode::Modifier(ModifierKeyCode::IsoLevel3Shift),
        57454 => KeyCode::Modifier(ModifierKeyCode::IsoLevel5Shift),
        _ => return None,
    };
    Some((code, KeyEventState::empty()))
}

/// `CSI … u`, from "Fix Keyboard Input on Terminals - Please"
/// (https://www.leonerd.org.uk/hacks/fixterms/) or the kitty keyboard
/// protocol (https://sw.kovidgoyal.net/kitty/keyboard-protocol/):
///
/// ```text
/// CSI unicode-key-code:alternate-key-codes ; modifiers:event-type ; text-as-codepoints u
/// ```
fn parse_csi_u_encoded_key_code(buffer: &[u8]) -> Parse {
    let s = std::str::from_utf8(&buffer[2..buffer.len() - 1]).map_err(|_| Invalid)?;
    let mut split = s.split(';');
    let mut codepoints = split.next().ok_or(Invalid)?.split(':');
    let codepoint = next_parsed::<u32>(&mut codepoints)?;
    let (mut modifiers, kind, state_from_modifiers) =
        if let Ok((modifier_mask, kind_code)) = modifier_and_kind_parsed(&mut split) {
            (
                parse_modifiers(modifier_mask),
                parse_key_event_kind(kind_code),
                parse_modifiers_to_state(modifier_mask),
            )
        } else {
            (KeyModifiers::NONE, KeyEventKind::Press, KeyEventState::NONE)
        };
    let (mut code, state_from_code) =
        if let Some((code, state)) = translate_functional_key_code(codepoint) {
            (code, state)
        } else {
            let c = char::from_u32(codepoint).ok_or(Invalid)?;
            let code = match c {
                '\x1b' => KeyCode::Esc,
                '\r' => KeyCode::Enter,
                '\t' if modifiers.contains(KeyModifiers::SHIFT) => KeyCode::BackTab,
                '\t' => KeyCode::Tab,
                '\x7f' => KeyCode::Backspace,
                _ => KeyCode::Char(c),
            };
            (code, KeyEventState::empty())
        };
    if let KeyCode::Modifier(m) = code {
        let modifier = match m {
            ModifierKeyCode::LeftAlt | ModifierKeyCode::RightAlt => KeyModifiers::ALT,
            ModifierKeyCode::LeftControl | ModifierKeyCode::RightControl => KeyModifiers::CONTROL,
            ModifierKeyCode::LeftShift | ModifierKeyCode::RightShift => KeyModifiers::SHIFT,
            ModifierKeyCode::LeftSuper | ModifierKeyCode::RightSuper => KeyModifiers::SUPER,
            ModifierKeyCode::LeftHyper | ModifierKeyCode::RightHyper => KeyModifiers::HYPER,
            ModifierKeyCode::LeftMeta | ModifierKeyCode::RightMeta => KeyModifiers::META,
            _ => KeyModifiers::NONE,
        };
        modifiers |= modifier;
    }
    // With the kitty protocol's "report alternate keys", a key with Shift
    // comes with the shifted character for the keyboard layout.
    if modifiers.contains(KeyModifiers::SHIFT)
        && let Some(shifted) = codepoints
            .next()
            .and_then(|c| c.parse::<u32>().ok())
            .and_then(char::from_u32)
    {
        code = KeyCode::Char(shifted);
        modifiers.remove(KeyModifiers::SHIFT);
    }
    Ok(key(KeyEvent::new_with_kind_and_state(
        code,
        modifiers,
        kind,
        state_from_code | state_from_modifiers,
    )))
}

/// `CSI number ; modifiers ~`, for keys such as Delete and Page Up.
fn parse_csi_special_key_code(buffer: &[u8]) -> Parse {
    let s = std::str::from_utf8(&buffer[2..buffer.len() - 1]).map_err(|_| Invalid)?;
    let mut split = s.split(';');
    let first = next_parsed::<u8>(&mut split)?;
    let (modifiers, kind, state) =
        if let Ok((modifier_mask, kind_code)) = modifier_and_kind_parsed(&mut split) {
            (
                parse_modifiers(modifier_mask),
                parse_key_event_kind(kind_code),
                parse_modifiers_to_state(modifier_mask),
            )
        } else {
            (KeyModifiers::NONE, KeyEventKind::Press, KeyEventState::NONE)
        };
    let code = match first {
        1 | 7 => KeyCode::Home,
        2 => KeyCode::Insert,
        3 => KeyCode::Delete,
        4 | 8 => KeyCode::End,
        5 => KeyCode::PageUp,
        6 => KeyCode::PageDown,
        v @ 11..=15 => KeyCode::F(v - 10),
        v @ 17..=21 => KeyCode::F(v - 11),
        v @ 23..=26 => KeyCode::F(v - 12),
        v @ 28..=29 => KeyCode::F(v - 15),
        v @ 31..=34 => KeyCode::F(v - 17),
        _ => return Err(Invalid),
    };
    Ok(key(KeyEvent::new_with_kind_and_state(
        code, modifiers, kind, state,
    )))
}

fn mouse(kind: MouseEventKind, column: u16, row: u16, modifiers: KeyModifiers) -> Option<Parsed> {
    Some(Parsed::Event(Event::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers,
    })))
}

/// rxvt's mouse encoding: `CSI Cb ; Cx ; Cy M`.
fn parse_csi_rxvt_mouse(buffer: &[u8]) -> Parse {
    let s = std::str::from_utf8(&buffer[2..buffer.len() - 1]).map_err(|_| Invalid)?;
    let mut split = s.split(';');
    let cb = next_parsed::<u8>(&mut split)?
        .checked_sub(32)
        .ok_or(Invalid)?;
    let (kind, modifiers) = parse_cb(cb)?;
    let cx = next_parsed::<u16>(&mut split)?
        .checked_sub(1)
        .ok_or(Invalid)?;
    let cy = next_parsed::<u16>(&mut split)?
        .checked_sub(1)
        .ok_or(Invalid)?;
    Ok(mouse(kind, cx, cy, modifiers))
}

/// The normal mouse encoding: `CSI M` and three bytes.
fn parse_csi_normal_mouse(buffer: &[u8]) -> Parse {
    if buffer.len() < 6 {
        return Ok(None);
    }
    let cb = buffer[3].checked_sub(32).ok_or(Invalid)?;
    let (kind, modifiers) = parse_cb(cb)?;
    // The top left cell is 1, 1.
    let cx = u16::from(buffer[4].saturating_sub(32)).saturating_sub(1);
    let cy = u16::from(buffer[5].saturating_sub(32)).saturating_sub(1);
    Ok(mouse(kind, cx, cy, modifiers))
}

/// The SGR mouse encoding: `CSI < Cb ; Cx ; Cy`, then `M` for a press or
/// `m` for a release.
fn parse_csi_sgr_mouse(buffer: &[u8]) -> Parse {
    let last = buffer[buffer.len() - 1];
    if last != b'm' && last != b'M' {
        return if buffer.len() > MAX_REPORT {
            Err(Invalid)
        } else {
            Ok(None)
        };
    }
    let s = std::str::from_utf8(&buffer[3..buffer.len() - 1]).map_err(|_| Invalid)?;
    let mut split = s.split(';');
    let cb = next_parsed::<u8>(&mut split)?;
    let (kind, modifiers) = parse_cb(cb)?;
    let cx = next_parsed::<u16>(&mut split)?
        .checked_sub(1)
        .ok_or(Invalid)?;
    let cy = next_parsed::<u16>(&mut split)?
        .checked_sub(1)
        .ok_or(Invalid)?;
    // Unlike the other encodings, this one says which button went up.
    let kind = match kind {
        MouseEventKind::Down(button) if last == b'm' => MouseEventKind::Up(button),
        other => other,
    };
    Ok(mouse(kind, cx, cy, modifiers))
}

/// The byte of a mouse event that holds the button, the modifiers and
/// whether the mouse is dragging. From low to high, its bits are two bits
/// of the button number, Shift, Alt, Control, dragging, and two more bits
/// of the button number.
fn parse_cb(cb: u8) -> Result<(MouseEventKind, KeyModifiers), Invalid> {
    let button_number = (cb & 0b0000_0011) | ((cb & 0b1100_0000) >> 4);
    let dragging = cb & 0b0010_0000 == 0b0010_0000;
    let kind = match (button_number, dragging) {
        (0, false) => MouseEventKind::Down(MouseButton::Left),
        (1, false) => MouseEventKind::Down(MouseButton::Middle),
        (2, false) => MouseEventKind::Down(MouseButton::Right),
        (0, true) => MouseEventKind::Drag(MouseButton::Left),
        (1, true) => MouseEventKind::Drag(MouseButton::Middle),
        (2, true) => MouseEventKind::Drag(MouseButton::Right),
        (3, false) => MouseEventKind::Up(MouseButton::Left),
        (3, true) | (4, true) | (5, true) => MouseEventKind::Moved,
        (4, false) => MouseEventKind::ScrollUp,
        (5, false) => MouseEventKind::ScrollDown,
        (6, false) => MouseEventKind::ScrollLeft,
        (7, false) => MouseEventKind::ScrollRight,
        _ => return Err(Invalid),
    };
    let mut modifiers = KeyModifiers::empty();
    if cb & 0b0000_0100 != 0 {
        modifiers |= KeyModifiers::SHIFT;
    }
    if cb & 0b0000_1000 != 0 {
        modifiers |= KeyModifiers::ALT;
    }
    if cb & 0b0001_0000 != 0 {
        modifiers |= KeyModifiers::CONTROL;
    }
    Ok((kind, modifiers))
}

/// A bracketed paste: `CSI 200 ~`, the text, and `CSI 201 ~`.
fn parse_csi_bracketed_paste(buffer: &[u8]) -> Parse {
    if !buffer.ends_with(b"\x1b[201~") {
        return Ok(None);
    }
    let paste = String::from_utf8_lossy(&buffer[6..buffer.len() - 6]).into_owned();
    Ok(Some(Parsed::Event(Event::Paste(paste))))
}

/// The character that `buffer` starts with, none if it needs more bytes.
fn parse_utf8_char(buffer: &[u8]) -> Result<Option<char>, Invalid> {
    if let Ok(s) = std::str::from_utf8(buffer) {
        return s.chars().next().map(Some).ok_or(Invalid);
    }
    let required = match buffer[0] {
        0x00..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        0x80..=0xbf | 0xf8..=0xff => return Err(Invalid),
    };
    // Each byte after the first must be a continuation byte, 10xxxxxx.
    if buffer[1..].iter().any(|b| b & 0b1100_0000 != 0b1000_0000) {
        return Err(Invalid);
    }
    if buffer.len() < required {
        Ok(None)
    } else {
        Err(Invalid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Everything `bytes` parse to, given all at once, with no more input
    /// waiting after them.
    fn parse_with(bytes: &[u8], osc: bool) -> Vec<Input> {
        let expect = Arc::new(Expect::default());
        if osc {
            expect.start();
        }
        let mut parser = Parser::new(expect);
        let mut out = Vec::new();
        parser.advance(bytes, false, &mut out);
        out
    }

    fn parse(bytes: &[u8]) -> Vec<Input> {
        parse_with(bytes, false)
    }

    fn keys(bytes: &[u8]) -> Vec<KeyEvent> {
        parse(bytes)
            .into_iter()
            .map(|i| match i {
                Input::Event(Event::Key(k)) => k,
                other => panic!("not a key: {other:?}"),
            })
            .collect()
    }

    fn one_key(bytes: &[u8]) -> KeyEvent {
        match keys(bytes)[..] {
            [k] => k,
            ref other => panic!("{bytes:?} gave {other:?}"),
        }
    }

    fn one_event(bytes: &[u8]) -> Event {
        match &parse(bytes)[..] {
            [Input::Event(e)] => e.clone(),
            other => panic!("{bytes:?} gave {other:?}"),
        }
    }

    const NONE: KeyModifiers = KeyModifiers::NONE;
    const SHIFT: KeyModifiers = KeyModifiers::SHIFT;
    const ALT: KeyModifiers = KeyModifiers::ALT;
    const CONTROL: KeyModifiers = KeyModifiers::CONTROL;

    #[test]
    fn parses_plain_keys() {
        let k = |code, modifiers| KeyEvent::new(code, modifiers);
        let cases: &[(&[u8], KeyEvent)] = &[
            (b"\x1b", k(KeyCode::Esc, NONE)),
            (b"a", k(KeyCode::Char('a'), NONE)),
            (b"A", k(KeyCode::Char('A'), SHIFT)),
            (b"\x1bc", k(KeyCode::Char('c'), ALT)),
            (b"\x1bH", k(KeyCode::Char('H'), ALT | SHIFT)),
            (b"\x1b\x14", k(KeyCode::Char('t'), ALT | CONTROL)),
            (b"\x1b]", k(KeyCode::Char(']'), ALT)),
            (b"\r", k(KeyCode::Enter, NONE)),
            (b"\n", k(KeyCode::Char('j'), CONTROL)),
            (b"\t", k(KeyCode::Tab, NONE)),
            (b"\x7f", k(KeyCode::Backspace, NONE)),
            (b"\x00", k(KeyCode::Char(' '), CONTROL)),
            (b"\x1c", k(KeyCode::Char('4'), CONTROL)),
            ("ś".as_bytes(), k(KeyCode::Char('ś'), NONE)),
            ("😀".as_bytes(), k(KeyCode::Char('😀'), NONE)),
            (b"\x1bOD", k(KeyCode::Left, NONE)),
            (b"\x1bOP", k(KeyCode::F(1), NONE)),
            (b"\x1b[D", k(KeyCode::Left, NONE)),
            (b"\x1b[H", k(KeyCode::Home, NONE)),
            (b"\x1b[[A", k(KeyCode::F(1), NONE)),
            (b"\x1b[Z", k(KeyCode::BackTab, SHIFT)),
            (b"\x1b[1;5D", k(KeyCode::Left, CONTROL)),
            (b"\x1b[1;2R", k(KeyCode::F(3), SHIFT)),
            (b"\x1b[3~", k(KeyCode::Delete, NONE)),
            (b"\x1b[5;3~", k(KeyCode::PageUp, ALT)),
            (b"\x1b[15~", k(KeyCode::F(5), NONE)),
        ];
        for (bytes, want) in cases {
            assert_eq!(one_key(bytes), *want, "{bytes:?}");
        }
    }

    /// Keys in the kitty keyboard protocol.
    #[test]
    fn parses_csi_u_keys() {
        let k = |code, modifiers| KeyEvent::new(code, modifiers);
        let cases: &[(&[u8], KeyEvent)] = &[
            (b"\x1b[97u", k(KeyCode::Char('a'), NONE)),
            (b"\x1b[97;5u", k(KeyCode::Char('a'), CONTROL)),
            (b"\x1b[93;3u", k(KeyCode::Char(']'), ALT)),
            (b"\x1b[27u", k(KeyCode::Esc, NONE)),
            (b"\x1b[13;5u", k(KeyCode::Enter, CONTROL)),
            (b"\x1b[9;2u", k(KeyCode::BackTab, SHIFT)),
            (b"\x1b[127u", k(KeyCode::Backspace, NONE)),
            (b"\x1b[57376u", k(KeyCode::F(13), NONE)),
            (b"\x1b[97:65;2u", k(KeyCode::Char('A'), NONE)),
            (
                b"\x1b[57441;2u",
                k(KeyCode::Modifier(ModifierKeyCode::LeftShift), SHIFT),
            ),
            (
                b"\x1b[57399u",
                KeyEvent::new_with_kind_and_state(
                    KeyCode::Char('0'),
                    NONE,
                    KeyEventKind::Press,
                    KeyEventState::KEYPAD,
                ),
            ),
            (
                b"\x1b[97;1:3u",
                KeyEvent::new_with_kind(KeyCode::Char('a'), NONE, KeyEventKind::Release),
            ),
            (
                b"\x1b[97;65u",
                KeyEvent::new_with_kind_and_state(
                    KeyCode::Char('a'),
                    NONE,
                    KeyEventKind::Press,
                    KeyEventState::CAPS_LOCK,
                ),
            ),
        ];
        for (bytes, want) in cases {
            assert_eq!(one_key(bytes), *want, "{bytes:?}");
        }
    }

    #[test]
    fn parses_mouse_events() {
        let m = |kind, column, row, modifiers| {
            Event::Mouse(MouseEvent {
                kind,
                column,
                row,
                modifiers,
            })
        };
        let cases: &[(&[u8], Event)] = &[
            (
                b"\x1b[<0;20;10M",
                m(MouseEventKind::Down(MouseButton::Left), 19, 9, NONE),
            ),
            (
                b"\x1b[<0;20;10m",
                m(MouseEventKind::Up(MouseButton::Left), 19, 9, NONE),
            ),
            (
                b"\x1b[<32;20;10M",
                m(MouseEventKind::Drag(MouseButton::Left), 19, 9, NONE),
            ),
            (b"\x1b[<35;1;1M", m(MouseEventKind::Moved, 0, 0, NONE)),
            (b"\x1b[<64;5;6M", m(MouseEventKind::ScrollUp, 4, 5, NONE)),
            (
                b"\x1b[<18;5;6M",
                m(MouseEventKind::Down(MouseButton::Right), 4, 5, CONTROL),
            ),
            (
                b"\x1b[M0\x60\x70",
                m(MouseEventKind::Down(MouseButton::Left), 63, 79, CONTROL),
            ),
            (
                b"\x1b[32;30;40;M",
                m(MouseEventKind::Down(MouseButton::Left), 29, 39, NONE),
            ),
        ];
        for (bytes, want) in cases {
            assert_eq!(one_event(bytes), *want, "{bytes:?}");
        }
    }

    #[test]
    fn parses_pastes_and_focus() {
        assert_eq!(
            one_event(b"\x1b[200~a\x1b[1;5Db\r\n\x1b[201~"),
            Event::Paste("a\x1b[1;5Db\r\n".into())
        );
        assert_eq!(one_event(b"\x1b[I"), Event::FocusGained);
        assert_eq!(one_event(b"\x1b[O"), Event::FocusLost);
    }

    /// A sequence split between reads comes out whole, and a lone Esc
    /// waits for the next read when more input is already waiting.
    #[test]
    fn sequences_can_be_split_between_reads() {
        let mut parser = Parser::new(Arc::new(Expect::default()));
        let mut out = Vec::new();
        for (bytes, more) in [
            (&b"\x1b"[..], true),
            (b"[1;", false),
            (b"5D\xc5", false),
            (b"\x9b", false),
        ] {
            parser.advance(bytes, more, &mut out);
        }
        let want = [
            KeyEvent::new(KeyCode::Left, CONTROL),
            KeyEvent::new(KeyCode::Char('ś'), NONE),
        ];
        assert_eq!(out, want.map(|k| Input::Event(Event::Key(k))));
        // Without more input waiting, Esc is the key.
        parser.advance(b"\x1b", false, &mut out);
        assert_eq!(
            out.last(),
            Some(&Input::Event(Event::Key(KeyCode::Esc.into())))
        );
    }

    /// Without the kitty keyboard protocol, Esc is a single byte, which
    /// can come in one read with the sequence after it.
    #[test]
    fn esc_right_before_another_sequence() {
        let esc = Input::Event(Event::Key(KeyCode::Esc.into()));
        let moved = Input::Event(one_event(b"\x1b[<35;10;5M"));
        assert_eq!(parse(b"\x1b\x1b[<35;10;5M"), [esc.clone(), moved]);
        let up = Input::Event(Event::Key(KeyCode::Up.into()));
        assert_eq!(
            parse(b"\x1b\x1b\x1b[A"),
            [esc.clone(), esc.clone(), up.clone()]
        );
        assert_eq!(parse(b"\x1b\x1b"), [esc.clone(), esc.clone()]);

        // The same when the bytes come in two reads.
        let mut parser = Parser::new(Arc::new(Expect::default()));
        let mut out = Vec::new();
        parser.advance(b"\x1b", true, &mut out);
        parser.advance(b"\x1b[A", false, &mut out);
        assert_eq!(out, [esc, up]);
    }

    /// Reports and answers we don't know are dropped whole, and the keys
    /// after them still arrive. Crossterm's parser would have swallowed
    /// the keys up to the next `u` or `c`.
    #[test]
    fn reports_dont_swallow_keys() {
        assert_eq!(parse(b"\x1b[?997;1n"), [Input::Scheme(Scheme::Dark)]);
        assert_eq!(parse(b"\x1b[?997;2n"), [Input::Scheme(Scheme::Light)]);
        for report in [
            &b"\x1b[?2031;2$y"[..],
            b"\x1b[?996n",
            b"\x1b[>0;276;0c",
            b"\x1b[=1u",
            b"\x1b[?1;2;3x",
        ] {
            let mut bytes = report.to_vec();
            bytes.extend(b"ab");
            assert_eq!(
                keys(&bytes),
                [
                    KeyEvent::new(KeyCode::Char('a'), NONE),
                    KeyEvent::new(KeyCode::Char('b'), NONE)
                ],
                "{report:?}"
            );
        }
    }

    /// The answers Rex gives to `terminal::query`, with keys typed in the
    /// middle of them.
    fn answers(theme: bool) -> Vec<u8> {
        let mut bytes = b"\x1b[?1ux".to_vec();
        if theme {
            bytes.extend(b"\x1b]10;rgb:3838/3a3a/4242\x1b\\\x1b]11;rgb:fafa/fafa/fafa\x07");
        }
        for i in 0..16 {
            bytes.extend(format!("\x1b]4;{i};rgb:{i:02x}{i:02x}/0000/ffff\x1b\\").bytes());
        }
        bytes.extend(b"\x1b[?62;22cy");
        bytes
    }

    #[test]
    fn gathers_the_answers_to_a_query() {
        let x = Input::Event(Event::Key(KeyEvent::new(KeyCode::Char('x'), NONE)));
        let y = Input::Event(Event::Key(KeyEvent::new(KeyCode::Char('y'), NONE)));
        let out = parse_with(&answers(true), true);
        let mut ansi = [0; 16];
        for (i, c) in ansi.iter_mut().enumerate() {
            *c = (i as u32) << 16 | 0xff;
        }
        let colors = TerminalColors {
            fg: 0x383a42,
            bg: 0xfafafa,
            ansi,
        };
        let done = Input::Answers(Answers {
            colors: Some(colors),
            keyboard: true,
        });
        assert_eq!(out, [x.clone(), done, y.clone()]);

        // Without a theme, Rex leaves out the text and background colors.
        let done = Input::Answers(Answers {
            colors: None,
            keyboard: true,
        });
        assert_eq!(parse_with(&answers(false), true), [x, done, y]);
    }

    /// Before a query, `ESC ]` is Alt+], so the answers to it come out as
    /// keys, as they did with crossterm.
    #[test]
    fn osc_strings_need_a_query() {
        let out = parse(b"\x1b]11;rgb:0/0/0\x07");
        assert_eq!(
            out[0],
            Input::Event(Event::Key(KeyEvent::new(KeyCode::Char(']'), ALT)))
        );
        assert_eq!(out.len(), 14);
        // An Esc that doesn't end the OSC string drops it.
        let out = parse_with(b"\x1b]11;rgb:0/0/0\x1bab", true);
        assert_eq!(
            out,
            [Input::Event(Event::Key(KeyEvent::new(
                KeyCode::Char('b'),
                NONE
            )))]
        );
    }

    /// The answer to the last question ends the wait for answers.
    #[test]
    fn the_last_answer_ends_the_query() {
        let expect = Arc::new(Expect::default());
        expect.start();
        let mut parser = Parser::new(expect.clone());
        let mut out = Vec::new();
        parser.advance(b"\x1b[?62c", false, &mut out);
        assert!(!expect.active());
        parser.advance(b"\x1b]", false, &mut out);
        assert_eq!(
            out[1],
            Input::Event(Event::Key(KeyEvent::new(KeyCode::Char(']'), ALT)))
        );
    }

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
            "rgb:+f/0/0",
            "#+f+f+f",
            "#12345",
            "red",
        ] {
            assert_eq!(parse_color(bad), None, "{bad}");
        }
    }
}
