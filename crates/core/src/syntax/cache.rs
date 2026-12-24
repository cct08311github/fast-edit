//! Saved states, so that any part of a large document can be coloured without
//! starting from the top.
use super::walk::{walk, LOOK_BYTES};
use super::{Lang, State};
use crate::source::Access;
use crate::tree::Snapshot;
use std::io;
use std::sync::atomic::AtomicBool;

/// Bytes between saved states, until there are too many of them.
const SPACING: u64 = 16 * 1024;
/// Saved states kept at most: a few megabytes.
pub const MAX_MARKS: usize = 32 * 1024;
/// How far [`Cache::state_at`] lexes from a saved state on the calling thread.
const NEAR: u64 = 256 * 1024;
/// How far back a guess starts.
const GUESS: u64 = 4096;
/// A state depends on this many bytes after it.
const MARGIN: u64 = LOOK_BYTES as u64 + 8;

#[derive(Clone, Copy)]
struct Mark {
    at: u64,
    state: State,
    /// Lexing from the mark before over the present text gives this state.
    chained: bool,
}

/// Where to start colouring.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Start {
    pub state: State,
    /// False for a guess, to be replaced once [`Cache::advance`] has got there.
    pub exact: bool,
}

/// The saved states of one document.
///
/// The owner keeps it, tells it about every change, and asks [`Cache::state_at`]
/// when drawing. To fill it in, give a [`Cache::fork`] to a background thread, call
/// [`Cache::advance`] there, and hand the result to [`Cache::absorb`].
#[derive(Clone)]
pub struct Cache {
    lang: Lang,
    version: u64,
    /// In order; the first is the start of the document.
    marks: Vec<Mark>,
    /// The marks before this index are known to be right.
    verified: usize,
    spacing: u64,
    limit: usize,
    /// The lowest offset changed since the last fork.
    changed: u64,
    forks: u64,
}

impl Cache {
    /// `version` is the document's revision.
    pub fn new(lang: Lang, version: u64) -> Cache {
        Cache::with_limits(lang, version, SPACING, MAX_MARKS)
    }
    /// A state every `spacing` bytes at first, and never more than `limit` of them.
    pub fn with_limits(lang: Lang, version: u64, spacing: u64, limit: usize) -> Cache {
        let first = Mark { at: 0, state: State::default(), chained: true };
        let (spacing, limit) = (spacing.max(64), limit.max(4));
        Cache { lang, version, marks: vec![first], verified: 1, spacing, limit, changed: u64::MAX, forks: 0 }
    }
    pub fn lang(&self) -> Lang {
        self.lang
    }
    /// The revision the saved states belong to.
    pub fn version(&self) -> u64 {
        self.version
    }
    /// Everything before this offset can be coloured exactly.
    pub fn verified_to(&self) -> u64 {
        self.marks[self.verified - 1].at
    }
    pub fn marks(&self) -> usize {
        self.marks.len()
    }

    /// The bytes `start..old_end` were replaced by `start..new_end`.
    pub fn edit(&mut self, version: u64, start: u64, old_end: u64, new_end: u64) {
        self.version = version;
        self.changed = self.changed.min(start);
        let keep = self.marks.partition_point(|m| m.at == 0 || m.at + MARGIN <= start);
        let after = keep + self.marks[keep..].partition_point(|m| m.at < old_end);
        self.marks.drain(keep..after);
        for m in &mut self.marks[keep..] {
            m.at = m.at - old_end + new_end;
        }
        if let Some(m) = self.marks.get_mut(keep) {
            m.chained = false;
        }
        self.recount(1);
    }
    /// The document changed in an unknown way.
    pub fn reset(&mut self, version: u64) {
        self.version = version;
        self.changed = 0;
        self.marks.truncate(1);
        self.verified = 1;
    }

    fn recount(&mut self, from: usize) {
        let from = from.min(self.marks.len());
        self.verified = from + self.marks[from..].iter().take_while(|m| m.chained).count();
    }

