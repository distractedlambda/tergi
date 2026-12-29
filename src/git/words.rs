//! Word-level highlighting inside changed lines.
//!
//! Each run of removed lines and the run of added lines after it are
//! diffed as a whole, word by word, without the spaces and the ends of
//! lines. So a word that moved to the next line when a paragraph was
//! rewrapped, or a line that was added among the changed ones, doesn't
//! throw the marks off. The words that differ, and the spaces around them
//! that do, get a stronger background in the diff view, and the words that a removed and an added line share
//! decide which lines the side-by-side view puts next to each other.
//! When a pair changed little enough, the unified view shows it as one
//! line, with the removed and added words in it (`Piece`).

use std::ops::Range;

use imara_diff::{Algorithm, Diff, InternedInput, Token};

use super::diff::{DiffLine, Hunk, LineKind};

/// Byte ranges within a line.
pub type Ranges = Vec<(usize, usize)>;

/// The word marks of one hunk's lines, and which removed line goes with
/// which added line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Marks {
    marks: Vec<Ranges>,
    partner: Vec<Option<usize>>,
    /// By the removed line of each pair that the unified view shows as
    /// one line.
    inline: Vec<Option<Vec<Piece>>>,
}

/// A piece of the one line that shows a removed line and the added line it
/// was changed into, when words were only removed from it or only added
/// to it. So each piece is unchanged or, depending on the pair, removed or
/// added. A removed piece is a byte range of the removed line, and an
/// added or unchanged one is a range of the added line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Piece {
    pub kind: LineKind,
    pub start: usize,
    pub end: usize,
}

impl Marks {
    /// The byte ranges to emphasize in line `line` of the hunk.
    pub fn marks(&self, line: usize) -> &[(usize, usize)] {
        self.marks.get(line).map_or(&[], Vec::as_slice)
    }

    /// The line that line `line` of the hunk was changed from or into, if
    /// they're alike enough to show next to each other.
    pub fn partner(&self, line: usize) -> Option<usize> {
        self.partner.get(line).copied().flatten()
    }

    /// The pieces of the one line that the unified view shows for the
    /// removed line `line` and its partner, if it shows them that way.
    pub fn inline(&self, line: usize) -> Option<&[Piece]> {
        self.inline.get(line)?.as_deref()
    }
}

/// The text of the line that `pieces` make of `old` and `new`.
pub fn inline_text(old: &str, new: &str, pieces: &[Piece]) -> String {
    let mut out = String::new();
    for p in pieces {
        let side = if p.kind == LineKind::Del { old } else { new };
        out += side.get(p.start..p.end).unwrap_or("");
    }
    out
}

/// Lines longer than this aren't split into words.
const LONG_LINE: usize = 2000;
/// Runs of changed lines with more bytes than this get no marks.
const LONG_RUN: usize = 100_000;

/// The word marks of `hunk`'s changed lines, and their pairs.
pub fn hunk_marks(hunk: &Hunk) -> Marks {
    let lines = &hunk.lines;
    let mut m = Marks {
        marks: vec![Vec::new(); lines.len()],
        partner: vec![None; lines.len()],
        inline: vec![None; lines.len()],
    };
    let mut i = 0;
    while i < lines.len() {
        if lines[i].kind != LineKind::Del {
            i += 1;
            continue;
        }
        let del_start = i;
        while i < lines.len() && lines[i].kind == LineKind::Del {
            i += 1;
        }
        let add_start = i;
        while i < lines.len() && lines[i].kind == LineKind::Add {
            i += 1;
        }
        if add_start < i {
            run_marks(&mut m, lines, del_start..add_start, add_start..i);
        }
    }
    m
}

/// A word in a run of changed lines.
#[derive(Debug, Clone, Copy)]
struct Word {
    /// The line's index in the hunk.
    line: usize,
    start: usize,
    end: usize,
    /// How many of its bytes aren't whitespace.
    solid: usize,
}

fn solid(s: &str) -> usize {
    s.chars()
        .filter(|c| !c.is_whitespace())
        .map(char::len_utf8)
        .sum()
}

/// The words of the lines in `range` other than whitespace, with their
/// texts.
fn words(lines: &[DiffLine], range: Range<usize>) -> (Vec<&str>, Vec<Word>) {
    let mut texts = Vec::new();
    let mut words = Vec::new();
    for k in range {
        let text = lines[k].text.as_str();
        let mut pos = 0;
        let toks = if text.len() > LONG_LINE {
            vec![text]
        } else {
            tokens(text)
        };
        for t in toks {
            let w = Word {
                line: k,
                start: pos,
                end: pos + t.len(),
                solid: solid(t),
            };
            pos += t.len();
            if w.solid > 0 {
                texts.push(t);
                words.push(w);
            }
        }
    }
    (texts, words)
}

