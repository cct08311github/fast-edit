//! Differences between two snapshots: lines, words, moved blocks and three-way merge.
//!
//! Content is read in blocks and never held as a whole. Memory grows with the
//! lines that are compared, not with their length, and is bounded by
//! `Limits::units` a side: with the default, under 600 MB when both sides hold
//! that many different lines, and about 200 MB for two ordinary files of a million
//! lines; a merge holds a third side. A side with more lines is compared in groups.
//! Lines are matched by a randomly keyed 64-bit hash and their length.
//! All work is done on the calling thread; run it in the background.
mod merge;
mod myers;
mod text;
mod words;

use crate::tree::Snapshot;
pub use merge::{merge, Merge, Part, Side};
use std::collections::HashMap;
use std::io;
use std::ops::Range;
use std::sync::atomic::AtomicBool;
use text::{Doc, Stop, Unit, BLANK, CLOSER};
pub use words::{words, Piece};

/// What to treat as equal. Each is applied to a line before it is compared.
#[derive(Clone, Copy, Default, Debug)]
pub struct Options {
    /// All white space within lines.
    pub ignore_space: bool,
    pub ignore_case: bool,
    /// Lines that are empty or only white space.
    pub ignore_blank: bool,
    /// CRLF, LF and no newline at the end.
    pub ignore_eol: bool,
    pub limits: Limits,
}

/// Where to stop looking for the finest answer. Past either, the result is still
/// correct but `coarse`.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Lines of one side kept apart; more are grouped.
    pub units: usize,
    /// Steps of the search.
    pub work: u64,
}
impl Default for Limits {
    fn default() -> Limits {
        Limits { units: 2_000_000, work: 1 << 28 }
    }
}

/// A part of one side. Lines count from zero; a last line without a newline is a line.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Span {
    pub bytes: Range<u64>,
    pub lines: Range<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tag {
    Same,
    Delete,
    Insert,
    Change,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Hunk {
    pub tag: Tag,
    pub old: Span,
    pub new: Span,
    /// Line endings differ: in a `Change` it is the only difference, in `Same` it was ignored.
    pub eol: bool,
}

/// Lines deleted in one place and inserted unchanged in another. They are also
/// part of the hunks, as deleted and inserted.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Move {
    pub old: Span,
    pub new: Span,
}

pub struct Diff {
    /// In order, covering both sides completely. With ignore options the two
    /// ranges of `Same` need not have equal bytes or line counts.
    pub hunks: Vec<Hunk>,
    pub moves: Vec<Move>,
    /// A limit was reached: more is marked as changed than had to be.
    pub coarse: bool,
}

/// Units `a.0..a.1` of the old side became `b.0..b.1` of the new one.
#[derive(Clone, Copy)]
struct Change {
    a: (usize, usize),
    b: (usize, usize),
}

struct Compared {
    a: Doc,
    b: Doc,
    changes: Vec<Change>,
    coarse: bool,
}

/// Reads `[from, to)` of each side once, all into one set of symbols, and says
/// whether lines had to be grouped. `from` is a line start with its line number.
/// `None` when cancelled.
fn read(
    sides: &[(&Snapshot, u64)],
    from: (u64, u64),
    opts: &Options,
    cancel: &AtomicBool,
) -> io::Result<Option<(Vec<Doc>, bool)>> {
    let max = opts.limits.units.clamp(2, 1 << 28);
    let same_encoding = sides.iter().all(|s| s.0.enc == sides[0].0.enc);
    let mut group = 1;
    loop {
        let mut reader = text::Reader::new(opts, same_encoding, group, max);
        match sides.iter().map(|&(snap, to)| reader.read(snap, from, to, cancel)).collect() {
            Ok(docs) => return Ok(Some((docs, group > 1))),
            Err(Stop::Cancelled) => return Ok(None),
            Err(Stop::Io(e)) => return Err(e),
            Err(Stop::TooMany) => group *= 32,
        }
    }
}

