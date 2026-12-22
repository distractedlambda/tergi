//! Lining up a hunk's lines again when only their spaces changed.
//!
//! A line diff matches lines only when they're the same byte for byte. When
//! code is indented further, as when it's wrapped in a block, the indented
//! lines don't match their old selves, but a blank line or a lone `}` among
//! them still matches some other copy of itself. That splits the change into
//! runs that don't line up, and an indented line ends up in another run than
//! the line it came from, so it can't be shown next to it.
//!
//! `realign` diffs the changed part of a hunk once more, with lines compared
//! without their spaces, the way `git diff -w` does. Two lines that match
//! that way but differ in their spaces become a removed and an added line
//! next to each other. The hunk takes the new lines only when some line
//! that only changed its spaces is now next to its old self, and no more
//! lines are changed than in git's, so it never shows more as changed than
//! git did.

use imara_diff::{Algorithm, Diff, InternedInput};

use super::diff::{DiffLine, Hunk, LineKind};

/// A line without its spaces, so that lines that differ only in them are
/// equal. The words are kept apart, so `a b` and `ab` still differ.
fn key(line: &DiffLine) -> Vec<u8> {
    let mut out = Vec::new();
    for w in line.bytes().split(u8::is_ascii_whitespace) {
        if w.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(b' ');
        }
        out.extend_from_slice(w);
    }
    out
}

/// Whether two lines are the same, as git's diff compares them.
fn same(a: &DiffLine, b: &DiffLine) -> bool {
    a.bytes() == b.bytes() && a.no_eol == b.no_eol
}

