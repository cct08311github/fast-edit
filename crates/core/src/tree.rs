//! An immutable piece tree. Every edit makes a new root that shares almost all
//! nodes with the old one, so undo and background snapshots cost next to nothing.
use crate::encoding::{Enc, Eol};
use crate::source::{Access, CharacterMap, Source};
use std::cell::Cell;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Clone)]
enum Text {
    File(Arc<Source>),
    // The original line ending may still be unknown when the edit is made.
    Added(Arc<[u8]>, Option<bool>, Option<Arc<CharacterMap>>),
}

impl Text {
    fn added(bytes: Arc<[u8]>, cr: Option<bool>, enc: Enc) -> Self {
        let map = CharacterMap::from_bytes(&bytes, enc).map(Arc::new);
        Self::Added(bytes, cr, map)
    }

    fn retained(&self) -> u64 {
        match self {
            Self::File(_) => 0,
            Self::Added(bytes, _, map) => {
                bytes.len() as u64 + map.as_ref().map_or(0, |m| m.retained_bound() + 2 * size_of::<usize>() as u64)
            }
        }
    }
}

#[derive(Clone)]
struct Piece {
    text: Text,
    off: u64,
    len: u64,
    /// `None` until the file's line index is ready.
    newlines: Option<u64>,
}

pub(crate) struct Node {
    left: Link,
    right: Link,
    piece: Piece,
    prio: u64,
    len: u64,
    /// Count a removed subtree without visiting all its pieces.
    pieces: u64,
    /// An added piece can keep its whole backing allocation alive. File
    /// ranges only point into an existing source, however long they are.
    added: u64,
    newlines: Option<u64>,
}
pub(crate) type Link = Option<Arc<Node>>;

fn len(n: &Link) -> u64 {
    n.as_ref().map_or(0, |n| n.len)
}
fn pieces(n: &Link) -> u64 {
    n.as_ref().map_or(0, |n| n.pieces)
}
fn added(n: &Link) -> u64 {
    n.as_ref().map_or(0, |n| n.added)
}
fn newlines(n: &Link) -> Option<u64> {
    n.as_ref().map_or(Some(0), |n| n.newlines)
}
fn rand() -> u64 {
    thread_local!(static S: Cell<u64> = const { Cell::new(0x9E37_79B9_7F4A_7C15) });
    S.with(|s| {
        let mut x = s.get();
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        s.set(x);
        x
    })
}
fn node(left: Link, piece: Piece, right: Link, prio: u64) -> Link {
    let total = len(&left) + piece.len + len(&right);
    let pieces = pieces(&left) + 1 + pieces(&right);
    let backing = piece.text.retained();
    let added = added(&left).saturating_add(backing).saturating_add(added(&right));
    let nl = (|| Some(newlines(&left)? + piece.newlines? + newlines(&right)?))();
    Some(Arc::new(Node { left, right, piece, prio, len: total, pieces, added, newlines: nl }))
}
fn join(a: Link, b: Link, copied: &mut u64) -> Link {
    if a.is_some() && b.is_some() {
        *copied += 1;
    }
    match (a, b) {
        (None, x) | (x, None) => x,
        (Some(a), Some(b)) if a.prio >= b.prio => {
            node(a.left.clone(), a.piece.clone(), join(a.right.clone(), Some(b), copied), a.prio)
        }
        (a, Some(b)) => node(join(a, b.left.clone(), copied), b.piece.clone(), b.right.clone(), b.prio),
    }
}
fn split(n: &Link, at: u64, enc: Enc, copied: &mut u64) -> (Link, Link) {
    let Some(n) = n else { return (None, None) };
    *copied += 1;
    let l = len(&n.left);
    if at <= l {
        let (a, b) = split(&n.left, at, enc, copied);
        (a, node(b, n.piece.clone(), n.right.clone(), n.prio))
    } else if at >= l + n.piece.len {
        let (a, b) = split(&n.right, at - l - n.piece.len, enc, copied);
        (node(n.left.clone(), n.piece.clone(), a, n.prio), b)
    } else {
        let (a, b) = n.piece.split(at - l, enc);
        (node(n.left.clone(), a, None, n.prio), node(None, b, n.right.clone(), n.prio))
    }
}

/// Estimate the storage of an edit in either direction. Inserted and removed
/// bytes accumulate, as do changes in piece count. Typing in one undo step
/// repeatedly replaces the same paths and short prefix, so keep their peak.
#[derive(Default)]
pub(crate) struct EditCost {
    changed: u64,
    copied: u64,
}