/// Which of the words `old` and `new` were removed and added.
fn diff_words(
    old: &[&str],
    new: &[&str],
    old_words: &[Word],
    new_words: &[Word],
) -> (Vec<bool>, Vec<bool>) {
    let mut input: InternedInput<&str> = InternedInput::default();
    input.update_before(old.iter().copied());
    input.update_after(new.iter().copied());
    let mut diff = Diff::compute(Algorithm::Histogram, &input);
    // A word that was added or removed next to a copy of itself can be
    // either copy. Prefer the one that puts the edges of the change at the
    // ends of lines, and otherwise the later one.
    let before = input.before.as_ptr();
    let heuristic = |tokens: &[Token], hunk: Range<u32>, earliest_end: u32| {
        let words = if std::ptr::eq(tokens.as_ptr(), before) {
            old_words
        } else {
            new_words
        };
        let len = hunk.len() as u32;
        let at_break = |i: u32| {
            let i = i as usize;
            i == 0 || i == words.len() || words[i - 1].line != words[i].line
        };
        let mut best = (0, hunk.end);
        for end in (earliest_end..=hunk.end).rev() {
            let score = at_break(end - len) as u32 + at_break(end) as u32;
            if score > best.0 {
                best = (score, end);
            }
        }
        best.1
    };
    diff.postprocess_with_heuristic(&input, heuristic);
    (
        (0..old.len() as u32).map(|i| diff.is_removed(i)).collect(),
        (0..new.len() as u32).map(|i| diff.is_added(i)).collect(),
    )
}

/// The changes in a diff, as the ranges of words removed and added, in
/// order. Between two of them, the same number of words is unchanged on
/// either side.
fn changes(removed: &[bool], added: &[bool]) -> Vec<(Range<usize>, Range<usize>)> {
    let mut out = Vec::new();
    let (mut i, mut j) = (0, 0);
    loop {
        let (si, sj) = (i, j);
        while i < removed.len() && removed[i] {
            i += 1;
        }
        while j < added.len() && added[j] {
            j += 1;
        }
        if (si, sj) != (i, j) {
            out.push((si..i, sj..j));
        }
        if i == removed.len() || j == added.len() {
            break;
        }
        i += 1;
        j += 1;
    }
    out
}

fn solid_in(words: &[Word], r: Range<usize>) -> usize {
    words[r].iter().map(|w| w.solid).sum()
}

/// Counts the words between two changes as changed too, when they're at
/// most half as long as the changes on either side, and the two changes
/// are on one line on at least one side. Otherwise a rewritten phrase that
/// happens to have a space or a `the` in the same place is marked in
/// pieces. This is like the semantic cleanup of Neil Fraser's
/// diff-match-patch, which works on characters and absorbs more.
///
/// A gap isn't absorbed when that would leave more brackets without
/// their partners in the changed words. So `alignof(α)` changed into
/// `α.byte_align` is one change, but in `[a, b] = f(x)` changed into
/// `[a, b :~ T]:`, the `]` after the new `:~ T` stays unchanged.
fn absorb(
    (old, old_texts): (&[Word], &[&str]),
    (new, new_texts): (&[Word], &[&str]),
    removed: &mut [bool],
    added: &mut [bool],
) {
    // Each round absorbs at least one gap, and the first few absorb nearly
    // all of them.
    for _ in 0..16 {
        let ch = changes(removed, added);
        let size = |c: &(Range<usize>, Range<usize>)| {
            solid_in(old, c.0.clone()).max(solid_in(new, c.1.clone()))
        };
        let mut any = false;
        for w in ch.windows(2) {
            let (a, b) = (&w[0], &w[1]);
            let gap = a.0.end..b.0.start;
            if !one_line(old, &a.0, &b.0) && !one_line(new, &a.1, &b.1) {
                continue;
            }
            let len = solid_in(old, gap.clone());
            let apart = unmatched(&old_texts[a.0.clone()])
                + unmatched(&old_texts[b.0.clone()])
                + unmatched(&new_texts[a.1.clone()])
                + unmatched(&new_texts[b.1.clone()]);
            let joined = unmatched(&old_texts[a.0.start..b.0.end])
                + unmatched(&new_texts[a.1.start..b.1.end]);
            if len * 2 <= size(a) && len * 2 <= size(b) && joined <= apart {
                removed[gap].fill(true);
                added[a.1.end..b.1.start].fill(true);
                any = true;
            }
        }
        if !any {
            break;
        }
    }
}

/// How many brackets in `words` have no partner among them.
fn unmatched(words: &[&str]) -> usize {
    let mut open = Vec::new();
    let mut stray = 0;
    for &w in words {
        let partner = match w {
            "(" | "[" | "{" => {
                open.push(w);
                continue;
            }
            ")" => "(",
            "]" => "[",
            "}" => "{",
            _ => continue,
        };
        if open.last() == Some(&partner) {
            open.pop();
        } else {
            stray += 1;
        }
    }
    open.len() + stray
}

/// Whether the words from the last of `a` to the first of `b` are all on
/// one line.
fn one_line(words: &[Word], a: &Range<usize>, b: &Range<usize>) -> bool {
    let from = if a.is_empty() { a.end } else { a.end - 1 };
    let to = if b.is_empty() { b.start } else { b.start + 1 };
    match words.get(from..to.min(words.len())) {
        Some([first, rest @ ..]) => rest.iter().all(|w| w.line == first.line),
        _ => true,
    }
}