/// Lines up the changed lines of `hunk` without regard to their spaces, when
/// that puts a line that only changed its spaces next to its old self and
/// shows no more lines as changed. Its first and last changed lines, and the
/// context outside them, stay where they are.
pub fn realign(hunk: &mut Hunk) {
    let lines = &hunk.lines;
    let Some(first) = lines.iter().position(|l| l.kind != LineKind::Context) else {
        return;
    };
    let Some(last) = lines.iter().rposition(|l| l.kind != LineKind::Context) else {
        return;
    };
    let middle = &lines[first..=last];
    let old: Vec<&DiffLine> = (middle.iter())
        .filter(|l| l.kind != LineKind::Add)
        .collect();
    let new: Vec<&DiffLine> = (middle.iter())
        .filter(|l| l.kind != LineKind::Del)
        .collect();

    // Most hunks have no line that only changed its spaces, and nothing to
    // gain.
    let removed: std::collections::HashSet<Vec<u8>> = (middle.iter())
        .filter(|l| l.kind == LineKind::Del)
        .map(key)
        .collect();
    if !(middle.iter())
        .filter(|l| l.kind == LineKind::Add)
        .any(|l| removed.contains(&key(l)))
    {
        return;
    }

    let old_keys: Vec<Vec<u8>> = old.iter().map(|l| key(l)).collect();
    let new_keys: Vec<Vec<u8>> = new.iter().map(|l| key(l)).collect();
    let mut input: InternedInput<&[u8]> = InternedInput::default();
    input.update_before(old_keys.iter().map(Vec::as_slice));
    input.update_after(new_keys.iter().map(Vec::as_slice));
    let mut diff = Diff::compute(Algorithm::Histogram, &input);
    diff.postprocess_lines(&input);

    let del = |l: &DiffLine| DiffLine {
        kind: LineKind::Del,
        new_no: None,
        ..l.clone()
    };
    let add = |l: &DiffLine| DiffLine {
        kind: LineKind::Add,
        old_no: None,
        ..l.clone()
    };
    let mut out: Vec<DiffLine> = Vec::with_capacity(middle.len());
    let mut paired = false;
    // The lines from `o` and `n` on match, up to `o_end`. Those that differ
    // in their spaces are a run of removed lines and the added ones after.
    let matched = |out: &mut Vec<DiffLine>, paired: &mut bool, o: usize, n: usize, o_end: usize| {
        let mut k = 0;
        while o + k < o_end {
            if same(old[o + k], new[n + k]) {
                out.push(DiffLine {
                    kind: LineKind::Context,
                    new_no: new[n + k].new_no,
                    ..old[o + k].clone()
                });
                k += 1;
                continue;
            }
            let start = k;
            while o + k < o_end && !same(old[o + k], new[n + k]) {
                k += 1;
            }
            out.extend((start..k).map(|i| del(old[o + i])));
            out.extend((start..k).map(|i| add(new[n + i])));
            // A line that only lost or gained the newline at the end of
            // the file isn't one whose spaces changed.
            *paired |= (start..k).any(|i| old[o + i].bytes() != new[n + i].bytes());
        }
    };
    let (mut o, mut n) = (0, 0);
    for h in diff.hunks() {
        matched(&mut out, &mut paired, o, n, h.before.start as usize);
        out.extend(h.before.clone().map(|i| del(old[i as usize])));
        out.extend(h.after.clone().map(|i| add(new[i as usize])));
        (o, n) = (h.before.end as usize, h.after.end as usize);
    }
    matched(&mut out, &mut paired, o, n, old.len());

    // The edges stay changed lines, so the context around them is git's.
    let changed = |ls: &[DiffLine]| ls.iter().filter(|l| l.kind != LineKind::Context).count();
    let edges = |ls: &[DiffLine]| {
        ls.first().is_some_and(|l| l.kind != LineKind::Context)
            && ls.last().is_some_and(|l| l.kind != LineKind::Context)
    };
    if paired && edges(&out) && changed(&out) <= changed(middle) {
        hunk.lines.splice(first..=last, out);
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::terdiff::diff as imara;

    fn diff_texts(old: &[u8], new: &[u8], context: u32) -> Vec<Hunk> {
        let mut hunks = imara::diff_texts(old, new, context);
        hunks.iter_mut().for_each(realign);
        hunks
    }

    /// The hunks of a diff, one line each, as `git diff` prints them.
    fn render(hunks: &[Hunk]) -> String {
        let mut s = String::new();
        for h in hunks {
            s += &h.header();
            s += "\n";
            for l in &h.lines {
                let c = match l.kind {
                    LineKind::Context => ' ',
                    LineKind::Add => '+',
                    LineKind::Del => '-',
                };
                s += format!("{c}{}", l.text).trim_end();
                s += "\n";
            }
        }
        s
    }

    #[test]
    fn indented_lines_go_with_their_old_selves() {
        let old = "\
  let x = get()
  guard x

  lock.wait()
  defer lock.post()

  let x = get()
  guard x

  set(x)
  x
";
        let new = "\
  let x = get()
  guard x

  critical_section(lock) <| fun():
    let x = get()
    guard x

    set(x)
    x
";
        insta::assert_snapshot!(render(&diff_texts(old.as_bytes(), new.as_bytes(), 1)), @r"
        @@ -3,9 +3,7 @@

        -  lock.wait()
        -  defer lock.post()
        -
        +  critical_section(lock) <| fun():
        -  let x = get()
        -  guard x
        +    let x = get()
        +    guard x

        -  set(x)
        -  x
        +    set(x)
        +    x
        ");
    }

    #[test]
    fn keeps_lines_that_are_the_same() {
        // Matching `x` with `  x` would leave the old `  x` removed.
        let hunks = diff_texts(b"x\n  x\n", b"  x\n", 3);
        insta::assert_snapshot!(render(&hunks), @r"
        @@ -1,2 +1 @@
        -x
           x
        ");
    }

    #[test]
    fn line_numbers_follow_the_lines() {
        let hunks = diff_texts(b"a\n\nb\nc\n", b"x\n  b\n\n  c\n", 0);
        for h in &hunks {
            let (mut o, mut n) = (h.old_start, h.new_start);
            for l in &h.lines {
                if l.kind != LineKind::Add {
                    assert_eq!(l.old_no, Some(o), "{}", render(&hunks));
                    o += 1;
                }
                if l.kind != LineKind::Del {
                    assert_eq!(l.new_no, Some(n), "{}", render(&hunks));
                    n += 1;
                }
                assert_eq!(l.old_no.is_some(), l.kind != LineKind::Add);
                assert_eq!(l.new_no.is_some(), l.kind != LineKind::Del);
            }
        }
    }

    fn text() -> impl Strategy<Value = String> {
        let line = prop::sample::select(vec!["", "a", "  a", "b", "  b", "\tb", "}", "  }"]);
        prop::collection::vec(line, 0..12)
            .prop_map(|ls| ls.iter().map(|l| format!("{l}\n")).collect::<String>())
    }

    proptest! {
        /// Realigning keeps both sides of each hunk, the numbers of its
        /// lines, and the context at its edges, and never changes more
        /// lines.
        #[test]
        fn keeps_both_sides(old in text(), new in text()) {
            for h in imara::diff_texts(old.as_bytes(), new.as_bytes(), 2) {
                let mut r = h.clone();
                realign(&mut r);
                let side = |h: &Hunk, skip| -> Vec<(String, Option<u32>, Option<u32>)> {
                    h.lines.iter().filter(|l| l.kind != skip).map(|l| {
                        let (o, n) = match skip {
                            LineKind::Add => (l.old_no, None),
                            _ => (None, l.new_no),
                        };
                        (l.text.clone(), o, n)
                    }).collect()
                };
                prop_assert_eq!(side(&r, LineKind::Add), side(&h, LineKind::Add));
                prop_assert_eq!(side(&r, LineKind::Del), side(&h, LineKind::Del));
                let changed = |h: &Hunk| h.changed_lines().count();
                prop_assert!(changed(&r) <= changed(&h));
                let edge = |h: &Hunk| {
                    let ls = &h.lines;
                    let a = ls.iter().take_while(|l| l.kind == LineKind::Context).count();
                    let b = ls.iter().rev().take_while(|l| l.kind == LineKind::Context).count();
                    (a, b)
                };
                prop_assert_eq!(edge(&r), edge(&h));
                for l in &r.lines {
                    prop_assert_eq!(l.old_no.is_some(), l.kind != LineKind::Add);
                    prop_assert_eq!(l.new_no.is_some(), l.kind != LineKind::Del);
                }
            }
        }
    }
}
