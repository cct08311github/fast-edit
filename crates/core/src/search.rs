//! Plain-text search on raw bytes, over a snapshot, off the UI thread.
use crate::encoding::Enc;
use crate::tree::Snapshot;
use memchr::memmem::Finder;
use std::collections::HashMap;
use std::io;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

const STEP: u64 = 4 * 1024 * 1024;
/// A short prefix usually suffices, but some runs are ambiguous for any
/// fixed lookbehind. Resolve those from an earlier known boundary.
const LEAD: u64 = 4096;

/// For searches before indexing finishes, cache only ambiguous runs for one
/// search. At most one entry per 64 KiB plus scan edges, across all workers.
#[derive(Default)]
struct Boundaries(Mutex<HashMap<u64, u8>>);

impl Boundaries {
    fn skip(&self, snap: &Snapshot, enc: Enc, mut at: u64, cancel: &AtomicBool) -> io::Result<Option<usize>> {
        const BLOCK: u64 = 64 * 1024;
        let mut known = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let mut data = Vec::new();
        let mut path = Vec::new();
        // Walk blocks backwards until the possible alignments converge or
        // reach a known checkpoint. Each block needs only four transitions.
        let mut skip = loop {
            if cancel.load(Ordering::Relaxed) {
                return Ok(None);
            }
            if let Some(&k) = known.get(&at) {
                break k;
            }
            let base = at.saturating_sub(1) / BLOCK * BLOCK;
            snap.read_into(base, (at + 3).min(snap.len()), &mut data)?;
            let skips = enc.boundary_skips(&data, (at - base) as usize);
            if base == 0 || skips == [skips[0]; 4] {
                known.insert(at, skips[0]);
                break skips[0];
            }
            path.push((at, skips));
            at = base;
        };
        for (offset, skips) in path.into_iter().rev() {
            skip = skips[skip as usize];
            known.insert(offset, skip);
        }
        Ok(Some(skip as usize))
    }
}

pub struct Query {
    needle: Vec<u8>,
    fold: Option<regex::bytes::Regex>,
    finder: Finder<'static>,
    enc: Enc,
}

impl Query {
    /// `Err` carries a character the document's encoding cannot represent.
    /// Without `match_case`, only A-Z and a-z are treated as equal.
    pub fn new(text: &str, enc: Enc, match_case: bool) -> Result<Query, char> {
        let needle = enc.encode(text)?;
        let fold = (!match_case && text.bytes().any(|c| c.is_ascii_alphabetic())).then(|| {
            // Fold only bytes that are whole ASCII characters: a Big5 trail byte can look like a letter.
            let mut p = String::from("(?s-u)");
            let mut i = 0;
            while i < needle.len() {
                let n = enc.char_len(&needle[i..]).0;
                let ch = &needle[i..i + n];
                // Where the letter sits, if this character is exactly that letter.
                // In UTF-16 one zero byte proves nothing: U+5200 has one too.
                let letter = if enc.unit() == 1 {
                    (n == 1).then_some(0)
                } else {
                    let zero = usize::from(enc == Enc::Utf16Le);
                    (n == 2 && ch[zero] == 0).then_some(1 - zero)
                };
                for (j, &c) in ch.iter().enumerate() {
                    if Some(j) == letter && c.is_ascii_alphabetic() {
                        p += &format!("[{}{}]", c.to_ascii_lowercase() as char, c.to_ascii_uppercase() as char);
                    } else {
                        p += &format!("\\x{c:02X}");
                    }
                }
                i += n;
            }
            regex::bytes::Regex::new(&p).expect("escaped pattern")
        });
        Ok(Query { finder: Finder::new(&needle).into_owned(), needle, fold, enc })
    }
    pub fn len(&self) -> u64 {
        self.needle.len() as u64
    }
    pub fn is_empty(&self) -> bool {
        self.needle.is_empty()
    }