impl EditCost {
    /// The current document is live in either direction. Charge the
    /// larger retained side, never the on-disk length of a paged source.
    pub(crate) fn conversion(before: &Snapshot, after: &Snapshot) -> Self {
        fn retained(s: &Snapshot) -> u64 {
            let base = s.base().map_or(0, |source| source.retained_bound());
            let nodes = pieces(&s.root).saturating_mul((size_of::<Node>() + 2 * size_of::<usize>()) as u64);
            base.saturating_add(nodes).saturating_add(s.added_bound)
        }
        Self { changed: retained(before).max(retained(after)), copied: 0 }
    }

    pub(crate) fn bytes(&self) -> u64 {
        self.changed.saturating_add(self.copied)
    }
    /// Distant ranges in a batch can copy disjoint tree paths.
    pub(crate) fn accumulate(&mut self, next: Self) {
        self.changed = self.changed.saturating_add(next.changed);
        self.copied = self.copied.saturating_add(next.copied);
    }
    pub(crate) fn extend(&mut self, next: Self) {
        self.changed = self.changed.saturating_add(next.changed);
        self.copied = self.copied.max(next.copied);
    }
}

impl Piece {
    /// Runs on the UI thread as part of an edit: a count whose page is not cached
    /// stays unknown until `Snapshot::resolve`.
    fn split(&self, k: u64, enc: Enc) -> (Piece, Piece) {
        let left = self.newlines.and_then(|_| self.newlines_in(k, enc, Access::Cached));
        let mk = |off, len, newlines| Piece { text: self.text.clone(), off, len, newlines };
        let right = left.and_then(|l| self.newlines?.checked_sub(l));
        (mk(self.off, k, left), mk(self.off + k, self.len - k, right))
    }
    /// Newlines in the first `k` bytes.
    fn newlines_in(&self, k: u64, enc: Enc, access: Access) -> Option<u64> {
        if k == 0 {
            return Some(0);
        }
        match &self.text {
            Text::File(s) => {
                // Not a number when the file was changed under us after it was counted.
                s.newlines_before(self.off + k, enc, access)?.checked_sub(s.newlines_before(self.off, enc, access)?)
            }
            Text::Added(b, cr, _) => Some(enc.count_breaks(&b[self.off as usize..(self.off + k) as usize], (*cr)?)),
        }
    }
    fn after_newline(&self, n: u64, enc: Enc, access: Access) -> Option<u64> {
        match &self.text {
            Text::File(s) => {
                let base = s.newlines_before(self.off, enc, access)?;
                Some(s.after_newline(base + n, enc, access)?.checked_sub(self.off)?.min(self.len))
            }
            Text::Added(b, cr, _) => {
                enc.after_nth_break(&b[self.off as usize..(self.off + self.len) as usize], n, (*cr)?).map(|i| i as u64)
            }
        }
    }
}

/// Properties of a conversion that cannot always be inferred from the
/// new bytes, e.g. the preferred line ending in a one-line document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    pub start: u64,
    pub eol: Eol,
}

/// A frozen view of the document. Cheap to clone and safe to send to other threads.
#[derive(Clone)]
pub struct Snapshot {
    pub(crate) root: Link,
    pub enc: Enc,
    /// A conversion can be undone even after editing all its original
    /// bytes away. Backups must also use this revision's exact base.
    pub(crate) base: Option<Arc<Source>>,
    pub(crate) format: Option<Format>,
    /// Upper bound on distinct added buffers. Splitting an existing piece
    /// creates references but cannot itself increase that bound.
    added_bound: u64,
}

