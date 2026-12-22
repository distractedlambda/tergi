//! Diffing two files that git doesn't hold, with imara-diff. Everything
//! else gets its diffs from git, but terdiff compares files outside any
//! repository, where git has no attributes or filters to apply.

use std::sync::Arc;

use imara_diff::{Algorithm, Diff, InternedInput};

use crate::git::diff::{DiffLine, FileDiff, FileTexts, Hunk, LineKind, is_binary};

/// Diff the contents of the two sides of `f` into its hunks, and give
/// back their texts for highlighting. A side is `None` when `f` doesn't
/// have it, because it was added or deleted. When either side looks
/// binary, `f` is marked binary instead, and when its diff has more than
/// `line_limit` lines, too large.
pub fn diff_contents(
    f: &mut FileDiff,
    old: Option<&[u8]>,
    new: Option<&[u8]>,
    context: u32,
    line_limit: usize,
) -> FileTexts {
    if old.is_some_and(is_binary) || new.is_some_and(is_binary) {
        f.binary = true;
        return FileTexts::default();
    }
    // Diff the bytes rather than the text, so that lines that aren't
    // UTF-8 keep their bytes, which a patch of them needs.
    f.hunks = diff_texts(old.unwrap_or_default(), new.unwrap_or_default(), context);
    f.hunks.iter_mut().for_each(crate::git::align::realign);
    if f.line_count() > line_limit {
        f.too_large = true;
        f.hunks.clear();
    }
    let text = |d: Option<&[u8]>| d.map(|d| Arc::from(String::from_utf8_lossy(d)));
    FileTexts {
        old: text(old),
        new: text(new),
    }
}

