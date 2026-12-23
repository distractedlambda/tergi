//! Makes the table that `src/highlight/unicode.rs` looks characters up
//! in. It comes from the crate that Logos reads its patterns with, so the
//! lexers see the same version of Unicode everywhere.

use std::collections::BTreeMap;
use std::fmt::{Debug, Write as _};
use std::path::Path;

use regex_syntax::hir::{Class, HirKind};

/// The classes of characters that lexers ask about. Each becomes a
/// constant with this name.
const CLASSES: [(&str, &str); 18] = [
    ("LETTER", r"\p{L}"),
    ("MODIFIER_LETTER", r"\p{Lm}"),
    ("LETTER_NUMBER", r"\p{Nl}"),
    ("DIGIT", r"\p{Nd}"),
    ("COMBINING_MARK", r"[\p{Mn}\p{Mc}]"),
    ("ENCLOSING_MARK", r"\p{Me}"),
    ("SYMBOL", r"\p{S}"),
    ("CURRENCY", r"\p{Sc}"),
    ("MODIFIER_SYMBOL", r"\p{Sk}"),
    ("PUNCTUATION", r"\p{P}"),
    ("CONNECTOR", r"\p{Pc}"),
    ("FORMAT", r"\p{Cf}"),
    ("ID_START", r"\p{ID_Start}"),
    ("ID_CONTINUE", r"\p{ID_Continue}"),
    ("XID_START", r"\p{XID_Start}"),
    ("XID_CONTINUE", r"\p{XID_Continue}"),
    ("EMOJI", r"\p{Emoji}"),
    ("EMOJI_PRESENTATION", r"\p{Emoji_Presentation}"),
];

const CHARS: usize = char::MAX as usize + 1;
/// How many characters a leaf of the table covers, and how many leaves a
/// branch does. These make the table smallest.
const LEAF: usize = 16;
const BRANCH: usize = 32;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");

    // The classes that each character is in, as bits.
    let mut bits = vec![0u32; CHARS];
    let mut code = String::new();
    for (i, (name, pattern)) in CLASSES.iter().enumerate() {
        let hir = regex_syntax::parse(pattern).expect("a valid pattern");
        let HirKind::Class(Class::Unicode(class)) = hir.kind() else {
            panic!("{pattern} isn't a class of characters");
        };
        for r in class.ranges() {
            for b in &mut bits[r.start() as usize..=r.end() as usize] {
                *b |= 1 << i;
            }
        }
        writeln!(code, "pub const {name}: Class = Class(1 << {i});").expect("writing a string");
    }

    // Few combinations of classes occur, so a leaf holds a byte for each
    // character, which is an index into `SETS`. Many leaves and branches
    // are the same, and those are there once.
    let (chars, sets) = number(bits.iter().copied());
    let (branches, leaves) = number(chars.chunks(LEAF));
    let (top, branches) = number(branches.chunks(BRANCH));
    let chars: Vec<usize> = leaves.concat();
    let branches: Vec<usize> = branches.concat();
    writeln!(code, "const LEAF: usize = {LEAF};").expect("writing a string");
    writeln!(code, "const BRANCH: usize = {BRANCH};").expect("writing a string");
    // Nearly every character that lexers look up is ASCII.
    array(&mut code, "ASCII", "u32", &bits[..128]);
    array(&mut code, "TOP", "u8", &top);
    array(&mut code, "BRANCHES", "u16", &branches);
    array(&mut code, "LEAVES", "u8", &chars);
    array(&mut code, "SETS", "u32", &sets);

    let out = std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR");
    std::fs::write(Path::new(&out).join("unicode.rs"), code).expect("writing the table");
}

/// Number the different items in the order they first come up. Returns
/// the number of each item, and the different items.
fn number<T: Ord + Copy>(items: impl Iterator<Item = T>) -> (Vec<usize>, Vec<T>) {
    let mut numbers = BTreeMap::new();
    let mut different = Vec::new();
    let each = items
        .map(|item| {
            *numbers.entry(item).or_insert_with(|| {
                different.push(item);
                different.len() - 1
            })
        })
        .collect();
    (each, different)
}

fn array(code: &mut String, name: &str, ty: &str, items: &[impl Debug]) {
    let len = items.len();
    writeln!(code, "static {name}: [{ty}; {len}] = {items:?};").expect("writing a string");
}
