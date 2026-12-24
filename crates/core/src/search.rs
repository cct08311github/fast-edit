//! Plain-text search on raw bytes, over a snapshot, off the UI thread.
use crate::encoding::Enc;
use crate::folding::Pattern;
use crate::tree::Snapshot;
use memchr::memmem::Finder;
use std::io;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const STEP: u64 = 4 * 1024 * 1024;
/// Bytes read before a step, enough to find where characters start in Big5.
const LEAD: u64 = 4096;

enum Kind {
    Exact(Finder<'static>),
    AsciiCase(regex::bytes::Regex),
    Folded(Pattern),
}

pub struct Query {
    kind: Kind,
    /// Bytes of the longest possible match; zero for an empty text.
    max_len: usize,
    enc: Enc,
}

impl Query {
    /// `Err` carries a character the document's encoding cannot represent.
    /// Without `match_case`, only A-Z and a-z are treated as equal.
    pub fn new(text: &str, enc: Enc, match_case: bool) -> Result<Query, char> {
        let needle = enc.encode(text)?;
        let regex = (!match_case && text.bytes().any(|c| c.is_ascii_alphabetic())).then(|| {
            // Fold only bytes that are whole ASCII characters: a Big5 trail byte can look like a letter.
            let mut p = String::from("(?s-u)");
            let mut i = 0;
            while i < needle.len() {
                let n = enc.char_len(&needle[i..]).0;
                let ch = &needle[i..i + n];
                let letter = ch.iter().find(|c| c.is_ascii_alphabetic());
                let single = n == 1 || enc.unit() == 2 && ch.contains(&0);
                for &c in ch {
                    if single && Some(&c) == letter {
                        p += &format!("[{}{}]", c.to_ascii_lowercase() as char, c.to_ascii_uppercase() as char);
                    } else {
                        p += &format!("\\x{c:02X}");
                    }
                }
                i += n;
            }
            regex::bytes::Regex::new(&p).expect("escaped pattern")
        });
        let max_len = needle.len();
        let kind = match regex {
            Some(r) => Kind::AsciiCase(r),
            None => Kind::Exact(Finder::new(&needle).into_owned()),
        };
        Ok(Query { kind, max_len, enc })
    }

    /// Finds with the classes of [`crate::folding`]: Traditional and Simplified, full and half width,
    /// upper and lower case are the same, so a match may be longer or shorter in bytes than `text`.
    /// `Err` carries a character for which the encoding has nothing of its class.
    pub fn folded(text: &str, enc: Enc) -> Result<Query, char> {
        let p = Pattern::new(text, enc)?;
        Ok(Query { max_len: p.max_len, kind: Kind::Folded(p), enc })
    }

    pub fn is_empty(&self) -> bool {
        self.max_len == 0
    }

    /// Calls `hit` for each match starting in `[start, end)`; it returns false to stop.
    /// Matches do not overlap.
    fn scan(
        &self,
        snap: &Snapshot,
        start: u64,
        end: u64,
        buf: &mut Vec<u8>,
        cancel: &AtomicBool,
        hit: &mut dyn FnMut(Range<u64>) -> bool,
    ) -> io::Result<()> {
        let base = start.saturating_sub(LEAD) / 2 * 2;
        // Four more, so that no character in or next to a match is cut and read as something else.
        snap.read_into(base, (end + self.max_len as u64 + 4).min(snap.len()), buf)?;
        let mut at = (start - base) as usize;
        let last = (end - base) as usize;
        // The latest known character start, moved forward only, so any content takes linear time.
        let mut start = if self.enc.mbcs() { self.enc.snap(buf, at) } else { 0 };
        let mut tries = 0u32;
        while at < last {
            let found = match &self.kind {
                Kind::Exact(f) => f.find(&buf[at..]).map(|i| at + i..at + i + f.needle().len()),
                Kind::AsciiCase(r) => r.find_at(buf, at).map(|m| m.range()),
                Kind::Folded(p) => p.find(buf, at, last, |i| {
                    if self.enc.mbcs() {
                        if start < i {
                            start = self.enc.step_to(buf, start, i);
                        }
                        start
                    } else {
                        i.next_multiple_of(self.enc.unit())
                    }
                }),
            };
            let Some(Range { start: i, end: after }) = found.filter(|m| m.start < last) else { break };
            tries += 1;
            if tries % 4096 == 0 && cancel.load(Ordering::Relaxed) {
                break;
            }
            if self.enc.mbcs() && start < i {
                start = self.enc.step_to(buf, start, i);
            }
            if if self.enc.mbcs() { start == i } else { self.enc.is_boundary(buf, i) } {
                if !hit(base + i as u64..base + after as u64) {
                    break;
                }
                at = after;
            } else {
                at = i + 1;
            }
        }
        Ok(())
    }

