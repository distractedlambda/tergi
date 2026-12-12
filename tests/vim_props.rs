//! Compares the vim keys of the text boxes with Neovim.
//!
//! Each case starts both with the same text and cursor in normal mode,
//! types the same commands into both, and checks that the text, the
//! cursor and the unnamed register come out the same. Neovim runs the
//! keys through `vim_props.lua`. Without `nvim` on the PATH, the tests
//! skip themselves.

use std::io::Write as _;
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use proptest::prelude::*;
use tergi::ui::textarea::{Mode, Register, TextArea};

use crate::common;

const SCRIPT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/vim_props.lua");

fn have_nvim() -> bool {
    static HAVE: OnceLock<bool> = OnceLock::new();
    *HAVE.get_or_init(|| {
        let ok = Command::new("nvim")
            .arg("--version")
            .stdout(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            eprintln!("skipped: there's no nvim to compare the vim keys with");
        }
        ok
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum K {
    Ch(char),
    /// A character that Neovim gets as it is, where `Ch` would map it:
    /// `Y` in visual mode, which Neovim doesn't map to `y$` there.
    Raw(char),
    Esc,
    Enter,
    Bs,
    Del,
    Left,
    Right,
    Up,
    Down,
    End,
    CtrlR,
}

impl K {
    fn event(self) -> KeyEvent {
        let code = match self {
            K::Ch(c) | K::Raw(c) => KeyCode::Char(c),
            K::Esc => KeyCode::Esc,
            K::Enter => KeyCode::Enter,
            K::Bs => KeyCode::Backspace,
            K::Del => KeyCode::Delete,
            K::Left => KeyCode::Left,
            K::Right => KeyCode::Right,
            K::Up => KeyCode::Up,
            K::Down => KeyCode::Down,
            K::End => KeyCode::End,
            K::CtrlR => return KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
        };
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn nvim(self) -> String {
        match self {
            K::Ch('<') => "<lt>".to_string(),
            // Neovim maps `Y` to `y$`. After a command that fails, it
            // drops mapped keys that were typed ahead, which a person
            // typing after the beep wouldn't see.
            K::Ch('Y') => "y$".to_string(),
            K::Ch(c) | K::Raw(c) => c.to_string(),
            K::Esc => "<Esc>".to_string(),
            K::Enter => "<CR>".to_string(),
            K::Bs => "<BS>".to_string(),
            K::Del => "<Del>".to_string(),
            K::Left => "<Left>".to_string(),
            K::Right => "<Right>".to_string(),
            K::Up => "<Up>".to_string(),
            K::Down => "<Down>".to_string(),
            K::End => "<End>".to_string(),
            K::CtrlR => "<C-r>".to_string(),
        }
    }
}

fn keys_text(keys: &[K]) -> String {
    keys.iter().map(|k| k.nvim()).collect()
}

/// Characters for the text: word characters, blanks, punctuation, a
/// character of two bytes and a wide one.
const TEXT: &str = "[abA_ .,()é日\t]";

/// Characters to type. In a change whose motion fails, they run as
/// commands in normal mode, so they are ones that both understand.
const TYPED: [char; 8] = ['a', 'b', 'x', 'A', '_', ' ', 'é', '日'];

fn chars(s: &str) -> Vec<K> {
    s.chars().map(K::Ch).collect()
}

fn count() -> impl Strategy<Value = Vec<K>> {
    prop_oneof![
        6 => Just(vec![]),
        3 => (1u32..4).prop_map(|n| chars(&n.to_string())),
        1 => (10u32..13).prop_map(|n| chars(&n.to_string())),
    ]
}

fn arg() -> impl Strategy<Value = char> {
    TEXT.prop_map(|s| s.chars().next().unwrap_or('a'))
}

fn motion() -> impl Strategy<Value = Vec<K>> {
    let single = prop::sample::select(vec![
        K::Ch('h'),
        K::Ch('j'),
        K::Ch('k'),
        K::Ch('l'),
        K::Ch('w'),
        K::Ch('W'),
        K::Ch('b'),
        K::Ch('B'),
        K::Ch('e'),
        K::Ch('E'),
        K::Ch('0'),
        K::Ch('^'),
        K::Ch('$'),
        K::Ch('G'),
        K::Ch('{'),
        K::Ch('}'),
        K::Ch('+'),
        K::Ch('-'),
        K::Ch('_'),
        K::Ch(' '),
        K::Ch(';'),
        K::Ch(','),
        K::Bs,
        K::Enter,
        K::Left,
        K::Right,
        K::Up,
        K::Down,
        K::End,
    ]);
    // Not Home or `|`: Neovim caches the cursor's column there without
    // noting which position it belongs to, so if the next command moves
    // the cursor back to where it was before, `j` and `k` use the wrong
    // column. The unit tests in src/ui/textarea/vim.rs cover them.
    prop_oneof![
        8 => single.prop_map(|k| vec![k]),
        2 => (prop::sample::select(vec!['f', 'F', 't', 'T']), arg())
            .prop_map(|(f, c)| vec![K::Ch(f), K::Ch(c)]),
        1 => Just(chars("gg")),
    ]
}

/// Typing in insert mode, then Esc.
fn typing() -> impl Strategy<Value = Vec<K>> {
    let key = prop_oneof![
        6 => prop::sample::select(TYPED.to_vec()).prop_map(K::Ch),
        3 => prop::sample::select(vec![
            K::Enter,
            K::Bs,
            K::Del,
            K::Left,
            K::Right,
            K::Up,
            K::Down,
            // No Home: when a change fails, these keys run in normal
            // mode, where Home hits the quirk `motion` explains.
            K::End,
        ]),
    ];
    prop::collection::vec(key, 0..6).prop_map(|mut keys| {
        keys.push(K::Esc);
        keys
    })
}

/// A count and a motion, but no count before `0`, which would make it
/// part of the count.
fn counted_motion() -> impl Strategy<Value = Vec<K>> {
    (count(), motion()).prop_map(|(n, m)| {
        if m == [K::Ch('0')] {
            m
        } else {
            [n, m].concat()
        }
    })
}

/// What to do with a visual selection: an operator, or Esc. Counts only
/// go before keys that ignore them or repeat them in both, because a count
/// before `I` repeats the typing, which tergi doesn't. There's no `A`:
/// Neovim decides whether it appends after the last character from
/// display columns that an earlier command left behind, and on a
/// character of several bytes it inserts inside the character. The unit
/// tests in src/ui/textarea/vim.rs cover it.
fn visual_end() -> impl Strategy<Value = Vec<K>> {
    prop_oneof![
        5 => prop::sample::select(vec![
            K::Ch('x'),
            K::Ch('X'),
            K::Ch('D'),
            K::Ch('y'),
            K::Raw('Y'),
            K::Ch('J'),
            K::Ch('~'),
            K::Ch('u'),
            K::Ch('U'),
            K::Del,
            K::Esc,
        ])
        .prop_map(|k| vec![k]),
        3 => (count(), prop::sample::select(vec!['d', 'y', 'p', 'P']))
            .prop_map(|(mut keys, c)| {
                keys.push(K::Ch(c));
                keys
            }),
        3 => (
            prop::sample::select(vec!['c', 's', 'C', 'S', 'R', 'I']),
            typing()
        )
            .prop_map(|(c, typed)| [vec![K::Ch(c)], typed].concat()),
        1 => arg().prop_map(|c| vec![K::Ch('r'), K::Ch(c)]),
    ]
}

/// `v` or `V`, then motions, text objects, `o` and switches between `v`
/// and `V`, then what to do with the selection, or the key that started
/// it again, which leaves visual mode.
fn visual() -> impl Strategy<Value = Vec<K>> {
    #[derive(Debug, Clone)]
    enum Step {
        Keys(Vec<K>),
        Object(Vec<K>),
        Switch,
    }
    let step = prop_oneof![
        6 => counted_motion().prop_map(Step::Keys),
        1 => Just(Step::Keys(vec![K::Ch('o')])),
        1 => Just(Step::Switch),
        2 => (
            count(),
            prop::sample::select(vec!['i', 'a']),
            prop::sample::select(vec!['w', 'W'])
        )
            .prop_map(|(n, a, b)| Step::Object([n, vec![K::Ch(a), K::Ch(b)]].concat())),
    ];
    (
        any::<bool>(),
        prop::collection::vec(step, 0..4),
        prop_oneof![5 => visual_end().prop_map(Some), 1 => Just(None)],
    )
        .prop_map(|(lines, steps, end)| {
            // Which visual mode it's in, so that a switch doesn't leave
            // it, which the keys after it don't expect. A text object
            // makes it `v`, unless it fails, so after one it's unknown.
            let mut line = Some(lines);
            let key = |line: bool| K::Ch(if line { 'V' } else { 'v' });
            // Esc drops a count that Del left, as in `12<Del>`, because
            // a count before `v` sets the size of the selection, which
            // tergi leaves out.
            let mut keys = vec![K::Esc, key(lines)];
            for s in steps {
                match s {
                    Step::Keys(k) => keys.extend(k),
                    Step::Object(k) => {
                        keys.extend(k);
                        line = None;
                    }
                    Step::Switch => {
                        if let Some(l) = &mut line {
                            *l = !*l;
                            keys.push(key(*l));
                        }
                    }
                }
            }
            match (end, line) {
                (Some(e), _) => keys.extend(e),
                (None, Some(l)) => keys.push(key(l)),
                (None, None) => keys.push(K::Esc),
            }
            keys
        })
}

fn command() -> impl Strategy<Value = Vec<K>> {
    let op_target = prop_oneof![
        6 => motion(),
        2 => Just(vec![]),
        2 => (
            prop::sample::select(vec!['i', 'a']),
            prop::sample::select(vec!['w', 'W'])
        )
            .prop_map(|(a, b)| vec![K::Ch(a), K::Ch(b)]),
    ];
    let op = (
        count(),
        prop::sample::select(vec!['d', 'c', 'y']),
        count(),
        op_target,
        typing(),
    )
        .prop_map(|(n, op, m, target, typed)| {
            let mut keys = n;
            keys.push(K::Ch(op));
            if target != [K::Ch('0')] {
                keys.extend(m);
            }
            // An empty target means the operator twice, as in `dd`.
            if target.is_empty() {
                keys.push(K::Ch(op));
            } else {
                keys.extend(target);
            }
            if op == 'c' {
                keys.extend(typed);
            }
            keys
        });
    let simple = (
        count(),
        prop::sample::select(vec![
            K::Ch('x'),
            K::Ch('X'),
            K::Ch('D'),
            K::Ch('Y'),
            K::Ch('p'),
            K::Ch('P'),
            K::Ch('J'),
            K::Ch('~'),
            K::Ch('u'),
            K::CtrlR,
            K::Del,
        ]),
    )
        .prop_map(|(mut keys, k)| {
            keys.push(k);
            keys
        });
    let change = (count(), prop::sample::select(vec!['C', 's', 'S']), typing()).prop_map(
        |(mut keys, c, typed)| {
            keys.push(K::Ch(c));
            keys.extend(typed);
            keys
        },
    );
    let insert = (
        prop::sample::select(vec!['i', 'a', 'I', 'A', 'o', 'O']),
        typing(),
    )
        .prop_map(|(c, typed)| {
            let mut keys = vec![K::Ch(c)];
            keys.extend(typed);
            keys
        });
    prop_oneof![
        // Counts before inserts, which repeat the typing, aren't
        // supported.
        5 => counted_motion(),
        5 => op,
        4 => visual(),
        3 => simple,
        1 => (count(), arg()).prop_map(|(mut keys, c)| {
            keys.push(K::Ch('r'));
            keys.push(K::Ch(c));
            keys
        }),
        2 => change,
        2 => insert,
        1 => Just(vec![K::Esc]),
    ]
}

#[derive(Debug, Clone)]
struct Case {
    lines: Vec<String>,
    row: usize,
    /// Which grapheme of the row the cursor starts on.
    grapheme: usize,
    /// What the register starts with, and whether it's lines. It's never
    /// empty, because `p` from an empty register is an error in Neovim,
    /// which drops the keys after it.
    register: (String, bool),
    /// The keys, command by command.
    commands: Vec<Vec<K>>,
    /// Whether Neovim gets each command on its own, as when a person
    /// types them. Otherwise it gets all the keys at once, which lets a
    /// count that one command leaves over go on to the next. Formatting
    /// caches a column in a way that a person typing doesn't see, but
    /// that leaks into the next command when it comes in the same batch.
    separately: bool,
    /// The box's text width, which `gq` and `gw` wrap lines to, or 0 for
    /// none. Cases with one set Neovim's options for formatting.
    text_width: usize,
}

fn case() -> impl Strategy<Value = Case> {
    let line = prop::string::string_regex(&format!("{TEXT}{{0,10}}"))
        .unwrap_or_else(|e| panic!("bad regex: {e}"));
    (
        prop::collection::vec(line, 1..6),
        any::<prop::sample::Index>(),
        any::<prop::sample::Index>(),
        prop::sample::select(vec!["Z", "Z\nY", "日 "]),
        any::<bool>(),
        prop::collection::vec(command(), 1..8),
    )
        .prop_map(|(lines, row, grapheme, reg, linewise, commands)| {
            let row = row.index(lines.len());
            let n = unicode_segmentation::UnicodeSegmentation::graphemes(lines[row].as_str(), true)
                .count();
            Case {
                grapheme: if n == 0 { 0 } else { grapheme.index(n) },
                lines,
                row,
                register: (reg.to_string(), linewise),
                commands,
                separately: false,
                text_width: 0,
            }
        })
}

// Formatting with `gq` and `gw` gets cases of its own, with paragraphs of
// words, list items, indents and blank lines, and a text width small
// enough that lines break often.

/// A line of text to format: blank, or words after an indent and maybe
/// a list marker, some of which `formatlistpat` doesn't take.
fn format_line() -> impl Strategy<Value = String> {
    let word = prop::sample::select(vec![
        "a",
        "to",
        "the",
        "word",
        "quick",
        "brown",
        "(paren",
        "paren)",
        ")",
        "end.",
        "x,",
        "日本",
        "été",
        "longerword",
        "averyveryverylongword",
    ]);
    let sep = prop::sample::select(vec![" ", " ", " ", " ", "  ", "\t"]);
    let indent = prop::sample::select(vec!["", "", "", "", " ", "  ", "    ", "\t"]);
    let marker = prop::sample::select(vec![
        "", "", "", "", "", "- ", "* ", "+  ", "1. ", "12) ", "3:\t", "-", "4.", "2 ", "-x ",
    ]);
    let trail = prop::sample::select(vec!["", "", "", " ", "  "]);
    prop_oneof![
        1 => prop::sample::select(vec!["", "", " ", "\t"]).prop_map(str::to_string),
        6 => (
            indent,
            marker,
            prop::collection::vec((word, sep), 1..10),
            trail
        )
            .prop_map(|(indent, marker, words, trail)| {
                let mut s = format!("{indent}{marker}");
                for (i, (w, sep)) in words.into_iter().enumerate() {
                    if i > 0 {
                        s.push_str(sep);
                    }
                    s.push_str(w);
                }
                s.push_str(trail);
                s
            }),
    ]
}

/// `gq` or `gw` with a motion, the same keys again or `q` for lines, or
/// a text object, and counts.
fn format_op() -> impl Strategy<Value = Vec<K>> {
    #[derive(Debug, Clone)]
    enum Target {
        Motion(Vec<K>),
        Again,
        /// `q`, which only `gq` takes. After `gw` it cancels it.
        Q,
        Object(Vec<K>),
    }
    let target = prop_oneof![
        5 => motion().prop_map(Target::Motion),
        2 => Just(Target::Again),
        2 => Just(Target::Q),
        1 => (
            prop::sample::select(vec!['i', 'a']),
            prop::sample::select(vec!['w', 'W'])
        )
            .prop_map(|(a, b)| Target::Object(vec![K::Ch(a), K::Ch(b)])),
    ];
    (count(), any::<bool>(), count(), target).prop_map(|(n, keep, m, target)| {
        let op = if keep { 'w' } else { 'q' };
        let mut keys = n;
        keys.extend([K::Ch('g'), K::Ch(op)]);
        match target {
            Target::Motion(t) => {
                if t != [K::Ch('0')] {
                    keys.extend(m);
                }
                keys.extend(t);
            }
            Target::Again => {
                keys.extend(m);
                keys.extend([K::Ch('g'), K::Ch(op)]);
            }
            Target::Q => {
                keys.extend(m);
                keys.push(K::Ch('q'));
            }
            Target::Object(t) => {
                keys.extend(m);
                keys.extend(t);
            }
        }
        keys
    })
}

/// A selection, then `gq` or `gw` on it.
fn format_visual() -> impl Strategy<Value = Vec<K>> {
    (
        any::<bool>(),
        prop::collection::vec(
            prop_oneof![5 => counted_motion(), 1 => Just(vec![K::Ch('o')])],
            0..3,
        ),
        any::<bool>(),
    )
        .prop_map(|(lines, steps, keep)| {
            let mut keys = vec![K::Esc, K::Ch(if lines { 'V' } else { 'v' })];
            keys.extend(steps.concat());
            keys.extend([K::Ch('g'), K::Ch(if keep { 'w' } else { 'q' })]);
            keys
        })
}

/// Commands for the format cases. Nothing types text, because Neovim's
/// 'autoindent' and 'expandtab', which formatting needs, would change
/// what typing does.
fn format_command() -> impl Strategy<Value = Vec<K>> {
    let simple = (
        count(),
        prop::sample::select(vec![
            K::Ch('u'),
            K::CtrlR,
            K::Ch('J'),
            K::Ch('x'),
            K::Ch('p'),
        ]),
    )
        .prop_map(|(mut keys, k)| {
            keys.push(k);
            keys
        });
    prop_oneof![
        3 => counted_motion(),
        6 => format_op(),
        3 => format_visual(),
        2 => simple,
    ]
}

fn format_case() -> impl Strategy<Value = Case> {
    (
        prop::collection::vec(format_line(), 1..8),
        any::<prop::sample::Index>(),
        any::<prop::sample::Index>(),
        5usize..31,
        prop::collection::vec(format_command(), 1..5),
    )
        .prop_map(|(lines, row, grapheme, text_width, commands)| {
            let row = row.index(lines.len());
            let n = unicode_segmentation::UnicodeSegmentation::graphemes(lines[row].as_str(), true)
                .count();
            Case {
                grapheme: if n == 0 { 0 } else { grapheme.index(n) },
                lines,
                row,
                register: ("Z".to_string(), false),
                commands,
                separately: true,
                text_width,
            }
        })
}

/// What a run leaves: the lines, the cursor, and the register's text and
/// whether it holds lines.
#[derive(Debug, PartialEq, Eq)]
struct Result {
    lines: Vec<String>,
    cursor: (usize, usize),
    register: (String, bool),
}

fn start_col(c: &Case) -> usize {
    unicode_segmentation::UnicodeSegmentation::grapheme_indices(c.lines[c.row].as_str(), true)
        .nth(c.grapheme)
        .map_or(0, |(i, _)| i)
}

fn run_tergi(c: &Case) -> Result {
    let mut t = TextArea::with_text(true, &c.lines.join("\n"));
    t.text_width = (c.text_width > 0).then_some(c.text_width);
    t.set_vim_mode(Mode::Normal);
    t.set_cursor(c.row, start_col(c));
    let mut reg = Register::new(&c.register.0, c.register.1);
    for k in c.commands.iter().flatten().chain([&K::Esc]) {
        t.handle_key_with(k.event(), Some(&mut reg));
    }
    let text = t.text();
    let register = if reg.text().is_empty() {
        (String::new(), false)
    } else {
        (reg.text().to_string(), reg.linewise())
    };
    Result {
        lines: text.split('\n').map(str::to_string).collect(),
        cursor: t.cursor(),
        register,
    }
}

/// The batches of keys that Neovim gets, in its notation, with Esc at the
/// end of the last.
fn batches(c: &Case) -> Vec<String> {
    let mut out: Vec<String> = if c.separately {
        c.commands.iter().map(|k| keys_text(k)).collect()
    } else {
        vec![keys_text(&c.commands.concat())]
    };
    if let Some(last) = out.last_mut() {
        last.push_str("<Esc>");
    }
    out
}

fn hex(s: &str) -> String {
    s.bytes().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> String {
    let bytes: Vec<u8> = (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap_or(b'?'))
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn run_nvim(c: &Case) -> Result {
    let mut input = format!(
        "{} {}\n{}\n{}\n{}\n{}\n",
        c.row,
        start_col(c),
        batches(c)
            .iter()
            .map(|b| hex(b))
            .collect::<Vec<_>>()
            .join(","),
        if c.register.1 { "V" } else { "v" },
        hex(&c.register.0),
        c.text_width,
    );
    for l in &c.lines {
        input.push_str(&hex(l));
        input.push('\n');
    }
    let mut child = Command::new("nvim")
        .args(["--clean", "--headless", "-n", "-i", "NONE", "-l", SCRIPT])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("couldn't run nvim: {e}"));
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(input.as_bytes())
            .unwrap_or_else(|e| panic!("couldn't write to nvim: {e}"));
    }
    let out = child
        .wait_with_output()
        .unwrap_or_else(|e| panic!("nvim failed: {e}"));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let Some(at) = stdout.rfind("\nRESULT\n") else {
        panic!(
            "nvim gave no result:\n{stdout}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    let mut fields = stdout[at + 8..].lines();
    let mut next = || fields.next().unwrap_or_else(|| panic!("short result"));
    let cursor_line = next();
    let mut parts = cursor_line.split(' ');
    let mut num = || {
        parts
            .next()
            .and_then(|p| p.parse().ok())
            .unwrap_or_else(|| panic!("bad cursor {cursor_line:?}"))
    };
    let cursor = (num(), num());
    let linewise = next() == "V";
    let mut text = unhex(next());
    let mut lines = Vec::new();
    loop {
        let l = next();
        if l == "END" {
            break;
        }
        lines.push(unhex(l));
    }
    if linewise {
        text.pop();
    }
    let register = if text.is_empty() {
        (String::new(), false)
    } else {
        (text, linewise)
    };
    Result {
        lines,
        cursor,
        register,
    }
}

fn check(c: &Case) -> std::result::Result<(), TestCaseError> {
    if !have_nvim() {
        return Ok(());
    }
    let ours = run_tergi(c);
    let theirs = run_nvim(c);
    prop_assert_eq!(
        &ours,
        &theirs,
        "keys {} on {:?} with the cursor at {:?}, {:?} in the register and text width {}",
        batches(c).join(""),
        c.lines,
        (c.row, start_col(c)),
        c.register,
        c.text_width
    );
    Ok(())
}

common::split_proptest! {
    config = ProptestConfig::default();
    parts = [part_1 part_2 part_3 part_4];

    fn vim_keys_match_neovim(c in case()) {
        check(&c)?;
    }
}

common::split_proptest! {
    config = ProptestConfig::default();
    parts = [format_1 format_2 format_3 format_4];

    fn formatting_matches_neovim(c in format_case()) {
        check(&c)?;
    }
}