/// Borrow just the live part of each buffer. A backup never includes deleted bytes.
pub(crate) enum Part<'a> {
    File(&'a Arc<Source>, u64, u64),
    Added(&'a [u8]),
}

impl Snapshot {
    pub fn base(&self) -> Option<&Arc<Source>> {
        self.base.as_ref()
    }

    pub fn format(&self) -> Option<Format> {
        self.format
    }

    /// Only the original leading bytes can be a signature. An edit may
    /// expose U+FEFF in the text or insert one before the first character.
    pub fn signature(&self) -> Option<u64> {
        if self.format.is_some_and(|f| f.start == 0) {
            return Some(0);
        }
        match self.parts().next() {
            Some(Part::File(src, 0, n)) => {
                let size = self.enc.bom(&src.index()?.head) as u64;
                Some(if n >= size { size } else { 0 })
            }
            _ => Some(0),
        }
    }

    fn cr_mode(&self) -> Option<bool> {
        match (self.format, self.base()) {
            (Some(f), _) => Some(f.eol == Eol::Cr),
            (None, Some(src)) if !src.is_empty() => src.index().map(|ix| ix.cr_only),
            _ => Some(false),
        }
    }

    pub fn cr_only(&self) -> bool {
        self.cr_mode().unwrap_or(false)
    }

    pub(crate) fn parts(&self) -> impl Iterator<Item = Part<'_>> {
        let mut stack = Vec::new();
        let mut next = self.root.as_deref();
        std::iter::from_fn(move || {
            while let Some(n) = next {
                stack.push(n);
                next = n.left.as_deref();
            }
            let n = stack.pop()?;
            next = n.right.as_deref();
            let Piece { text, off, len, .. } = &n.piece;
            Some(match text {
                Text::File(src) => Part::File(src, *off, *len),
                Text::Added(b, ..) => Part::Added(&b[*off as usize..(*off + *len) as usize]),
            })
        })
    }

    /// Reinterpreting an original byte source is safe only when it is the
    /// whole document. A restored delta can be clean with revision zero.
    pub fn is_whole_source(&self, source: &Source) -> bool {
        let mut parts = self.parts();
        match parts.next() {
            None => source.is_empty(),
            Some(Part::File(s, 0, n)) => std::ptr::eq(s.as_ref(), source) && n == source.len() && parts.next().is_none(),
            _ => false,
        }
    }

    pub(crate) fn empty(enc: Enc) -> Self {
        Self { root: None, enc, base: None, format: None, added_bound: 0 }
    }

    /// Append a checked, nonempty range without creating undo states.
    pub(crate) fn append_part(&mut self, part: Part<'_>) -> io::Result<()> {
        let (text, off, len) = match part {
            Part::File(src, off, len) => (Text::File(src.clone()), off, len),
            Part::Added(b) => (Text::added(b.into(), self.cr_mode(), self.enc), 0, b.len() as u64),
        };
        let mut piece = Piece { text, off, len, newlines: None };
        // Many short ranges can share one page. Count each directly rather
        // than scanning the prefix of that page again for every endpoint.
        let page = crate::source::PAGE as u64;
        piece.newlines = match &piece.text {
            Text::File(src) if off / page == (off + len - 1) / page => {
                src.chunk(off, Access::Block).map(|c| self.enc.count_breaks(&c[..len as usize], self.cr_only()))
            }
            _ => piece.newlines_in(len, self.enc, Access::Block),
        };
        if piece.newlines.is_none() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.root = join(self.root.take(), node(None, piece, None, rand()), &mut 0);
        self.added_bound = added(&self.root);
        Ok(())
    }

    pub fn from_source(src: Arc<Source>, enc: Enc) -> Snapshot {
        let (len, newlines) = (src.len(), src.index().map(|i| i.total));
        let root = if len == 0 {
            None
        } else {
            node(None, Piece { text: Text::File(src.clone()), off: 0, len, newlines }, None, rand())
        };
        Snapshot { root, enc, base: Some(src), format: None, added_bound: 0 }
    }
    pub fn len(&self) -> u64 {
        len(&self.root)
    }
    pub fn is_empty(&self) -> bool {
        self.root.is_none()
    }
    pub fn newlines(&self) -> Option<u64> {
        newlines(&self.root)
    }
    pub(crate) fn same_source(&self, other: &Snapshot) -> bool {
        self.enc == other.enc && self.format == other.format && match (&self.base, &other.base) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (a, b) => a.is_none() && b.is_none(),
        }
    }

    pub fn same_as(&self, other: &Snapshot) -> bool {
        self.same_source(other) && match (&self.root, &other.root) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (a, b) => a.is_none() && b.is_none(),
        }
    }

    pub(crate) fn replace(&self, start: u64, end: u64, text: &[u8]) -> (Snapshot, EditCost) {
        let mut copied = 0;
        let (a, rest) = split(&self.root, start, self.enc, &mut copied);
        let (_, b) = split(&rest, end - start, self.enc, &mut copied);
        let (a, bytes) = match (text.is_empty(), last_added(&a)) {
            // Keep typing in one small piece instead of one piece per key.
            (false, Some(prev)) if prev.len() + text.len() <= 1024 => {
                let joined: Vec<u8> = [prev, text].concat();
                (split(&a, len(&a) - prev.len() as u64, self.enc, &mut copied).0, joined)
            }
            _ => (a, text.to_vec()),
        };
        let allocated = bytes.len() as u64;
        let prefix = allocated - text.len() as u64;
        let mid = if bytes.is_empty() {
            None
        } else {
            let cr = self.cr_mode();
            let newlines = cr.map(|mode| self.enc.count_breaks(&bytes, mode));
            let text = Text::added(bytes.into(), cr, self.enc);
            node(None, Piece { text, off: 0, len: allocated, newlines }, None, rand())
        };
        let retained = added(&mid);
        let root = join(join(a, mid, &mut copied), b, &mut copied);
        const ARC: u64 = 2 * size_of::<usize>() as u64;
        const NODE: u64 = size_of::<Node>() as u64 + ARC;
        let delta = pieces(&self.root).abs_diff(pieces(&root));
        // Charge buffers disappearing from the current tree. Several pieces
        // may share a buffer, so cap the estimate by the previous bound. A
        // coalesced prefix is already charged with the copied path below.
        let kept = added(&root) - retained;
        let lost = added(&self.root).saturating_sub(kept).min(self.added_bound);
        let added_bound = kept.min(self.added_bound).saturating_add(retained);
        let cost = EditCost {
            changed: lost
                .saturating_sub(prefix)
                .saturating_add(retained - prefix)
                .saturating_add(delta.saturating_mul(NODE + ARC)),
            copied: copied.saturating_mul(NODE).saturating_add(prefix + ARC),
        };
        (Snapshot { root, enc: self.enc, base: self.base.clone(), format: self.format, added_bound }, cost)
    }

    /// Fills in line counts that were unknown while the index was being built,
    /// or that an edit could not take from cached pages. Reads the disk: for
    /// background work, whose result goes to `Document::counted`.
    pub fn resolve(&self, cancel: &AtomicBool) -> io::Result<Snapshot> {
        fn go(n: &Link, enc: Enc, cr: Option<bool>, cancel: &AtomicBool) -> io::Result<Link> {
            let Some(x) = n else { return Ok(None) };
            if x.newlines.is_some() {
                return Ok(n.clone());
            }
            if cancel.load(Ordering::Relaxed) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let mut p = x.piece.clone();
            if p.newlines.is_none() {
                if let Text::Added(_, mode, _) = &mut p.text {
                    *mode = cr;
                }
                p.newlines = p.newlines_in(p.len, enc, Access::Block);
                if p.newlines.is_none() {
                    return Err(io::Error::other("無法讀取檔案以計算行號"));
                }
            }
            Ok(node(go(&x.left, enc, cr, cancel)?, p, go(&x.right, enc, cr, cancel)?, x.prio))
        }
        Ok(Snapshot { root: go(&self.root, self.enc, self.cr_mode(), cancel)?, ..self.clone() })
    }

    fn visit<E>(
        &self,
        start: u64,
        end: u64,
        f: &mut impl FnMut(&Source, u64, u64) -> Result<(), E>,
        g: &mut impl FnMut(&[u8]) -> Result<(), E>,
    ) -> Result<(), E> {
        fn go<E>(
            n: &Link,
            s: u64,
            e: u64,
            f: &mut impl FnMut(&Source, u64, u64) -> Result<(), E>,
            g: &mut impl FnMut(&[u8]) -> Result<(), E>,
        ) -> Result<(), E> {
            let Some(n) = n else { return Ok(()) };
            let l = len(&n.left);
            if s < l {
                go(&n.left, s, e.min(l), f, g)?;
            }
            let (a, b) = (s.max(l), e.min(l + n.piece.len));
            if a < b {
                let off = n.piece.off + a - l;
                match &n.piece.text {
                    Text::File(src) => f(src, off, b - a)?,
                    Text::Added(t, ..) => g(&t[off as usize..(off + b - a) as usize])?,
                }
            }
            let r = l + n.piece.len;
            if e > r {
                go(&n.right, s.saturating_sub(r), e - r, f, g)?;
            }
            Ok(())
        }
        if start >= end { Ok(()) } else { go(&self.root, start, end.min(self.len()), f, g) }
    }

    /// `[start, end)` from the page cache, or `None` if a page is missing (it is then requested).
    pub fn read(&self, start: u64, end: u64, access: Access) -> Option<Vec<u8>> {
        let out = std::cell::RefCell::new(Vec::with_capacity(end.min(self.len()).saturating_sub(start) as usize));
        // Visit everything even after a miss, so all missing pages are requested together.
        let mut missing = false;
        let _ = self.visit::<()>(
            start,
            end,
            &mut |src, mut off, mut n| {
                while n > 0 {
                    let Some(c) = src.chunk(off, access) else {
                        missing = true;
                        let skip = (crate::source::PAGE as u64 - off % crate::source::PAGE as u64).min(n);
                        off += skip;
                        n -= skip;
                        continue;
                    };
                    let take = c.len().min(n as usize);
                    out.borrow_mut().extend_from_slice(&c[..take]);
                    off += take as u64;
                    n -= take as u64;
                }
                Ok(())
            },
            &mut |b| {
                out.borrow_mut().extend_from_slice(b);
                Ok(())
            },
        );
        (!missing).then(|| out.into_inner())
    }

    /// Blocking read for background work. Does not disturb the page cache.
    pub fn read_into(&self, start: u64, end: u64, out: &mut Vec<u8>) -> io::Result<()> {
        out.clear();
        let out = std::cell::RefCell::new(out);
        self.visit(
            start,
            end,
            &mut |src, off, n| {
                let mut o = out.borrow_mut();
                let at = o.len();
                o.resize(at + n as usize, 0);
                src.read_at(off, &mut o[at..])
            },
            &mut |b| {
                out.borrow_mut().extend_from_slice(b);
                Ok(())
            },
        )
    }

    /// An exact character start in the same piece, for ambiguous display
    /// cuts. Splits and joins of editable text are on character boundaries.
    pub(crate) fn character_anchor(&self, at: u64) -> Option<u64> {
        let (mut node, mut start) = (self.root.as_deref(), 0);
        while let Some(n) = node {
            let left = start + len(&n.left);
            let end = left + n.piece.len;
            if at < left {
                node = n.left.as_deref();
            } else if at >= end {
                start = end;
                node = n.right.as_deref();
            } else {
                let offset = n.piece.off + (at - left);
                let anchor = match &n.piece.text {
                    Text::File(src) => src.character_anchor(self.enc, offset)?,
                    Text::Added(_, _, Some(map)) => map.anchor(self.enc, offset)?,
                    Text::Added(_, _, None) => 0,
                };
                return Some(left + anchor.saturating_sub(n.piece.off));
            }
        }
        (at == self.len()).then_some(at)
    }

    /// Zero-based line containing `off`.
    pub fn line_of(&self, off: u64, access: Access) -> Option<u64> {
        let (mut n, mut at, mut lines) = (&self.root, off, 0);
        while let Some(x) = n {
            let l = len(&x.left);
            if at < l {
                n = &x.left;
                continue;
            }
            lines += newlines(&x.left)?;
            at -= l;
            if at < x.piece.len {
                return Some(lines + x.piece.newlines_in(at, self.enc, access)?);
            }
            lines += x.piece.newlines?;
            at -= x.piece.len;
            n = &x.right;
        }
        Some(lines)
    }

    /// Offset where zero-based `line` starts. `None` if it does not exist or is not loaded.
    pub fn line_start(&self, line: u64, access: Access) -> Option<u64> {
        if line == 0 {
            return Some(0);
        }
        let (mut n, mut want, mut at) = (&self.root, line, 0);
        while let Some(x) = n {
            let l = newlines(&x.left)?;
            if want <= l {
                n = &x.left;
                continue;
            }
            want -= l;
            at += len(&x.left);
            let p = x.piece.newlines?;
            if want <= p {
                return Some(at + x.piece.after_newline(want, self.enc, access)?);
            }
            want -= p;
            at += x.piece.len;
            n = &x.right;
        }
        None
    }
}

/// The text of the last piece, if it was typed.
fn last_added(n: &Link) -> Option<&[u8]> {
    let mut n = n.as_ref()?;
    while let Some(r) = &n.right {
        n = r;
    }
    match &n.piece.text {
        Text::Added(b, ..) => Some(&b[n.piece.off as usize..(n.piece.off + n.piece.len) as usize]),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_is_part_of_the_identity_even_without_a_base_or_with_a_shared_root() {
        let empty = Snapshot::empty(Enc::Utf8);
        let text = empty.replace(0, 0, b"abc").0;
        for snap in [empty, text] {
            let mut other = snap.clone();
            other.format = Some(Format { start: 0, eol: Eol::Cr });
            assert!(!snap.same_as(&other));
            other.format = None;
            other.enc = Enc::Utf16Le;
            assert!(!snap.same_as(&other));
        }
    }
}