    /// Calls `hit` for each match starting in `[start, end)`; it returns false to stop.
    fn scan(
        &self,
        snap: &Snapshot,
        range: Range<u64>,
        buf: &mut Vec<u8>,
        boundaries: &Boundaries,
        cancel: &AtomicBool,
        hit: &mut dyn FnMut(u64) -> bool,
    ) -> io::Result<()> {
        let Range { start, end } = range;
        let anchor = if self.enc.mbcs() && self.enc == snap.enc { snap.character_anchor(start) } else { None };
        let base = anchor.unwrap_or_else(|| start.saturating_sub(LEAD) / 2 * 2);
        snap.read_into(base, end.saturating_add((self.len() - 1).max(3)).min(snap.len()), buf)?;
        let mut at = (start - base) as usize;
        let last = (end - base) as usize;
        // The latest known character start, moved forward only, so any content takes linear time.
        let mut boundary = None;
        let mut tries = 0u32;
        while at < last {
            let found = match &self.fold {
                Some(r) => r.find_at(buf, at).map(|m| m.start()),
                None => self.finder.find(&buf[at..]).map(|i| at + i),
            };
            let Some(i) = found.filter(|&i| i < last) else { break };
            tries += 1;
            if tries.is_multiple_of(4096) && cancel.load(Ordering::Relaxed) {
                break;
            }
            // No need to resolve a long ambiguous prefix in a block without
            // any candidate matches.
            let aligned = if self.enc.mbcs() {
                let from = if let Some(known) = boundary {
                    known
                } else if base == 0 || anchor.is_some() {
                    0
                } else if let Some(known) = self.enc.known_boundary(buf, at) {
                    known
                } else {
                    let Some(skip) = boundaries.skip(snap, self.enc, start, cancel)? else { return Ok(()) };
                    at + skip
                };
                let next = if from < i { self.enc.step_to(buf, from, i) } else { from };
                boundary = Some(next);
                next == i
            } else {
                self.enc.is_boundary(buf, i)
            };
            if aligned {
                if !hit(base + i as u64) {
                    break;
                }
                at = i + self.needle.len();
            } else {
                at = i + 1;
            }
        }
        Ok(())
    }

    /// First match starting at or after `from`, without wrapping.
    pub fn next(&self, snap: &Snapshot, from: u64, cancel: &AtomicBool) -> io::Result<Option<u64>> {
        let (mut at, mut buf, mut found) = (from, Vec::new(), None);
        let boundaries = Boundaries::default();
        // Start small so a nearby match is instant, then grow.
        let mut step = 64 * 1024;
        while at < snap.len() && !self.is_empty() && !cancel.load(Ordering::Relaxed) {
            let end = (at + step).min(snap.len());
            self.scan(snap, at..end, &mut buf, &boundaries, cancel, &mut |i| {
                found = Some(i);
                false
            })?;
            if found.is_some() {
                break;
            }
            at = end;
            step = (step * 2).min(STEP);
        }
        Ok(found)
    }

    /// Last match starting before `before`.
    pub fn prev(&self, snap: &Snapshot, before: u64, cancel: &AtomicBool) -> io::Result<Option<u64>> {
        let (mut end, mut buf, mut found) = (before.min(snap.len()), Vec::new(), None);
        let boundaries = Boundaries::default();
        let mut step = 64 * 1024;
        while end > 0 && !self.is_empty() && !cancel.load(Ordering::Relaxed) {
            let start = end.saturating_sub(step) / 2 * 2;
            self.scan(snap, start..end, &mut buf, &boundaries, cancel, &mut |i| {
                found = Some(i);
                true
            })?;
            if found.is_some() {
                break;
            }
            end = start;
            step = (step * 2).min(STEP);
        }
        Ok(found)
    }

    /// Number of matches in the whole document, on `threads` threads. `None` if cancelled.
    pub fn count(&self, snap: &Snapshot, threads: usize, cancel: &AtomicBool) -> io::Result<Option<u64>> {
        if self.is_empty() {
            return Ok(Some(0));
        }
        let (next, total) = (AtomicU64::new(0), AtomicU64::new(0));
        let boundaries = Boundaries::default();
        let work = || -> io::Result<()> {
            let mut buf = Vec::new();
            loop {
                let start = next.fetch_add(STEP, Ordering::Relaxed);
                if start >= snap.len() || cancel.load(Ordering::Relaxed) {
                    return Ok(());
                }
                let mut n = 0;
                self.scan(snap, start..(start + STEP).min(snap.len()), &mut buf, &boundaries, cancel, &mut |_| {
                    n += 1;
                    true
                })?;
                total.fetch_add(n, Ordering::Relaxed);
            }
        };
        std::thread::scope(|s| {
            let others: Vec<_> = (1..threads.max(1)).filter_map(|_| std::thread::Builder::new().spawn_scoped(s, work).ok()).collect();
            let first = work();
            others.into_iter().map(|h| h.join().unwrap()).fold(first, |a, b| a.and(b))
        })?;
        Ok((!cancel.load(Ordering::Relaxed)).then(|| total.into_inner()))
    }
}
