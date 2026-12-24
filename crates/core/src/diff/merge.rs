//! Three-way merge by lines. The result names ranges of the three inputs; nothing
//! is decoded or encoded again.
use super::{compare, myers, read, Change, Doc, Limits, Options, Span};
use crate::tree::Snapshot;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side {
    Base,
    Ours,
    Theirs,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Part {
    Take(Side, Span),
    /// Both changed the same or neighbouring lines, in different ways.
    Conflict { base: Span, ours: Span, theirs: Span },
}

pub struct Merge {
    /// In order. Without conflicts, the taken ranges joined are the result.
    pub parts: Vec<Part>,
    /// A limit was reached: there may be more or larger conflicts than necessary.
    pub coarse: bool,
}

/// Byte offset and line number.
type At = (u64, u64);

/// One side's change, as the range of base lines it may be about.
struct Edit {
    lo: At,
    hi: At,
    /// What it adds to offsets and line numbers after it.
    grow: (i64, i64),
}

fn shift(p: At, by: (i64, i64)) -> At {
    (p.0.wrapping_add_signed(by.0), p.1.wrapping_add_signed(by.1))
}

fn edits(a: &Doc, b: &Doc, changes: &[Change]) -> Vec<Edit> {
    let mut out = Vec::with_capacity(changes.len());
    for (k, ch) in changes.iter().enumerate() {
        // Between two changes the sides are equal, so bounds on base bound both.
        let floor = if k == 0 { 0 } else { changes[k - 1].a.1 };
        let ceil = changes.get(k + 1).map_or(a.units.len(), |n| n.a.0);
        let (before, after) = (ch.a.0 - floor, ceil - ch.a.1);
        // Among equal lines an insertion or deletion could as well be anywhere in
        // the run, so it stands for all of it.
        let pure = if ch.a.0 == ch.a.1 {
            Some((b, ch.b))
        } else if ch.b.0 == ch.b.1 {
            Some((a, ch.a))
        } else {
            None
        };
        let (up, down) = pure.map_or((0, 0), |(d, (s, e))| {
            let key = |i: usize| d.units[i].key(false);
            (myers::room_up(s, e, s - before, key), myers::room_down(s, e, e + after, key))
        });
        let (x, y) = (a.span(ch.a), b.span(ch.b));
        let size = |s: &Span| ((s.bytes.end - s.bytes.start) as i64, (s.lines.end - s.lines.start) as i64);
        let grow = (size(&y).0 - size(&x).0, size(&y).1 - size(&x).1);
        out.push(Edit { lo: a.at(ch.a.0 - up), hi: a.at(ch.a.1 + down), grow });
    }
    out
}

fn span(lo: At, hi: At) -> Span {
    Span { bytes: lo.0..hi.0, lines: lo.1..hi.1 }
}

fn take(parts: &mut Vec<Part>, side: Side, s: Span) {
    if s.bytes.is_empty() {
        return;
    }
    match parts.last_mut() {
        Some(Part::Take(p, last)) if *p == side && last.bytes.end == s.bytes.start => {
            (last.bytes.end, last.lines.end) = (s.bytes.end, s.lines.end);
        }
        _ => parts.push(Part::Take(side, s)),
    }
}

/// `None` when cancelled.
fn equal(a: &Snapshot, x: &Span, b: &Snapshot, y: &Span, cancel: &AtomicBool) -> io::Result<Option<bool>> {
    let n = x.bytes.end - x.bytes.start;
    if n != y.bytes.end - y.bytes.start {
        return Ok(Some(false));
    }
    let (mut p, mut q) = (Vec::new(), Vec::new());
    let mut done = 0;
    while done < n {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let step = (n - done).min(256 * 1024);
        a.read_into(x.bytes.start + done, x.bytes.start + done + step, &mut p)?;
        b.read_into(y.bytes.start + done, y.bytes.start + done + step, &mut q)?;
        if p != q {
            return Ok(Some(false));
        }
        done += step;
    }
    Ok(Some(true))
}

/// Merges what `ours` and `theirs` changed from `base`. Changes apart from each
/// other are both kept and equal changes once; touching or overlapping ones are
/// conflicts. The three must share one encoding. `None` when cancelled.
pub fn merge(
    base: &Snapshot,
    ours: &Snapshot,
    theirs: &Snapshot,
    limits: &Limits,
    cancel: &AtomicBool,
) -> io::Result<Option<Merge>> {
    if base.enc != ours.enc || base.enc != theirs.enc {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "merge needs one encoding"));
    }
    let opts = Options { limits: *limits, ..Options::default() };
    // Both comparisons use one reading of `base`, so their positions agree.
    let sides = [(base, base.len()), (ours, ours.len()), (theirs, theirs.len())];
    let Some((docs, grouped)) = read(&sides, (0, 0), &opts, cancel)? else { return Ok(None) };
    let mut coarse = grouped;
    let mut side = |d: &Doc| {
        let (changes, rough) = compare(&docs[0], d, &opts, cancel)?;
        coarse |= rough;
        Some(edits(&docs[0], d, &changes))
    };
    let (Some(x), Some(y)) = (side(&docs[1]), side(&docs[2])) else { return Ok(None) };
    let edits = [x, y];

    let mut parts = vec![];
    let mut next = [0, 0];
    // What each side has added before this point.
    let mut before = [(0i64, 0i64); 2];
    let mut done: At = (0, 0);
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let first = (0..2).filter_map(|s| edits[s].get(next[s])).min_by_key(|e| (e.lo.1, e.hi.1));
        let Some(first) = first else { break };
        let (start, mut end) = (first.lo, first.hi);
        let mut inside = [(0i64, 0i64); 2];
        let mut used = [false; 2];
        // Gather every edit that touches the range, which may grow as they are added.
        let mut grew = true;
        while grew {
            grew = false;
            for s in 0..2 {
                while let Some(e) = edits[s].get(next[s]).filter(|e| e.lo.1 <= end.1) {
                    end = end.max(e.hi);
                    inside[s] = (inside[s].0 + e.grow.0, inside[s].1 + e.grow.1);
                    (used[s], grew) = (true, true);
                    next[s] += 1;
                }
            }
        }
        take(&mut parts, Side::Base, span(done, start));
        let of = |s: usize| span(shift(start, before[s]), shift(shift(end, before[s]), inside[s]));
        let (o, t) = (of(0), of(1));
        match used {
            [true, false] => take(&mut parts, Side::Ours, o),
            [false, true] => take(&mut parts, Side::Theirs, t),
            _ => match equal(ours, &o, theirs, &t, cancel)? {
                Some(true) => take(&mut parts, Side::Ours, o),
                Some(false) => parts.push(Part::Conflict { base: span(start, end), ours: o, theirs: t }),
                None => return Ok(None),
            },
        }
        for s in 0..2 {
            before[s] = (before[s].0 + inside[s].0, before[s].1 + inside[s].1);
        }
        done = end;
    }
    take(&mut parts, Side::Base, span(done, docs[0].end));
    Ok(Some(Merge { parts, coarse }))
}