/// Picks the pairs of lines to show next to each other. Each edge is a
/// removed and an added line and how many bytes of unchanged words they
/// share. The edges come in the order of the diff, so neither line goes
/// down from one edge to the next. Of the pairs that are alike enough,
/// this picks the ones that share the most in total without crossing.
fn pick_pairs(edges: &[(usize, usize, usize)]) -> Vec<(usize, usize, usize)> {
    let mut best: Vec<(usize, Option<usize>)> = Vec::with_capacity(edges.len());
    // The best total of the edges up to each one, and where it ends.
    let mut upto: Vec<(usize, Option<usize>)> = Vec::with_capacity(edges.len());
    for (k, &(i, j, w)) in edges.iter().enumerate() {
        // The edges just before this one that share a line with it.
        let mut m = k;
        while m > 0 && (edges[m - 1].0 == i || edges[m - 1].1 == j) {
            m -= 1;
        }
        let before = m.checked_sub(1).map_or((0, None), |m| upto[m]);
        best.push((before.0 + w, before.1));
        let prev = k.checked_sub(1).map_or((0, None), |k| upto[k]);
        upto.push(if before.0 + w > prev.0 {
            (before.0 + w, Some(k))
        } else {
            prev
        });
    }
    let mut out = Vec::new();
    let mut at = upto.last().and_then(|u| u.1);
    while let Some(k) = at {
        out.push(edges[k]);
        at = best[k].1;
    }
    out.reverse();
    out
}

/// Matches the words of the removed lines `dels` with those of the added
/// lines `adds`, in order. That leaves out spaces and the ends of lines,
/// so that a word that moved to the next line still matches.
fn match_words(lines: &[DiffLine], dels: Range<usize>, adds: Range<usize>) -> Vec<(Word, Word)> {
    let (old_texts, old) = words(lines, dels);
    let (new_texts, new) = words(lines, adds);
    let (mut removed, mut added) = diff_words(&old_texts, &new_texts, &old, &new);
    absorb(
        (&old, &old_texts),
        (&new, &new_texts),
        &mut removed,
        &mut added,
    );
    let unchanged = |words: Vec<Word>, changed: Vec<bool>| {
        (words.into_iter().zip(changed))
            .filter(|(_, changed)| !changed)
            .map(|(w, _)| w)
    };
    unchanged(old, removed).zip(unchanged(new, added)).collect()
}

/// Where the matches of line `line` are among `matched`, whose lines
/// `line_of` gives.
fn matches_of(
    matched: &[(Word, Word)],
    line: usize,
    line_of: impl Fn(&(Word, Word)) -> usize,
) -> Range<usize> {
    matched.partition_point(|m| line_of(m) < line)..matched.partition_point(|m| line_of(m) <= line)
}

/// Marks what changed between the removed lines `dels` and the added lines
/// `adds`, and pairs those lines up.
fn run_marks(m: &mut Marks, lines: &[DiffLine], dels: Range<usize>, adds: Range<usize>) {
    let base = dels.start;
    let run = &lines[base..adds.end];
    if run.iter().map(|l| l.text.len()).sum::<usize>() > LONG_RUN {
        return;
    }
    // The bytes that aren't whitespace in each line, by the line's index in
    // the run.
    let line_solid: Vec<usize> = run.iter().map(|l| solid(&l.text)).collect();

    let matched = match_words(lines, dels.clone(), adds.clone());
    let mut edges: Vec<(usize, usize, usize)> = Vec::new();
    for (a, b) in &matched {
        match edges.last_mut() {
            Some(e) if (e.0, e.1) == (a.line, b.line) => e.2 += a.solid,
            _ => edges.push((a.line, b.line, a.solid)),
        }
    }
    // Lines are alike when the words they share make up at least 40% of
    // them. But a line that shares more with other lines than with this
    // one wasn't changed into it, as when a long line was split into
    // several, one of which is most of a short line.
    let mut shared = vec![0; run.len()];
    for &(a, b, w) in &edges {
        shared[a - base] += w;
        shared[b - base] += w;
    }
    edges.retain(|&(a, b, w)| {
        w * 2 * 10 >= (line_solid[a - base] + line_solid[b - base]) * 4
            && w * 2 >= shared[a - base]
            && w * 2 >= shared[b - base]
    });
    // How much each line shares with its partner.
    let mut with_partner = vec![0; run.len()];
    for (a, b, w) in pick_pairs(&edges) {
        m.partner[a] = Some(b);
        m.partner[b] = Some(a);
        with_partner[a - base] = w;
        with_partner[b - base] = w;
    }

    // A line without a partner is shown as removed or added all the way. So
    // a word that matches one there was removed or added too.
    let mut kept: Vec<bool> = (matched.iter())
        .map(|(a, b)| m.partner[a.line].is_some() && m.partner[b.line].is_some())
        .collect();
    // The matches of pairs that are diffed on their own.
    let mut alone: Vec<(Word, Word)> = Vec::new();
    for k in dels.clone() {
        let Some(p) = m.partner[k] else {
            continue;
        };
        let own = match_words(lines, k..k + 1, p..p + 1);
        let own_solid: usize = own.iter().map(|(a, _)| a.solid).sum();

        // When the diff of the whole run explains a pair better, and it
        // matched a good part of the pair's words with other lines, one
        // line would show those words as removed or added, though they
        // only moved to or from another line, as when a line was split in
        // two.
        let run_won = own_solid * 2 <= shared[k - base] + shared[p - base];
        let moved =
            |l: usize| (shared[l - base] - with_partner[l - base]) * 4 > with_partner[l - base];
        if !(run_won && (moved(k) || moved(p))) {
            m.inline[k] = inline(&lines[k], &lines[p]);
        }

        // The diff of the whole run can take a pair's words from other
        // lines. That's right when the text was rewrapped, but sometimes
        // the same words are in the pair too, and diffing the pair on its
        // own explains more. Then the words of other lines that matched
        // the pair's have to do without them.
        let of_old = matches_of(&matched, k, |m| m.0.line);
        let of_new = matches_of(&matched, p, |m| m.1.line);
        let theirs = || (of_old.clone()).chain(of_new.clone().filter(|i| !of_old.contains(i)));
        let run_solid: usize = theirs()
            .filter(|&i| kept[i])
            .map(|i| matched[i].0.solid)
            .sum();
        if own_solid > run_solid {
            for i in theirs() {
                kept[i] = false;
            }
            alone.extend(own);
        }
    }
    let mut same: Vec<(Word, Word)> = (matched.into_iter().zip(kept))
        .filter(|(_, kept)| *kept)
        .map(|(m, _)| m)
        .chain(alone)
        .collect();
    // This puts the new side in order too. A pair has matches in the diff
    // of the whole run, so no other match there crosses the pair.
    same.sort_unstable_by_key(|(a, _)| (a.line, a.start));

    let old = chars(lines, dels.filter(|&l| m.partner[l].is_some()));
    let new = chars(lines, adds.filter(|&l| m.partner[l].is_some()));
    let (mut old, mut new) = (&old[..], &new[..]);
    for (a, b) in &same {
        let (o, n);
        (o, old) = split_at_word(old, a);
        (n, new) = split_at_word(new, b);
        mark_between(m, o, n);
    }
    mark_between(m, old, new);
}