/// Compute unified-diff hunks between two texts. They are bytes because a
/// file needn't be UTF-8, and reverting its lines needs the bytes.
pub fn diff_texts(old: &[u8], new: &[u8], context: u32) -> Vec<Hunk> {
    let old_lines: Vec<&[u8]> = old.split_inclusive(|&b| b == b'\n').collect();
    let new_lines: Vec<&[u8]> = new.split_inclusive(|&b| b == b'\n').collect();
    let mut input: InternedInput<&[u8]> = InternedInput::default();
    input.update_before(old_lines.iter().copied());
    input.update_after(new_lines.iter().copied());
    let mut diff = Diff::compute(Algorithm::Histogram, &input);
    diff.postprocess_lines(&input);

    let changes: Vec<imara_diff::Hunk> = diff.hunks().collect();
    let ctx = context as usize;
    let mut hunks = Vec::new();
    let mut i = 0;
    while i < changes.len() {
        // Group changes whose gaps are small enough to share context.
        let mut j = i;
        while j + 1 < changes.len()
            && (changes[j + 1].before.start - changes[j].before.end) as usize <= 2 * ctx
        {
            j += 1;
        }
        let first = &changes[i];
        let last = &changes[j];
        let old_begin = (first.before.start as usize).saturating_sub(ctx);
        let new_begin = (first.after.start as usize).saturating_sub(ctx);
        let old_end = (last.before.end as usize + ctx).min(old_lines.len());

        let mut lines = Vec::new();
        let mut o = old_begin;
        let mut n = new_begin;
        let push = |lines: &mut Vec<DiffLine>,
                    kind,
                    text: &[u8],
                    o: Option<usize>,
                    n: Option<usize>,
                    last: bool| {
            let mut line = DiffLine::new(
                kind,
                text.strip_suffix(b"\n").unwrap_or(text),
                o.map(|x| x as u32 + 1),
                n.map(|x| x as u32 + 1),
            );
            line.no_eol = last && !text.ends_with(b"\n");
            lines.push(line);
        };
        for c in &changes[i..=j] {
            while o < c.before.start as usize {
                push(
                    &mut lines,
                    LineKind::Context,
                    old_lines[o],
                    Some(o),
                    Some(n),
                    o + 1 == old_lines.len(),
                );
                o += 1;
                n += 1;
            }
            for k in c.before.clone() {
                let k = k as usize;
                push(
                    &mut lines,
                    LineKind::Del,
                    old_lines[k],
                    Some(k),
                    None,
                    k + 1 == old_lines.len(),
                );
            }
            for k in c.after.clone() {
                let k = k as usize;
                push(
                    &mut lines,
                    LineKind::Add,
                    new_lines[k],
                    None,
                    Some(k),
                    k + 1 == new_lines.len(),
                );
            }
            o = c.before.end as usize;
            n = c.after.end as usize;
        }
        while o < old_end {
            push(
                &mut lines,
                LineKind::Context,
                old_lines[o],
                Some(o),
                Some(n),
                o + 1 == old_lines.len(),
            );
            o += 1;
            n += 1;
        }
        let old_len = (o - old_begin) as u32;
        let new_len = (n - new_begin) as u32;
        hunks.push(Hunk {
            old_start: if old_len == 0 {
                old_begin as u32
            } else {
                old_begin as u32 + 1
            },
            old_len,
            new_start: if new_len == 0 {
                new_begin as u32
            } else {
                new_begin as u32 + 1
            },
            new_len,
            section: String::new(),
            lines,
        });
        i = j + 1;
    }
    hunks
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::git::diff::parse_unified;

    fn render(hunks: &[Hunk]) -> String {
        let mut s = String::new();
        for h in hunks {
            s.push_str(&h.header());
            s.push('\n');
            for l in &h.lines {
                s.push(match l.kind {
                    LineKind::Add => '+',
                    LineKind::Del => '-',
                    LineKind::Context => ' ',
                });
                s.push_str(&l.text);
                s.push('\n');
                if l.no_eol {
                    s.push_str("\\ No newline at end of file\n");
                }
            }
        }
        s
    }

    #[test]
    fn matches_git_style() {
        let old = "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n";
        let new = "1\n2\nthree\n4\n5\n6\n7\n8\n9\n10\neleven";
        insta::assert_snapshot!(render(&diff_texts(old.as_bytes(), new.as_bytes(), 3)), @r"
        @@ -1,6 +1,6 @@
         1
         2
        -3
        +three
         4
         5
         6
        @@ -8,3 +8,4 @@
         8
         9
         10
        +eleven
        \ No newline at end of file
        ");
    }

    /// Some lines look like diff syntax, to check that the parser goes by
    /// the hunk headers and not by what lines look like.
    fn text() -> impl Strategy<Value = String> {
        let line = prop::sample::select(vec![
            "a",
            "b",
            "c",
            "",
            " ",
            "x\r",
            "+a",
            "-a",
            "\\ b",
            "@@ -1 +1 @@",
            "diff --git a/f b/f",
            "--- a/f",
        ]);
        (prop::collection::vec(line, 0..30), any::<bool>()).prop_map(|(lines, eol)| {
            let mut s = lines.join("\n");
            if eol && !lines.is_empty() {
                s.push('\n');
            }
            s
        })
    }

    /// Apply hunks to the old text.
    fn apply(old: &str, hunks: &[Hunk]) -> String {
        let old: Vec<&str> = old.split_inclusive('\n').collect();
        let mut out = String::new();
        let mut pos = 0;
        for h in hunks {
            let first = if h.old_len == 0 {
                h.old_start
            } else {
                h.old_start - 1
            } as usize;
            assert!(first >= pos, "hunks overlap or are out of order");
            out.extend(old[pos..first].iter().copied());
            pos = first;
            for l in &h.lines {
                if l.kind != LineKind::Add {
                    assert_eq!(old[pos].strip_suffix('\n').unwrap_or(old[pos]), l.text);
                    pos += 1;
                }
                if l.kind != LineKind::Del {
                    out.push_str(&l.text);
                    if !l.no_eol {
                        out.push('\n');
                    }
                }
            }
        }
        out.extend(old[pos..].iter().copied());
        out
    }

    proptest! {
        #[test]
        fn hunks_turn_old_into_new(old in text(), new in text(), context in 0u32..5) {
            let hunks = diff_texts(old.as_bytes(), new.as_bytes(), context);
            prop_assert_eq!(hunks.is_empty(), old == new);
            prop_assert_eq!(apply(&old, &hunks), new);

            let ctx = context as usize;
            for h in &hunks {
                let count = |k: LineKind| h.lines.iter().filter(|l| l.kind == k).count() as u32;
                prop_assert_eq!(h.old_len, count(LineKind::Context) + count(LineKind::Del));
                prop_assert_eq!(h.new_len, count(LineKind::Context) + count(LineKind::Add));
                // Line numbers count up from the header, on each side.
                let (mut o, mut n) = (h.old_start.max(1), h.new_start.max(1));
                for l in &h.lines {
                    let want_old = (l.kind != LineKind::Add).then_some(o);
                    let want_new = (l.kind != LineKind::Del).then_some(n);
                    prop_assert_eq!((l.old_no, l.new_no), (want_old, want_new));
                    o += u32::from(want_old.is_some());
                    n += u32::from(want_new.is_some());
                }
                // Runs of context are at most `context` long at the ends of
                // a hunk, and at most twice that between changes.
                let runs: Vec<usize> = h
                    .lines
                    .split(|l| l.kind != LineKind::Context)
                    .map(<[DiffLine]>::len)
                    .collect();
                prop_assert!(runs[0] <= ctx && runs[runs.len() - 1] <= ctx, "{:?}", runs);
                prop_assert!(runs.iter().all(|&r| r <= 2 * ctx), "{:?}", runs);
                prop_assert!(h.lines.iter().any(|l| l.kind != LineKind::Context));
            }
            // Hunks that would touch are merged into one.
            let first = |h: &Hunk| if h.old_len == 0 { h.old_start } else { h.old_start - 1 };
            for w in hunks.windows(2) {
                prop_assert!(first(&w[1]) > first(&w[0]) + w[0].old_len, "hunks touch");
            }

            // Printed as a unified diff, the parser reads the same hunks back.
            let text = format!("diff --git a/f b/f\n--- a/f\n+++ b/f\n{}", render(&hunks));
            let parsed = parse_unified(&text, usize::MAX);
            // The parser realigns them, as `diff_contents` does.
            let mut realigned = hunks.clone();
            realigned.iter_mut().for_each(crate::git::align::realign);
            if hunks.is_empty() {
                prop_assert!(parsed[0].hunks.is_empty());
            } else {
                prop_assert_eq!(&parsed[0].hunks, &realigned);
            }
        }
    }

    #[test]
    fn new_and_empty() {
        insta::assert_snapshot!(render(&diff_texts(b"", b"a\nb\n", 3)), @r"
        @@ -0,0 +1,2 @@
        +a
        +b
        ");
        insta::assert_snapshot!(render(&diff_texts(b"a\n", b"", 3)), @r"
        @@ -1 +0,0 @@
        -a
        ");
    }
}
