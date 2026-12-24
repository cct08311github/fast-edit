//! The bracket that belongs to another, not counting those in strings and comments.
use super::walk::{walk, Visit};
use super::{Cache, State};
use crate::tree::Snapshot;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Bracket {
    /// Offset of the other bracket.
    Match(u64),
    /// There is none.
    Unmatched,
    /// Not a bracket, or one inside a string or comment.
    NotBracket,
    /// It was not found within the limit, so it is not known whether there is one.
    TooFar,
    Cancelled,
}

const PAIRS: [(u16, u16); 3] = [(b'(' as u16, b')' as u16), (b'[' as u16, b']' as u16), (b'{' as u16, b'}' as u16)];

/// The partner of the bracket at byte offset `at`, looking at most `limit` bytes away.
///
/// It needs the state at `at`, so `cache` must have been advanced to within `limit`
/// of it. Reads the disk; call it off the UI thread for large limits.
pub fn matching(cache: &Cache, snap: &Snapshot, at: u64, limit: u64, cancel: &AtomicBool) -> io::Result<Bracket> {
    let (len, enc, unit) = (snap.len(), snap.enc, snap.enc.unit() as u64);
    if at + unit > len {
        return Ok(Bracket::NotBracket);
    }
    let mut read = |a, b, out: &mut Vec<u8>| snap.read_into(a, b, out).map(|()| true);
    let mut bytes = Vec::new();
    snap.read_into(at, at + unit, &mut bytes)?;
    let here = enc.decode(&bytes).text;
    let Some((&(open, close), forward)) =
        PAIRS.iter().find_map(|p| here.first().and_then(|&c| (c == p.0 || c == p.1).then_some((p, c == p.0))))
    else {
        return Ok(Bracket::NotBracket);
    };
    let (mut index, from, state) = cache.verified_before(at);
    // Getting to the first state is part of the work, so it has its bound too.
    let slack = limit.saturating_add(2 * cache.spacing());
    if at - from > slack {
        return Ok(Bracket::TooFar);
    }
    let mut run = |from: u64, state: State, to: u64, visit: Option<&mut Visit>| {
        walk(cache.lang(), enc, len, &mut read, from, state, to, cancel, visit)
    };
    let Some((_, state_here)) = run(from, state, at, None)? else {
        return Ok(Bracket::Cancelled);
    };
    let mut in_text = false;
    let mut look = |_, _: &_, spans: &[super::Span]| {
        in_text = spans.first().is_some_and(|s| s.class.is_text());
        false
    };
    run(at, state_here, at + unit, Some(&mut look))?;
    if in_text {
        return Ok(Bracket::NotBracket);
    }

    // Calls `hit` for every bracket of the pair outside strings and comments.
    let scan = |hit: &mut dyn FnMut(u64, bool) -> bool, base: u64, text: &crate::encoding::Decoded, spans: &[super::Span]| {
        for s in spans.iter().filter(|s| !s.class.is_text()) {
            for i in s.start as usize..s.end as usize {
                let c = text.text[i];
                if (c == open || c == close) && !hit(base + text.offsets[i] as u64, c == open) {
                    return false;
                }
            }
        }
        true
    };
    if forward {
        let (mut depth, mut found) = (0u64, None);
        let to = at.saturating_add(limit).saturating_add(unit).min(len);
        let mut visit = |base, text: &_, spans: &[super::Span]| {
            scan(
                &mut |pos, opening| {
                    depth = if opening { depth + 1 } else { depth.saturating_sub(1) };
                    if depth == 0 {
                        found = Some(pos);
                    }
                    depth > 0
                },
                base,
                text,
                spans,
            )
        };
        let done = run(at, state_here, to, Some(&mut visit))?;
        return Ok(match found {
            Some(p) if p - at <= limit => Bracket::Match(p),
            _ if done.is_none() => Bracket::Cancelled,
            _ if found.is_none() && to == len => Bracket::Unmatched,
            _ => Bracket::TooFar,
        });
    }
    // Backwards, one stretch between saved states at a time, each read forwards.
    let (mut end, mut need) = (at, 1usize);
    loop {
        let (from, state) = cache.mark(index);
        if at - end > limit || end - from > slack {
            return Ok(Bracket::TooFar);
        }
        let (mut opens, mut closes) = (Vec::new(), 0usize);
        let mut visit = |base, text: &_, spans: &[super::Span]| {
            scan(
                &mut |pos, opening| {
                    if opening {
                        opens.push(pos);
                    } else if opens.pop().is_none() {
                        closes += 1;
                    }
                    true
                },
                base,
                text,
                spans,
            )
        };
        if cancel.load(Ordering::Relaxed) || run(from, state, end, Some(&mut visit))?.is_none() {
            return Ok(Bracket::Cancelled);
        }
        if opens.len() >= need {
            let p = opens[opens.len() - need];
            return Ok(if at - p <= limit { Bracket::Match(p) } else { Bracket::TooFar });
        }
        need = need - opens.len() + closes;
        if index == 0 {
            return Ok(Bracket::Unmatched);
        }
        (end, index) = (from, index - 1);
    }
}
