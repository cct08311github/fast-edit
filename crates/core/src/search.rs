//! Plain-text search on raw bytes, over a snapshot, off the UI thread.
use crate::encoding::Enc;
use crate::tree::Snapshot;
use memchr::memmem::Finder;
use std::collections::HashMap;
use std::io;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

const STEP: u64 = 4 * 1024 * 1024;
/// A short prefix usually suffices, but some runs are ambiguous for any
/// fixed lookbehind. Resolve those from an earlier known boundary.
const LEAD: u64 = 4096;

/// For searches before indexing finishes, cache only ambiguous runs for one
/// search. At most one entry per 64 KiB plus scan edges, across all workers.
#[derive(Default)]
struct Boundaries {
    known: Mutex<HashMap<u64, u8>>,
    failed: AtomicBool,
}

impl Boundaries {
    fn stopped(&self, cancel: &AtomicBool) -> bool {
        cancel.load(Ordering::Relaxed) || self.failed.load(Ordering::Relaxed)
    }

    fn skip(&self, snap: &Snapshot, enc: Enc, mut at: u64, cancel: &AtomicBool) -> io::Result<Option<usize>> {
        const BLOCK: u64 = 64 * 1024;
        let mut data = Vec::new();
        let mut path = Vec::new();
        // Walk blocks backwards until the possible alignments converge or
        // reach a known checkpoint. Each block needs only four transitions.
        let mut skip = loop {
            if self.stopped(cancel) {
                return Ok(None);
            }
            if let Some(&k) = self.known.lock().unwrap_or_else(|e| e.into_inner()).get(&at) {
                break k;
            }
            let base = at.saturating_sub(1) / BLOCK * BLOCK;
            snap.read_into(base, (at + 3).min(snap.len()), &mut data)?;
            let skips = enc.boundary_skips(&data, (at - base) as usize);
            if base == 0 || skips == [skips[0]; 4] {
                break skips[0];
            }
            path.push((at, skips));
            at = base;
        };
        // Concurrent workers may have computed the same checkpoints. Only
        // publish completed transitions, never hold the cache over I/O.
        let mut known = self.known.lock().unwrap_or_else(|e| e.into_inner());
        known.insert(at, skip);
        for (offset, skips) in path.into_iter().rev() {
            skip = skips[skip as usize];
            known.insert(offset, skip);
        }
        Ok(Some(skip as usize))
    }
}

pub struct Query {
    fold: Option<regex::bytes::Regex>,
    lower: bool,
    finder: Finder<'static>,
    enc: Enc,
}

#[derive(Default)]
struct Matches {
    first: Option<u64>,
    last: Option<u64>,
    count: u64,
}

// Lowercase only letters occupying a full character. A Big5 trail or
// the high byte of a UTF-16 unit may also look like an ASCII letter.
fn lowercase(enc: Enc, bytes: &mut [u8]) {
    if enc.unit() == 2 {
        let zero = usize::from(enc == Enc::Utf16Le);
        for pair in bytes.chunks_exact_mut(2) {
            if pair[zero] == 0 {
                pair[1 - zero].make_ascii_lowercase();
            }
        }
    } else if enc.mbcs() {
        let mut at = 0;
        while at < bytes.len() {
            let len = enc.char_len(&bytes[at..]).0;
            if len == 1 {
                bytes[at].make_ascii_lowercase();
            }
            at += len;
        }
    } else {
        bytes.make_ascii_lowercase();
    }
}