/// A character of a line, with the line's index in the hunk and its byte
/// offset there. Each line ends with a line feed.
type Char = (usize, usize, char);

fn chars(lines: &[DiffLine], which: impl Iterator<Item = usize>) -> Vec<Char> {
    which
        .flat_map(|l| {
            let text = lines[l].text.as_str();
            (text.char_indices())
                .chain([(text.len(), '\n')])
                .map(move |(at, c)| (l, at, c))
        })
        .collect()
}

/// The characters before and after `w`.
fn split_at_word<'a>(chars: &'a [Char], w: &Word) -> (&'a [Char], &'a [Char]) {
    let at = |byte: usize| chars.partition_point(|c| (c.0, c.1) < (w.line, byte));
    (&chars[..at(w.start)], &chars[at(w.end)..])
}

/// Marks what changed between two matches, where `old` was replaced with
/// `new`. When both have the end of the same pair of lines, what's before
/// it and what's after it are separate changes. Otherwise the indentation
/// of the next pair would count as changed because the end of this one
/// did.
fn mark_between(m: &mut Marks, mut old: &[Char], mut new: &[Char]) {
    while let Some((i, j)) = (old.iter().enumerate())
        .filter(|(_, c)| c.2 == '\n')
        .find_map(|(i, c)| {
            let p = m.partner[c.0]?;
            let j = new.partition_point(|n| n.0 <= p).checked_sub(1)?;
            (new[j].0 == p && new[j].2 == '\n').then_some((i, j))
        })
    {
        mark_change(&mut m.marks, &old[..i], &new[..j]);
        (old, new) = (&old[i + 1..], &new[j + 1..]);
    }
    mark_change(&mut m.marks, old, new);
}

/// Marks everything in `old` and `new` but the whitespace that both start
/// or end with. So the text left without marks is the same on both sides,
/// except for the ends of lines.
fn mark_change(marks: &mut [Ranges], old: &[Char], new: &[Char]) {
    let same = |(a, b): &(&Char, &Char)| a.2 == b.2 && a.2.is_whitespace();
    // The end comes first, so that when a line is indented further, the new
    // spaces are at its start, as in `inline`.
    let end = (old.iter().rev().zip(new.iter().rev()))
        .take_while(same)
        .count();
    let (old, new) = (&old[..old.len() - end], &new[..new.len() - end]);
    let start = old.iter().zip(new).take_while(same).count();
    for &(line, at, c) in old[start..].iter().chain(&new[start..]) {
        let next = at + c.len_utf8();
        match marks[line].last_mut() {
            _ if c == '\n' => {}
            Some(last) if last.1 == at => last.1 = next,
            _ => marks[line].push((at, next)),
        }
    }
}