    /// Computes states until `upto` is covered. Blocks on the disk, so call it off
    /// the UI thread. Returns false if it was cancelled first; what was done stays.
    pub fn advance(&mut self, snap: &Snapshot, upto: u64, cancel: &AtomicBool) -> io::Result<bool> {
        let (len, upto) = (snap.len(), upto.min(snap.len()));
        let mut read = |a, b, out: &mut Vec<u8>| snap.read_into(a, b, out).map(|()| true);
        while self.verified_to() < upto {
            let last = self.verified - 1;
            let (from, state) = (self.marks[last].at, self.marks[last].state);
            let stale = self.marks.get(self.verified).map(|m| m.at);
            let to = stale.map_or(len, |s| s.min(len)).min(from + self.spacing);
            let Some((at, state)) = walk(self.lang, snap.enc, len, &mut read, from, state, to, cancel, None)? else {
                return Ok(false);
            };
            match stale {
                // The text from here on is as it was, so equal states settle the rest.
                Some(s) if at == s => {
                    let same = self.marks[self.verified].state == state;
                    self.marks[self.verified] = Mark { at, state, chained: true };
                    if !same {
                        if let Some(next) = self.marks.get_mut(self.verified + 1) {
                            next.chained = false;
                        }
                    }
                    self.recount(self.verified);
                }
                // Not on a character any more.
                Some(s) if at > s => {
                    self.marks.remove(self.verified);
                    if let Some(next) = self.marks.get_mut(self.verified) {
                        next.chained = false;
                    }
                }
                _ => {
                    self.marks.insert(self.verified, Mark { at, state, chained: true });
                    self.verified += 1;
                }
            }
            if self.marks.len() > self.limit {
                self.thin();
            }
        }
        Ok(true)
    }

    /// Drops every other mark and spaces new ones twice as far apart.
    fn thin(&mut self) {
        self.spacing *= 2;
        let mut chained = true;
        let mut i = 0;
        self.marks.retain_mut(|m| {
            let keep = i % 2 == 0;
            i += 1;
            chained &= m.chained;
            if keep {
                m.chained = chained;
                chained = true;
            }
            keep
        });
        self.recount(1);
    }

    /// The mark to start from for `off`, and whether it is right.
    fn mark_before(&self, off: u64) -> (u64, State, bool) {
        let i = self.marks.partition_point(|m| m.at <= off) - 1;
        (self.marks[i].at, self.marks[i].state, i < self.verified)
    }

    /// The nearest mark at or before `off` that is known to be right.
    pub(super) fn verified_before(&self, off: u64) -> (usize, u64, State) {
        let i = self.marks[..self.verified].partition_point(|m| m.at <= off) - 1;
        (i, self.marks[i].at, self.marks[i].state)
    }
    pub(super) fn mark(&self, i: usize) -> (u64, State) {
        (self.marks[i].at, self.marks[i].state)
    }
    pub(super) fn spacing(&self) -> u64 {
        self.spacing
    }

    /// The state at `off`, the start of a row. `None` if `access` is `Cached` and the
    /// text needed is not loaded yet.
    pub fn state_at(&self, snap: &Snapshot, off: u64, access: Access) -> Option<Start> {
        let off = off.min(snap.len());
        let mut read = |a, b, out: &mut Vec<u8>| {
            Ok(snap.read(a, b, access).map(|bytes| *out = bytes).is_some())
        };
        let (mut from, mut state, mut exact) = self.mark_before(off);
        if off - from > NEAR {
            // Guess that a line a little further up starts outside of everything.
            let back = (off - GUESS) / snap.enc.unit() as u64 * snap.enc.unit() as u64;
            let bytes = snap.read(back, off, access)?;
            from = back + snap.enc.after_nth_newline(&bytes, 1).map_or(0, |n| n as u64);
            (state, exact) = (State::default(), false);
        }
        let never = AtomicBool::new(false);
        let (_, state) = walk(self.lang, snap.enc, snap.len(), &mut read, from, state, off, &never, None).ok()??;
        Some(Start { state, exact })
    }

    /// A copy to be advanced elsewhere. Only the latest one is taken back.
    pub fn fork(&mut self) -> Cache {
        self.changed = u64::MAX;
        self.forks += 1;
        self.clone()
    }

    /// Takes over what a fork computed. If the document changed meanwhile, only the
    /// part before the first change is used; returns false then.
    pub fn absorb(&mut self, done: Cache) -> bool {
        if done.forks != self.forks || done.lang != self.lang {
            return false;
        }
        if self.changed == u64::MAX && done.version == self.version {
            *self = done;
            return true;
        }
        let good = done.marks[..done.verified].partition_point(|m| m.at + MARGIN <= self.changed);
        if good > 0 && done.marks[good - 1].at > self.verified_to() {
            let last = done.marks[good - 1].at;
            let tail = self.marks.partition_point(|m| m.at <= last);
            let mut marks = done.marks[..good].to_vec();
            marks.extend_from_slice(&self.marks[tail..]);
            if let Some(m) = marks.get_mut(good) {
                m.chained = false;
            }
            self.marks = marks;
            self.spacing = done.spacing;
            self.recount(1);
        }
        false
    }
}
