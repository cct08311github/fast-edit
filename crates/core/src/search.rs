//! Plain-text search on raw bytes, over a snapshot, off the UI thread.
use crate::encoding::Enc;
use crate::tree::Snapshot;
use memchr::memmem::Finder;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const STEP: u64 = 4 * 1024 * 1024;
/// Bytes read before a step, enough to find where characters start in Big5.
const LEAD: u64 = 4096;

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
        start: u64,
        end: u64,
        buf: &mut Vec<u8>,
        cancel: &AtomicBool,
        hit: &mut dyn FnMut(u64) -> bool,
    ) -> io::Result<()> {
        let base = start.saturating_sub(LEAD) / 2 * 2;
        snap.read_into(base, (end + self.len() - 1).min(snap.len()), buf)?;
        let mut at = (start - base) as usize;
        let last = (end - base) as usize;
        // The latest known character start, moved forward only, so any content takes linear time.
        let mut start = if self.enc.mbcs() { self.enc.snap(buf, at) } else { 0 };
        let mut tries = 0u32;
        while at < last {
            let found = match &self.fold {
                Some(r) => r.find_at(buf, at).map(|m| m.start()),
                None => self.finder.find(&buf[at..]).map(|i| at + i),
            };
            let Some(i) = found.filter(|&i| i < last) else { break };
            tries += 1;
            if tries % 4096 == 0 && cancel.load(Ordering::Relaxed) {
                break;
            }
            if self.enc.mbcs() && start < i {
                start = self.enc.step_to(buf, start, i);
            }
            if if self.enc.mbcs() { start == i } else { self.enc.is_boundary(buf, i) } {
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
        // Start small so a nearby match is instant, then grow.
        let mut step = 64 * 1024;
        while at < snap.len() && !self.is_empty() && !cancel.load(Ordering::Relaxed) {
            let end = (at + step).min(snap.len());
            self.scan(snap, at, end, &mut buf, cancel, &mut |i| {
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
        let (mut end, mut buf, mut found) = (before, Vec::new(), None);
        let mut step = 64 * 1024;
        while end > 0 && !self.is_empty() && !cancel.load(Ordering::Relaxed) {
            let start = end.saturating_sub(step) / 2 * 2;
            self.scan(snap, start, end, &mut buf, cancel, &mut |i| {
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
        let work = || -> io::Result<()> {
            let mut buf = Vec::new();
            loop {
                let start = next.fetch_add(STEP, Ordering::Relaxed);
                if start >= snap.len() || cancel.load(Ordering::Relaxed) {
                    return Ok(());
                }
                let mut n = 0;
                self.scan(snap, start, (start + STEP).min(snap.len()), &mut buf, cancel, &mut |_| {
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