/// The pieces of one line that shows how `old` was changed into `new`, if
/// words were only added to it or only removed from it, and little enough
/// of them changed. Unlike the marks, this diffs the spaces as words of
/// their own, and never matches a word with another line, since the line
/// has to show both texts exactly. A pair whose lines
/// end differently, with a carriage return or without a newline, isn't
/// shown this way, because the one line couldn't show that.
fn inline(old: &DiffLine, new: &DiffLine) -> Option<Vec<Piece>> {
    let (o, n) = (old.text.as_str(), new.text.as_str());
    if old.no_eol != new.no_eol
        || o.ends_with('\r') != n.ends_with('\r')
        || o.len().max(n.len()) > LONG_LINE
    {
        return None;
    }
    let cr = usize::from(o.ends_with('\r'));
    let (o, n) = (&o[..o.len() - cr], &n[..n.len() - cr]);
    // Each whitespace character is a word of its own, so that when a line
    // is indented further, only the new spaces are added.
    fn split(text: &str) -> (Vec<&str>, Vec<Word>) {
        let toks: Vec<&str> = (tokens(text).into_iter())
            .flat_map(|t| {
                let spaces = t.starts_with(char::is_whitespace);
                let n = if spaces { t.chars().count() } else { 1 };
                let mut rest = t;
                (0..n).map(move |k| {
                    let len = if k + 1 == n {
                        rest.len()
                    } else {
                        rest.chars().next().map_or(0, char::len_utf8)
                    };
                    let (w, r) = rest.split_at(len);
                    rest = r;
                    w
                })
            })
            .collect();
        let mut pos = 0;
        let words = toks
            .iter()
            .map(|t| {
                pos += t.len();
                Word {
                    line: 0,
                    start: pos - t.len(),
                    end: pos,
                    solid: solid(t),
                }
            })
            .collect();
        (toks, words)
    }
    let (old_texts, old_words) = split(o);
    let (new_texts, new_words) = split(n);
    let (mut removed, mut added) = diff_words(&old_texts, &new_texts, &old_words, &new_words);
    absorb(
        (&old_words, &old_texts),
        (&new_words, &new_texts),
        &mut removed,
        &mut added,
    );

    // A line can only show one kind of change clearly. When words were
    // both removed and added, the lines are shown apart, each with its
    // marks.
    if removed.contains(&true) && added.contains(&true) {
        return None;
    }
    // Most of the pair changed, or nothing did.
    let changed = |words: &[Word], ch: &[bool]| -> usize {
        words
            .iter()
            .zip(ch)
            .filter(|w| *w.1)
            .map(|w| w.0.solid)
            .sum()
    };
    let total = solid(o) + solid(n);
    let ch = changed(&old_words, &removed) + changed(&new_words, &added);
    if !removed.contains(&true) && !added.contains(&true) || ch * 10 > total * 6 {
        return None;
    }

    let mut out: Vec<Piece> = Vec::new();
    let mut push = |kind: LineKind, w: &Word| match out.last_mut() {
        Some(last) if last.kind == kind && last.end == w.start => last.end = w.end,
        _ => out.push(Piece {
            kind,
            start: w.start,
            end: w.end,
        }),
    };
    let (mut i, mut j) = (0, 0);
    while i < old_words.len() || j < new_words.len() {
        if i < old_words.len() && removed[i] {
            push(LineKind::Del, &old_words[i]);
            i += 1;
        } else if j < new_words.len() && added[j] {
            push(LineKind::Add, &new_words[j]);
            j += 1;
        } else {
            push(LineKind::Context, &new_words[j]);
            i += 1;
            j += 1;
        }
    }
    if cr == 1 {
        let end = n.len();
        push(
            LineKind::Context,
            &Word {
                line: 0,
                start: end,
                end: end + 1,
                solid: 0,
            },
        );
    }
    Some(out)
}

