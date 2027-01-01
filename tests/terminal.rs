//! Reading the terminal: the answers to tergi's queries, the reports that
//! make it ask again, and the keys around them (`src/terminal/`). These
//! tests run the real executable on a pseudo-terminal and play the
//! terminal's part, since the main loop does the asking.

use bstr::ByteSlice as _;
use rustix::process::Signal;

use crate::common::Scratch;
use crate::common::pty::{Terminal, signal};

/// The answers to the color questions of a query, for text color `fg` on
/// background `bg`, and the answer to the kitty keyboard protocol's
/// question if `keyboard`.
fn answers(fg: u32, bg: u32, keyboard: bool) -> Vec<u8> {
    let rgb = |c: u32| {
        let [_, r, g, b] = c.to_be_bytes();
        format!("rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}")
    };
    let mut out = String::new();
    if keyboard {
        out.push_str("\x1b[?0u");
    }
    out.push_str(&format!("\x1b]10;{}\x1b\\", rgb(fg)));
    // Some terminals end OSC strings with BEL instead of ST.
    out.push_str(&format!("\x1b]11;{}\x07", rgb(bg)));
    let ansi = [
        0x1d1f21, 0xcc6666, 0xb5bd68, 0xf0c674, 0x81a2be, 0xb294bb, 0x8abeb7, 0xc5c8c6, 0x666666,
        0xd54e53, 0xb9ca4a, 0xe7c547, 0x7aa6da, 0xc397d8, 0x70c0b1, 0xeaeaea,
    ];
    for (i, c) in ansi.into_iter().enumerate() {
        out.push_str(&format!("\x1b]4;{i};{}\x1b\\", rgb(c)));
    }
    out.into_bytes()
}

/// The end of the SGR sequence that draws on background `bg`. Crossterm
/// sets the text color in the same sequence.
fn background(bg: u32) -> Vec<u8> {
    let [_, r, g, b] = bg.to_be_bytes();
    format!("48;2;{r};{g};{b}m").into_bytes()
}

/// How many queries tergi has sent.
fn queries(out: &[u8]) -> usize {
    out.find_iter(b"\x1b]11;?").count()
}

/// In Rex, tergi takes the terminal's colors, and asks for them again
/// when the terminal reports that it switched between a dark and a light
/// scheme, or when it gets the focus back.
#[test]
fn the_theme_follows_the_terminal() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    s.commit_all("first");
    let (dark, light, other) = (0x102030, 0xfafafa, 0x203040);
    let mut t = Terminal::start_answering(
        &s,
        None,
        |cmd, _| {
            cmd.env("TERM_PROGRAM", "rex");
        },
        answers(0xc5c8c6, dark, true),
    );
    t.wait_for(
        "the terminal's background",
        |out| out.find(background(dark)).is_some(),
        || {},
    );
    let out = t.output();
    assert_eq!(queries(&out), 1);
    // It asked whether the terminal has the kitty keyboard protocol, and
    // turned it on when it did.
    assert!(out.find(b"\x1b[?u").is_some());
    assert!(out.find(b"\x1b[>1u").is_some());
    // And it asked for reports of the color scheme.
    assert!(out.find(b"\x1b[?2031h").is_some());

    t.answer_with(answers(0x383a42, light, false));
    t.type_bytes(b"\x1b[?997;2n");
    t.wait_for(
        "the light background",
        |out| out.find(background(light)).is_some(),
        || {},
    );
    // Only the first query asks about the keyboard.
    assert_eq!(t.output().find_iter(b"\x1b[?u").count(), 1);

    t.answer_with(answers(0xc5c8c6, other, false));
    t.type_bytes(b"\x1b[I");
    t.wait_for(
        "the other background",
        |out| out.find(background(other)).is_some(),
        || {},
    );
    assert_eq!(queries(&t.output()), 3);

    // Keys right after a report still arrive, even while the answers are
    // missing. `q` quits.
    t.answer_with(Vec::new());
    t.type_bytes(b"\x1b[?997;1nq");
    let (status, out) = t.finish();
    assert!(status.success(), "{status}");
    assert_eq!(queries(&out), 4);
    // Quitting turns the reports and the keyboard protocol off again.
    assert!(out.find(b"\x1b[?2031l").is_some());
    assert!(out.find(b"\x1b[<1u").is_some());
}

/// Outside Rex, tergi keeps its own theme, and the terminal's colors
/// don't show.
#[test]
fn outside_rex_the_theme_is_tergis() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    s.commit_all("first");
    let bg = 0x102030;
    let mut t = Terminal::start_answering(&s, None, |_, _| {}, answers(0xc5c8c6, bg, false));
    t.wait_for("the history", |out| out.find(b"first").is_some(), || {});
    t.type_bytes(b"q");
    let (status, out) = t.finish();
    assert!(status.success(), "{status}");
    assert_eq!(queries(&out), 1);
    assert_eq!(out.find(background(bg)), None);
    // Without an answer to the kitty protocol's question, it stays off.
    assert_eq!(out.find(b"\x1b[>1u"), None);
}

/// How many frames a tool has drawn, each in a synchronized update.
fn frames(out: &[u8]) -> usize {
    out.find_iter(b"\x1b[?2026h").count()
}

/// Mouse moves and steps of the wheel that pile up while a tool is busy
/// cost it a few frames, not one each, and the key after them still
/// arrives.
#[test]
fn a_burst_of_mouse_moves_costs_few_frames() {
    const MOVES: usize = 200;
    let s = Scratch::new();
    s.write("a.md", "words\n");
    s.commit_all("first");
    for args in [&["tergi"][..], &["terdown", "a.md"], &["tess", "a.md"]] {
        let mut t = Terminal::tool(args, s.path(), None);
        let shown = if args[0] == "tergi" {
            &b"first"[..]
        } else {
            b"words"
        };
        t.wait_for("the first frame", |out| out.find(shown).is_some(), || {});
        // A stopped tool is as busy as can be.
        signal(t.pid(), Signal::STOP);
        let before = frames(&t.output());
        let mut burst = String::new();
        for i in 0..MOVES {
            // 35 is a move without a button, and 65 a step down.
            let button = if i % 4 == 3 { 65 } else { 35 };
            burst.push_str(&format!("\x1b[<{button};{};5M", 10 + i % 50));
        }
        burst.push('q');
        t.type_bytes(burst.as_bytes());
        signal(t.pid(), Signal::CONT);
        let (status, out) = t.finish();
        assert!(status.success(), "{args:?}: {status}");
        let drawn = frames(&out) - before;
        assert!(drawn < MOVES / 4, "{args:?} drew {drawn} frames");
    }
}