/// The changes from `a` to `b`, and whether a limit made them coarse. `None` when cancelled.
fn compare(a: &Doc, b: &Doc, opts: &Options, cancel: &AtomicBool) -> Option<(Vec<Change>, bool)> {
    // Blank lines take no part when ignored.
    let kept = |d: &Doc| -> Vec<usize> {
        (0..d.units.len()).filter(|&i| !(opts.ignore_blank && d.units[i].has(BLANK))).collect()
    };
    let keys = |d: &Doc, at: &[usize]| -> Vec<u32> { at.iter().map(|&i| d.units[i].key(opts.ignore_eol)).collect() };
    let (fa, fb) = (kept(a), kept(b));
    let (ka, kb) = (keys(a, &fa), keys(b, &fb));

    // A line found on one side only cannot match, so the search need not see it.
    let mut seen = vec![0u8; ka.iter().chain(&kb).max().map_or(0, |&k| k as usize + 1)];
    ka.iter().for_each(|&k| seen[k as usize] |= 1);
    kb.iter().for_each(|&k| seen[k as usize] |= 2);
    let shared = |k: &[u32]| -> (Vec<usize>, Vec<u32>) {
        (0..k.len()).filter(|&i| seen[k[i] as usize] == 3).map(|i| (i, k[i])).unzip()
    };
    let ((ia, sa), (ib, sb)) = (shared(&ka), shared(&kb));
    let found = myers::changed(&sa, &sb, opts.limits.work, cancel)?;
    let spread = |len: usize, at: &[usize], flags: &[bool]| {
        let mut all = vec![true; len];
        at.iter().zip(flags).for_each(|(&i, &c)| all[i] = c);
        all
    };
    let mut ca = spread(ka.len(), &ia, &found.a);
    let mut cb = spread(kb.len(), &ib, &found.b);
    myers::slide(&ka, &mut ca, &cb, |i| a.units[fa[i]]);
    myers::slide(&kb, &mut cb, &ca, |i| b.units[fb[i]]);

    let mut changes = vec![];
    let (mut i, mut j, mut done) = (0, 0, (0, 0));
    loop {
        while i < ca.len() && ca[i] {
            i += 1;
        }
        while j < cb.len() && cb[j] {
            j += 1;
        }
        let end = (fa.get(i).copied().unwrap_or(a.units.len()), fb.get(j).copied().unwrap_or(b.units.len()));
        let (mut x, mut y) = ((done.0, end.0), (done.1, end.1));
        if opts.ignore_blank {
            for (r, d) in [(&mut x, a), (&mut y, b)] {
                while r.0 < r.1 && d.units[r.0].has(BLANK) {
                    r.0 += 1;
                }
                while r.0 < r.1 && d.units[r.1 - 1].has(BLANK) {
                    r.1 -= 1;
                }
            }
        }
        if x.0 < x.1 || y.0 < y.1 {
            changes.push(Change { a: x, b: y });
        }
        if i >= fa.len() || j >= fb.len() {
            break;
        }
        done = (end.0 + 1, end.1 + 1);
        i += 1;
        j += 1;
    }
    Some((changes, found.coarse))
}

fn push(hunks: &mut Vec<Hunk>, h: Hunk) {
    if h.old.bytes.is_empty() && h.new.bytes.is_empty() {
        return;
    }
    match hunks.last_mut() {
        Some(p) if p.tag == Tag::Same && h.tag == Tag::Same => {
            (p.old.bytes.end, p.old.lines.end) = (h.old.bytes.end, h.old.lines.end);
            (p.new.bytes.end, p.new.lines.end) = (h.new.bytes.end, h.new.lines.end);
            p.eol |= h.eol;
        }
        _ => hunks.push(h),
    }
}

fn hunks(c: &Compared, opts: &Options, out: &mut Vec<Hunk>) {
    let (a, b) = (&c.a, &c.b);
    let hunk = |tag, x: (usize, usize), y: (usize, usize), eol| Hunk { tag, old: a.span(x), new: b.span(y), eol };
    let mut done = (0, 0);
    let end = Change { a: (a.units.len(), a.units.len()), b: (b.units.len(), b.units.len()) };
    for &ch in c.changes.iter().chain([&end]) {
        let (x, y) = ((done.0, ch.a.0), (done.1, ch.b.0));
        let lines = |d: &'_ Doc, r: (usize, usize)| {
            let skip = opts.ignore_blank;
            d.units[r.0..r.1].iter().filter(move |u| !(skip && u.has(BLANK))).map(|u| u.eol).collect::<Vec<_>>()
        };
        let eol = opts.ignore_eol && lines(a, x) != lines(b, y);
        push(out, hunk(Tag::Same, x, y, eol));
        let (ua, ub) = (&a.units[ch.a.0..ch.a.1], &b.units[ch.b.0..ch.b.1]);
        let tag = match (ua.is_empty(), ub.is_empty()) {
            (true, _) => Tag::Insert,
            (_, true) => Tag::Delete,
            _ => Tag::Change,
        };
        let eol = !opts.ignore_eol
            && ua.len() == ub.len()
            && ua.iter().zip(ub).all(|(p, q)| p.sym == q.sym)
            && ua.iter().zip(ub).any(|(p, q)| p.eol != q.eol);
        push(out, hunk(tag, ch.a, ch.b, eol));
        done = (ch.a.1, ch.b.1);
    }
}