impl Query {
    /// `Err` carries a character the document's encoding cannot represent.
    /// Without `match_case`, only A-Z and a-z are treated as equal.
    pub fn new(text: &str, enc: Enc, match_case: bool) -> Result<Query, char> {
        let mut needle = enc.encode(text)?;
        let ignore_case = !match_case && text.bytes().any(|c| c.is_ascii_alphabetic());
        // Bound pattern expansion on the calling thread. A large query, or
        // any failed compilation, can use the same literal byte finder.
        let fold = if ignore_case && needle.len() <= 4096 {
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
            regex::bytes::Regex::new(&p).ok()
        } else {
            None
        };
        let lower = ignore_case && fold.is_none();
        if lower {
            lowercase(enc, &mut needle);
        }
        Ok(Query { finder: Finder::new(&needle).into_owned(), fold, lower, enc })
    }
    pub fn len(&self) -> u64 {
        self.finder.needle().len() as u64
    }
    pub fn is_empty(&self) -> bool {
        self.finder.needle().is_empty()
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
        if boundaries.stopped(cancel) {
            return Ok(());
        }
        if self.lower && !self.enc.mbcs() {
            lowercase(self.enc, buf);
        }
        let mut at = (start - base) as usize;
        let last = (end - base) as usize;
        // The latest known character start, moved forward only, so any content takes linear time.
        let mut boundary = None;
        let first_boundary = || -> io::Result<Option<usize>> {
            if base == 0 || anchor.is_some() {
                Ok(Some(0))
            } else if let Some(known) = self.enc.known_boundary(buf, (start - base) as usize) {
                Ok(Some(known))
            } else {
                Ok(boundaries.skip(snap, self.enc, start, cancel)?.map(|skip| (start - base) as usize + skip))
            }
        };
        // Keep the original multibyte sequence for alignment checks.
        let mut folded;
        let haystack = if self.lower && self.enc.mbcs() {
            let Some(from) = first_boundary()? else { return Ok(()) };
            boundary = Some(from);
            folded = buf.clone();
            lowercase(self.enc, &mut folded[from..]);
            folded.as_slice()
        } else {
            buf.as_slice()
        };
        let mut tries = 0u32;
        while at < last {
            let found = match (&self.fold, self.finder.needle()) {
                // Dense single-letter searches need only the two ASCII
                // spellings. Check every candidate's alignment below.
                (Some(_), [c]) if c.is_ascii_alphabetic() => {
                    memchr::memchr2(c.to_ascii_lowercase(), c.to_ascii_uppercase(), &buf[at..]).map(|i| at + i)
                }
                (Some(r), _) => r.find_at(buf, at).map(|m| m.start()),
                (None, _) => self.finder.find(&haystack[at..]).map(|i| at + i),
            };
            let Some(i) = found.filter(|&i| i < last) else { break };
            tries += 1;
            if tries.is_multiple_of(4096) && boundaries.stopped(cancel) {
                break;
            }
            // No need to resolve a long ambiguous prefix in a block without
            // any candidate matches.
            let aligned = if self.enc.mbcs() {
                let from = if let Some(known) = boundary {
                    known
                } else {
                    let Some(known) = first_boundary()? else { return Ok(()) };
                    known
                };
                let next = if from < i { self.enc.step_to(buf, from, i) } else { from };
                boundary = Some(next);
                next == i
            } else {
                // An encoded needle never starts with a UTF-8 continuation
                // or a low surrogate. Only UTF-16 byte alignment remains.
                self.enc.unit() == 1 || i.is_multiple_of(2)
            };
            if aligned {
                if !hit(base + i as u64) {
                    break;
                }
                at = i + self.finder.needle().len();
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
            let end = at.saturating_add(step.max(self.len())).min(snap.len());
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
        Ok(if cancel.load(Ordering::Relaxed) { None } else { found })
    }

    /// Greedy non-overlapping matches in file order. The last match can
    /// consume the beginning of the next block, even across several reads.
    fn matches(
        &self,
        snap: &Snapshot,
        range: Range<u64>,
        buf: &mut Vec<u8>,
        boundaries: &Boundaries,
        cancel: &AtomicBool,
    ) -> io::Result<Matches> {
        let mut hits = Matches::default();
        let mut at = range.start;
        while at < range.end && !boundaries.stopped(cancel) {
            let end = at.saturating_add(STEP.max(self.len())).min(range.end);
            self.scan(snap, at..end, buf, boundaries, cancel, &mut |i| {
                hits.first.get_or_insert(i);
                hits.last = Some(i);
                hits.count += 1;
                true
            })?;
            at = end.max(hits.last.map_or(0, |i| i + self.len()));
        }
        Ok(hits)
    }

    /// Last match starting before `before`, in the same non-overlapping
    /// sequence as a forward search from the start of the document.
    pub fn prev(&self, snap: &Snapshot, before: u64, cancel: &AtomicBool) -> io::Result<Option<u64>> {
        let mut end = before.min(snap.len());
        let mut buf = Vec::new();
        let boundaries = Boundaries::default();
        let mut step = 64 * 1024;
        let mut retry_to = None;
        while end > 0 && !self.is_empty() && !cancel.load(Ordering::Relaxed) {
            let start = end.saturating_sub(step.max(self.len()));
            let hits = self.matches(snap, start..end, &mut buf, &boundaries, cancel)?;
            if cancel.load(Ordering::Relaxed) {
                return Ok(None);
            }
            // A match before this block can only consume its first len-1
            // bytes. Until that prefix is clear, an earlier match might
            // change the phase of a whole run such as "aaaaa" for "aa".
            let mut overlaps = false;
            if let Some(first) = hits.first {
                let earlier = first.saturating_sub(self.len() - 1);
                if earlier < start {
                    self.scan(snap, earlier..start, &mut buf, &boundaries, cancel, &mut |_| {
                        overlaps = true;
                        false
                    })?;
                    if cancel.load(Ordering::Relaxed) {
                        return Ok(None);
                    }
                }
            }
            if overlaps {
                retry_to.get_or_insert(end);
            } else if let Some(to) = retry_to {
                let from = end.max(hits.last.map_or(0, |i| i + self.len()));
                let tail = self.matches(snap, from..to, &mut buf, &boundaries, cancel)?;
                return Ok(if cancel.load(Ordering::Relaxed) { None } else { tail.last.or(hits.last) });
            } else if hits.last.is_some() {
                return Ok(hits.last);
            }
            end = start;
            step = (step * 2).min(STEP);
        }
        Ok(None)
    }

    /// Number of non-overlapping matches. Each worker scans a contiguous
    /// range. Reconcile the summaries in file order, replaying a range only
    /// if the previous range consumed its first match.
    pub fn count(&self, snap: &Snapshot, threads: usize, cancel: &AtomicBool) -> io::Result<Option<u64>> {
        if self.is_empty() {
            return Ok(Some(0));
        }
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        if self.len() > snap.len() {
            return Ok(Some(0));
        }
        let boundaries = Boundaries::default();
        // Avoid multiplying a very large query buffer across workers.
        let workers = if self.len() > STEP { 1 } else { threads.max(1) as u64 };
        let width = snap.len().div_ceil(STEP).div_ceil(workers).saturating_mul(STEP);
        std::thread::scope(|scope| {
            // Stop the other ranges as soon as any worker fails, including
            // before the coordinator joins it. Keep the caller's cancellation
            // flag separate so the error still reaches the caller.
            let scan = |r: Range<u64>| {
                self.matches(snap, r, &mut Vec::new(), &boundaries, cancel)
                    .inspect_err(|_| boundaries.failed.store(true, Ordering::Relaxed))
            };
            let mut others = Vec::new();
            let mut start = width;
            while start < snap.len() {
                let end = start.saturating_add(width).min(snap.len());
                let worker = std::thread::Builder::new().spawn_scoped(scope, move || scan(start..end)).ok();
                others.push((start, end, worker));
                start = end;
            }
            let first = scan(0..width.min(snap.len()))?;
            let mut total = first.count;
            let mut next = first.last.map_or(0, |i| i + self.len());
            for (start, end, worker) in others {
                let mut hits = match worker {
                    Some(handle) => handle.join().unwrap()?,
                    None => scan(start.max(next)..end)?,
                };
                if cancel.load(Ordering::Relaxed) {
                    return Ok(None);
                }
                if hits.first.is_some_and(|i| i < next) {
                    hits = scan(next..end)?;
                }
                total += hits.count;
                if let Some(last) = hits.last {
                    next = last + self.len();
                }
            }
            Ok((!cancel.load(Ordering::Relaxed)).then_some(total))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::{support::TempFile, Source};
    use std::sync::Arc;

    #[test]
    fn boundary_cache_is_unlocked_during_a_reconnecting_read() {
        let path = TempFile::new("search-retry", &[0xa4; 64]);
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        let cache = Arc::new(Boundaries::default());
        let during_read = cache.clone();
        let src = Source::from_checked(&path, file, 64, Arc::new(|| {}), move |_| {
            assert!(during_read.known.try_lock().is_ok());
            true
        });
        let snap = Snapshot::from_source(src.clone(), Enc::Big5);
        assert_eq!(cache.skip(&snap, Enc::Big5, 33, &AtomicBool::new(false)).unwrap(), Some(1));
        assert_eq!(src.read_failures(), 1);
        assert_eq!(cache.known.lock().unwrap().get(&33), Some(&1));
    }
}