fn tokens(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let class = |c: char| {
            if c.is_alphanumeric() || c == '_' {
                0
            } else if c.is_whitespace() {
                1
            } else {
                2
            }
        };
        let k = class(c);
        if k == 2 {
            out.push(&s[i..i + c.len_utf8()]);
            start = i + c.len_utf8();
            continue;
        }
        while let Some(&(_, n)) = chars.peek() {
            if class(n) != k {
                break;
            }
            chars.next();
        }
        let end = chars.peek().map_or(s.len(), |&(j, _)| j);
        out.push(&s[start.max(i)..end]);
        start = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn tokenize() {
        assert_eq!(
            tokens("foo(bar, 12)"),
            ["foo", "(", "bar", ",", " ", "12", ")"]
        );
        assert_eq!(tokens("  a"), ["  ", "a"]);
    }

    fn hunk(old: &[&str], new: &[&str]) -> Hunk {
        let line = |kind, s: &&str| DiffLine::new(kind, s.as_bytes(), None, None);
        Hunk {
            old_start: 1,
            old_len: old.len() as u32,
            new_start: 1,
            new_len: new.len() as u32,
            section: String::new(),
            lines: (old.iter().map(|s| line(LineKind::Del, s)))
                .chain(new.iter().map(|s| line(LineKind::Add, s)))
                .collect(),
        }
    }

    /// Each line of the hunk with its marks in brackets.
    fn shown(old: &[&str], new: &[&str]) -> Vec<String> {
        let h = hunk(old, new);
        let m = hunk_marks(&h);
        (h.lines.iter().enumerate())
            .map(|(i, l)| {
                let mut s = String::new();
                let mut pos = 0;
                for &(a, b) in m.marks(i) {
                    s += &l.text[pos..a];
                    s += "[";
                    s += &l.text[a..b];
                    s += "]";
                    pos = b;
                }
                s + &l.text[pos..]
            })
            .collect()
    }

    fn partners(old: &[&str], new: &[&str]) -> Vec<Option<usize>> {
        let h = hunk(old, new);
        let m = hunk_marks(&h);
        (0..h.lines.len()).map(|i| m.partner(i)).collect()
    }

    #[test]
    fn marks_changed_word() {
        assert_eq!(
            shown(&["let x = foo(1);"], &["let x = bar(1);"]),
            ["let x = [foo](1);", "let x = [bar](1);"]
        );
    }

    #[test]
    fn no_marks_when_everything_changed() {
        assert_eq!(
            shown(&["completely different"], &["nothing alike here"]),
            ["completely different", "nothing alike here"]
        );
    }

    #[test]
    fn added_line_doesnt_shift_the_pairs() {
        let old = ["let x = foo(1);", "let y = 2;"];
        let new = ["// Explain x.", "let x = bar(1);", "let y = 3;"];
        assert_eq!(
            shown(&old, &new),
            [
                "let x = [foo](1);",
                "let y = [2];",
                "// Explain x.",
                "let x = [bar](1);",
                "let y = [3];"
            ]
        );
        assert_eq!(
            partners(&old, &new),
            [Some(3), Some(4), None, Some(0), Some(1)]
        );
    }

    #[test]
    fn words_that_match_a_whole_added_line_are_marked() {
        // `recur find_match(` is on an added line that has no partner, and
        // so is shown as added.
        let old = ["    recur find_match(overloads :~ [SpeclOverload, ...] = [],"];
        let new = [
            "    recur find_match(",
            "      overloads :~ [SpeclOverload, ...] = [],",
        ];
        assert_eq!(partners(&old, &new), [Some(2), None, Some(0)]);
        assert_eq!(
            shown(&old, &new),
            [
                "    [recur find_match(]overloads :~ [SpeclOverload, ...] = [],",
                "    recur find_match(",
                "    [  ]overloads :~ [SpeclOverload, ...] = [],",
            ]
        );
    }

    #[test]
    fn same_indentation_isnt_marked_after_a_changed_line_end() {
        assert_eq!(
            shown(
                &["  let other = overloads", "  guard !ovl.is_higher(other)"],
                &["  let other:", "  skip_when ovl.is_higher(other)"],
            ),
            [
                "  let other[ = overloads]",
                "  [guard !]ovl.is_higher(other)",
                "  let other[:]",
                "  [skip_when ]ovl.is_higher(other)",
            ]
        );
    }

    #[test]
    fn rewrapped_words_arent_marked() {
        let old = [
            "Treat managed undefined",
            "behavior just as any other kind, meaning",
            "that no guarantees are given.",
        ];
        let new = [
            "Treat managed undefined behavior",
            "just as any other kind, meaning that",
            "no promises are given.",
        ];
        assert_eq!(
            shown(&old, &new),
            [
                "Treat managed undefined",
                "behavior[ ]just as any other kind, meaning",
                "that[ ]no [guarantees] are given.",
                "Treat managed undefined[ ]behavior",
                "just as any other kind, meaning[ ]that",
                "no [promises] are given.",
            ]
        );
        assert_eq!(
            partners(&old, &new),
            [Some(3), Some(4), Some(5), Some(0), Some(1), Some(2)]
        );
    }

    #[test]
    fn rewritten_phrase_is_one_mark() {
        assert_eq!(
            shown(
                &["let total = old value + 1;"],
                &["let total = new thing + 1;"]
            ),
            [
                "let total = [old value] + 1;",
                "let total = [new thing] + 1;"
            ]
        );
    }

    #[test]
    fn changed_spaces_are_marked() {
        assert_eq!(
            shown(&["  foo();", "  bar();"], &["    foo();", "    bar();"]),
            ["  foo();", "  bar();", "[  ]  foo();", "[  ]  bar();"]
        );
        assert_eq!(
            shown(&["  foo(1);"], &["    foo(2);"]),
            ["  foo([1]);", "[  ]  foo([2]);"]
        );
        assert_eq!(
            shown(&["let x  = f(1,2);"], &["let x = f(1, 3); "]),
            ["let x[ ] = f(1,[2]);", "let x = f(1,[ 3]);[ ]"]
        );
    }

    #[test]
    fn unlike_lines_arent_paired() {
        assert_eq!(
            partners(
                &["alpha beta gamma"],
                &["one two three", "alpha beta delta"]
            ),
            [Some(2), None, Some(0)]
        );
    }

    #[test]
    fn long_runs_are_quick() {
        // Lines with words in common but in other places, as in a file
        // that was rewritten.
        let old: Vec<String> = (0..1000)
            .map(|i| {
                format!(
                    "    let v{i} = call(a{}, b{}, \"text {}\");",
                    i % 7,
                    i % 13,
                    i * 31 % 101
                )
            })
            .collect();
        let new: Vec<String> = (0..1000)
            .map(|i| {
                format!(
                    "    let v{} = call(b{}, a{}, \"text {}\");",
                    i * 7 % 1000,
                    i % 11,
                    i % 5,
                    i % 97
                )
            })
            .collect();
        let old: Vec<&str> = old.iter().map(String::as_str).collect();
        let new: Vec<&str> = new.iter().map(String::as_str).collect();
        let h = hunk(&old, &new);
        let t = std::time::Instant::now();
        hunk_marks(&h);
        let took = t.elapsed();
        assert!(took < std::time::Duration::from_millis(500), "{took:?}");
    }

    /// The one line that the unified view shows for the first removed line
    /// and its partner, with removed pieces in `[-...-]` and added ones in
    /// `{+...+}`, as `git diff --word-diff` prints them.
    fn inline_shown(old: &[&str], new: &[&str]) -> Option<String> {
        let h = hunk(old, new);
        let m = hunk_marks(&h);
        let pieces = m.inline(0)?;
        let (o, n) = (&h.lines[0].text, &h.lines[m.partner(0)?].text);
        Some(
            (pieces.iter())
                .map(|p| match p.kind {
                    LineKind::Del => format!("[-{}-]", &o[p.start..p.end]),
                    LineKind::Add => format!("{{+{}+}}", &n[p.start..p.end]),
                    LineKind::Context => n[p.start..p.end].to_string(),
                })
                .collect(),
        )
    }

    #[test]
    fn inline_shows_both_lines_in_one() {
        assert_eq!(
            inline_shown(&["call(a, b, c);"], &["call(a, c);"]).as_deref(),
            Some("call(a, [-b, -]c);")
        );
        assert_eq!(
            inline_shown(&["call(a, c);"], &["call(a, b, c);"]).as_deref(),
            Some("call(a, {+b, +}c);")
        );
        assert_eq!(
            inline_shown(&["  foo(1);"], &["    foo(1);"]).as_deref(),
            Some("{+  +}  foo(1);")
        );
        assert_eq!(
            inline_shown(&["    foo(1);"], &["  foo(1);"]).as_deref(),
            Some("[-  -]  foo(1);")
        );
        assert_eq!(
            inline_shown(&["let x = f(1);\r"], &["let x = f(1, 2);\r"]).as_deref(),
            Some("let x = f(1{+, 2+});\r")
        );
    }

    #[test]
    fn replaced_words_are_shown_apart() {
        // One line would have to show both the old and the new words, so
        // the lines are shown apart, with their marks.
        let (old, new) = (["let x = foo(1);"], ["let x = bar(1);"]);
        assert_eq!(partners(&old, &new), [Some(1), Some(0)]);
        assert_eq!(inline_shown(&old, &new), None);
        assert_eq!(
            shown(&old, &new),
            ["let x = [foo](1);", "let x = [bar](1);"]
        );
        let (old, new) = (["\tfoo(1);"], ["    foo(1);"]);
        assert_eq!(inline_shown(&old, &new), None);
        assert_eq!(shown(&old, &new), ["[\t]foo(1);", "[    ]foo(1);"]);
    }

    #[test]
    fn inline_needs_a_partner_with_the_same_ending() {
        assert_eq!(
            inline_shown(&["completely different"], &["nothing alike here"]),
            None
        );
        // One line ends with a carriage return.
        assert_eq!(inline_shown(&["let x = 1;\r"], &["let x = 2;"]), None);
        let mut h = hunk(&["let x = 1;"], &["let x = 2;"]);
        h.lines[1].no_eol = true;
        assert_eq!(hunk_marks(&h).inline(0), None);
    }

    #[test]
    fn inserted_words_dont_take_their_neighbors() {
        // The `)` between the new argument and the replaced `+ one` stays
        // unchanged, rather than being removed and added again.
        let (old, new) = (["call(a, b) + one"], ["call(a, b, c) * two"]);
        assert_eq!(
            shown(&old, &new),
            ["call(a, b) [+ one]", "call(a, b[, c]) [* two]"]
        );
        // The same goes for one line, between two pieces that were added.
        let (old, new) = (["call(a, b)"], ["call(a, b, c) * two"]);
        assert_eq!(
            inline_shown(&old, &new).as_deref(),
            Some("call(a, b{+, c+}){+ * two+}")
        );
    }

    #[test]
    fn brackets_keep_their_partners() {
        // The `]` stays unchanged, rather than being removed with the
        // `= ...` after it and added with the `:~ Expr` before it.
        let old = ["let [dyn_arg_types, body] = concretize(specl_args)"];
        let new = [
            "let [dyn_arg_types :~ List, body :~ Expr]:",
            "  try:",
            "    concretize(specl_args)",
        ];
        assert_eq!(partners(&old, &new), [Some(1), Some(0), None, None]);
        assert_eq!(
            shown(&old, &new)[..2],
            [
                "let [dyn_arg_types, body][ = concretize(specl_args)]",
                "let [dyn_arg_types[ :~ List], body[ :~ Expr]][:]"
            ]
        );
        // But `alignof(α)` is one change rather than three.
        assert_eq!(
            shown(&["load(p, alignof(α))"], &["load(p, α.byte_align)"]),
            ["load(p, [alignof(α)])", "load(p, [α.byte_align])"]
        );
    }

    #[test]
    fn split_line_isnt_paired_with_a_piece() {
        // The removed line shares more with the other added lines than
        // with `removed: &mut [bool],`, so it's shown apart from them,
        // rather than as one line with most of it removed.
        let old =
            ["fn absorb(old: &[Word], new: &[Word], removed: &mut [bool], added: &mut [bool]) {"];
        let new = [
            "fn absorb(",
            "    (old, old_texts): (&[Word], &[&str]),",
            "    (new, new_texts): (&[Word], &[&str]),",
            "    removed: &mut [bool],",
            "    added: &mut [bool],",
            ") {",
        ];
        assert_eq!(partners(&old, &new), [None; 7]);
        assert_eq!(inline_shown(&old, &new), None);
        // But a line split in two still goes with the bigger half.
        assert_eq!(
            partners(&["call(alpha, beta)"], &["call(alpha,", "  beta)"]),
            [Some(1), Some(0), None]
        );
    }

    #[test]
    fn moved_words_arent_shown_removed_in_one_line() {
        // The old line goes with the condition, which has most of its
        // words, but one line would show `edges.retain(|&(a, b, w)|` and
        // `);` as removed, though they're on the lines around it.
        let old =
            ["edges.retain(|&(a, b, w)| w * 2 * 10 >= (solid[a - base] + solid[b - base]) * 4);"];
        let new = [
            "edges.retain(|&(a, b, w)| {",
            "    w * 2 * 10 >= (solid[a - base] + solid[b - base]) * 4",
            "        && w * 2 >= shared[a - base]",
            "});",
        ];
        assert_eq!(partners(&old, &new), [Some(2), None, Some(0), None, None]);
        assert_eq!(inline_shown(&old, &new), None);
        // When the words come back, the same pair is one line.
        let cond = ["w * 2 * 10 >= (solid[a - base] + solid[b - base]) * 4"];
        assert_eq!(
            inline_shown(&old, &cond).as_deref(),
            Some(
                "[-edges.retain(|&(a, b, w)| -]\
                 w * 2 * 10 >= (solid[a - base] + solid[b - base]) * 4[-);-]"
            )
        );
        // The same goes for the end of a line moved to a later one.
        let (old, new) = (["let [a, b] = f(x)"], ["let [a, b]:", "  f(x)"]);
        assert_eq!(partners(&old, &new), [Some(1), Some(0), None]);
        assert_eq!(inline_shown(&old, &new), None);
    }

    proptest! {
        #[test]
        fn tokens_cover_the_line(s in "[ab_1 \t.(é日]{0,30}") {
            let t = tokens(&s);
            prop_assert!(t.iter().all(|t| !t.is_empty()));
            prop_assert_eq!(t.concat(), s);
        }

        #[test]
        fn marks_and_pairs_are_sound(
            old in proptest::collection::vec("[ab_1 .(é]{0,12}", 0..6),
            new in proptest::collection::vec("[ab_1 .(é]{0,12}", 0..6),
        ) {
            let old: Vec<&str> = old.iter().map(String::as_str).collect();
            let new: Vec<&str> = new.iter().map(String::as_str).collect();
            let h = hunk(&old, &new);
            let m = hunk_marks(&h);
            let m = &m;
            // Everything that changed is marked: without the marks, and the
            // lines without a partner, both sides have the same text.
            let unmarked = |kind| -> String {
                (h.lines.iter().enumerate())
                    .filter(|(i, l)| l.kind == kind && m.partner(*i).is_some())
                    .flat_map(|(i, l)| {
                        (l.text.char_indices())
                            .filter(move |(at, _)| !m.marks(i).iter().any(|r| (r.0..r.1).contains(at)))
                            .map(|(_, c)| c)
                    })
                    .collect()
            };
            prop_assert_eq!(unmarked(LineKind::Del), unmarked(LineKind::Add));
            let mut last = None;
            for (i, l) in h.lines.iter().enumerate() {
                let marks = m.marks(i);
                for &(x, y) in marks {
                    prop_assert!(x < y && y <= l.text.len());
                    prop_assert!(l.text.is_char_boundary(x) && l.text.is_char_boundary(y));
                }
                // In order, and separated by at least one unmarked byte.
                prop_assert!(marks.windows(2).all(|w| w[0].1 < w[1].0), "{:?}", marks);
                if let Some(pieces) = m.inline(i) {
                    // The pieces make up both lines.
                    let p = m.partner(i).ok_or_else(|| TestCaseError::fail("inline without a partner"))?;
                    let n = &h.lines[p].text;
                    let side = |skip: LineKind| -> String {
                        (pieces.iter().filter(|p| p.kind != skip))
                            .map(|p| if p.kind == LineKind::Del { &l.text[p.start..p.end] } else { &n[p.start..p.end] })
                            .collect()
                    };
                    prop_assert_eq!(&side(LineKind::Add), &l.text);
                    prop_assert_eq!(&side(LineKind::Del), n);
                    prop_assert!(pieces.iter().any(|p| p.kind != LineKind::Context));
                    // Words were only removed, or only added.
                    prop_assert!(
                        !pieces.iter().any(|p| p.kind == LineKind::Del)
                            || !pieces.iter().any(|p| p.kind == LineKind::Add),
                        "{:?}", pieces
                    );
                }
                if let Some(p) = m.partner(i) {
                    prop_assert_eq!(m.partner(p), Some(i));
                    prop_assert_ne!(h.lines[p].kind, l.kind);
                    // Pairs don't cross.
                    if l.kind == LineKind::Del {
                        prop_assert!(last.is_none_or(|q| q < p));
                        last = Some(p);
                    }
                }
            }
        }
    }
}