/// A block counts as moved when it has this much text and a line found nowhere else.
const MOVE_LINES: usize = 3;
const MOVE_TEXT: u32 = 30;

fn moves(c: &Compared, opts: &Options) -> Vec<Move> {
    let (a, b) = (&c.a.units, &c.b.units);
    let key = |u: &Unit| u.key(opts.ignore_eol);
    // Changed and not yet part of a move.
    let mut fa = vec![false; a.len()];
    let mut fb = vec![false; b.len()];
    for ch in &c.changes {
        fa[ch.a.0..ch.a.1].fill(true);
        fb[ch.b.0..ch.b.1].fill(true);
    }
    // For each deleted line: times it appears on each side, and where on the new one.
    let mut seen: HashMap<u32, (u32, u32, usize)> = HashMap::new();
    for ch in &c.changes {
        seen.extend(a[ch.a.0..ch.a.1].iter().map(|u| (key(u), (0, 0, 0))));
    }
    if seen.is_empty() || fb.iter().all(|&f| !f) {
        return vec![];
    }
    for u in a {
        if let Some(e) = seen.get_mut(&key(u)) {
            e.0 += 1;
        }
    }
    for (j, u) in b.iter().enumerate() {
        if let Some(e) = seen.get_mut(&key(u)) {
            (e.1, e.2) = (e.1 + 1, j);
        }
    }
    let mut out = vec![];
    for i in 0..a.len() {
        if !fa[i] || a[i].has(BLANK | CLOSER) {
            continue;
        }
        let Some(&(1, 1, j)) = seen.get(&key(&a[i])) else { continue };
        if !fb[j] {
            continue;
        }
        let pairs = |x: usize, y: usize, fa: &[bool], fb: &[bool]| fa[x] && fb[y] && key(&a[x]) == key(&b[y]);
        let (mut x, mut y) = (i, j);
        while x > 0 && y > 0 && pairs(x - 1, y - 1, &fa, &fb) {
            (x, y) = (x - 1, y - 1);
        }
        let mut n = i - x + 1;
        while x + n < a.len() && y + n < b.len() && pairs(x + n, y + n, &fa, &fb) {
            n += 1;
        }
        let real = a[x..x + n].iter().filter(|u| !u.has(BLANK));
        if real.clone().count() >= MOVE_LINES && real.map(|u| u.weight as u32).sum::<u32>() >= MOVE_TEXT {
            fa[x..x + n].fill(false);
            fb[y..y + n].fill(false);
            out.push(Move { old: c.a.span((x, x + n)), new: c.b.span((y, y + n)) });
        }
    }
    out
}

/// Line differences from `old` to `new`. The two may have different encodings:
/// text is then compared as decoded, and bytes that decode to nothing never match.
/// `None` when cancelled.
pub fn lines(old: &Snapshot, new: &Snapshot, opts: &Options, cancel: &AtomicBool) -> io::Result<Option<Diff>> {
    // Equal bytes at both ends need no records.
    let Some((head, tail)) = text::common_ends(old, new, cancel)? else { return Ok(None) };
    let ends = (old.len() - tail.0, new.len() - tail.0);
    let Some((docs, grouped)) = read(&[(old, ends.0), (new, ends.1)], head, opts, cancel)? else { return Ok(None) };
    let [a, b] = <[Doc; 2]>::try_from(docs).ok().expect("one for each side");
    let Some((changes, coarse)) = compare(&a, &b, opts, cancel) else { return Ok(None) };
    let c = Compared { a, b, changes, coarse: coarse || grouped };
    let mut out = vec![];
    let start = Span { bytes: 0..head.0, lines: 0..head.1 };
    push(&mut out, Hunk { tag: Tag::Same, old: start.clone(), new: start, eol: false });
    hunks(&c, opts, &mut out);
    let rest = |d: &Doc, len: u64| Span { bytes: d.end.0..len, lines: d.end.1..d.end.1 + tail.1 };
    push(&mut out, Hunk { tag: Tag::Same, old: rest(&c.a, old.len()), new: rest(&c.b, new.len()), eol: false });
    Ok(Some(Diff { hunks: out, moves: moves(&c, opts), coarse: c.coarse }))
}