    /// First match starting at or after `from`, without wrapping: the bytes it takes.
    pub fn next(&self, snap: &Snapshot, from: u64, cancel: &AtomicBool) -> io::Result<Option<Range<u64>>> {
        let (mut at, mut buf, mut found) = (from, Vec::new(), None);
        // Start small so a nearby match is instant, then grow.
        let mut step = 64 * 1024;
        while at < snap.len() && !self.is_empty() && !cancel.load(Ordering::Relaxed) {
            let end = (at + step).min(snap.len());
            self.scan(snap, at, end, &mut buf, cancel, &mut |m| {
                found = Some(m);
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
    pub fn prev(&self, snap: &Snapshot, before: u64, cancel: &AtomicBool) -> io::Result<Option<Range<u64>>> {
        let (mut end, mut buf, mut found) = (before, Vec::new(), None);
        let mut step = 64 * 1024;
        while end > 0 && !self.is_empty() && !cancel.load(Ordering::Relaxed) {
            let start = end.saturating_sub(step) / 2 * 2;
            self.scan(snap, start, end, &mut buf, cancel, &mut |m| {
                found = Some(m);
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
        let next = AtomicU64::new(0);
        let work = || -> io::Result<Vec<Part>> {
            let (mut buf, mut parts) = (Vec::new(), Vec::new());
            loop {
                let start = next.fetch_add(STEP, Ordering::Relaxed);
                if start >= snap.len() || cancel.load(Ordering::Relaxed) {
                    return Ok(parts);
                }
                parts.extend(self.part(snap, start, (start + STEP).min(snap.len()), &mut buf, cancel)?);
            }
        };
        let mut parts = std::thread::scope(|s| {
            let others: Vec<_> = (1..threads.max(1)).filter_map(|_| std::thread::Builder::new().spawn_scoped(s, work).ok()).collect();
            let first = work();
            others.into_iter().map(|h| h.join().unwrap()).fold(first, |a, b| {
                let (mut a, b) = (a?, b?);
                a.extend(b);
                Ok::<_, io::Error>(a)
            })
        })?;
        parts.sort_unstable_by_key(|p| p.first);
        // A match may run into the next part and overlap what was found there: that part is read again,
        // from where the match ends, so that the number is that of finding one after another.
        let (mut total, mut after, mut buf) = (0, 0, Vec::new());
        for mut p in parts {
            if p.first < after {
                let end = (p.first / STEP * STEP + STEP).min(snap.len());
                match self.part(snap, after, end, &mut buf, cancel)? {
                    Some(again) => p = again,
                    None => continue,
                }
            }
            total += p.matches;
            after = p.after;
        }
        Ok((!cancel.load(Ordering::Relaxed)).then_some(total))
    }

    fn part(&self, snap: &Snapshot, start: u64, end: u64, buf: &mut Vec<u8>, cancel: &AtomicBool) -> io::Result<Option<Part>> {
        let mut found: Option<Part> = None;
        if start < end {
            self.scan(snap, start, end, buf, cancel, &mut |m| {
                let p = found.get_or_insert(Part { first: m.start, after: 0, matches: 0 });
                p.matches += 1;
                p.after = m.end;
                true
            })?;
        }
        Ok(found)
    }
}

/// The matches of one step of `count`.
struct Part {
    first: u64,
    after: u64,
    matches: u64,
}
