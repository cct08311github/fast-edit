//! An immutable piece tree. Every edit makes a new root that shares almost all
//! nodes with the old one, so undo and background snapshots cost next to nothing.
use crate::encoding::{Enc, Eol};
use crate::source::{Access, CharacterMap, Source};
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
    height: u32,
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
fn height(n: &Link) -> u32 {
    n.as_ref().map_or(0, |n| n.height)
}
fn node(left: Link, piece: Piece, right: Link) -> Link {
    debug_assert!(height(&left).abs_diff(height(&right)) <= 1);
    let height = 1 + height(&left).max(height(&right));
    let total = len(&left) + piece.len + len(&right);
    let pieces = pieces(&left) + 1 + pieces(&right);
    let backing = piece.text.retained();
    let added = added(&left).saturating_add(backing).saturating_add(added(&right));
    let nl = (|| Some(newlines(&left)? + piece.newlines? + newlines(&right)?))();
    Some(Arc::new(Node { left, right, piece, height, len: total, pieces, added, newlines: nl }))
}

// Persistent AVL rotations. One child grew or shrank by at most one.
// The caller charged for the parent. Charge the other rebuilt nodes here.
fn balance(left: Link, piece: Piece, right: Link, copied: &mut u64) -> Link {
    let (l, r) = (height(&left), height(&right));
    debug_assert!(l.abs_diff(r) <= 2);
    if l > r + 1 {
        let a = left.as_deref().unwrap();
        *copied += 1;
        if height(&a.left) >= height(&a.right) {
            return node(a.left.clone(), a.piece.clone(), node(a.right.clone(), piece, right));
        }
        let b = a.right.as_deref().unwrap();
        *copied += 1;
        return node(
            node(a.left.clone(), a.piece.clone(), b.left.clone()),
            b.piece.clone(),
            node(b.right.clone(), piece, right),
        );
    }
    if r > l + 1 {
        let a = right.as_deref().unwrap();
        *copied += 1;
        if height(&a.right) >= height(&a.left) {
            return node(node(left, piece, a.left.clone()), a.piece.clone(), a.right.clone());
        }
        let b = a.left.as_deref().unwrap();
        *copied += 1;
        return node(
            node(left, piece, b.left.clone()),
            b.piece.clone(),
            node(b.right.clone(), a.piece.clone(), a.right.clone()),
        );
    }
    node(left, piece, right)
}

// A split may leave arbitrarily different heights. Descend only the
// taller spine, inserting the middle piece at a compatible height.
fn around(left: Link, piece: Piece, right: Link, copied: &mut u64) -> Link {
    let (l, r) = (height(&left), height(&right));
    if l > r + 1 {
        let a = left.as_deref().unwrap();
        *copied += 1;
        let child = around(a.right.clone(), piece, right, copied);
        balance(a.left.clone(), a.piece.clone(), child, copied)
    } else if r > l + 1 {
        let b = right.as_deref().unwrap();
        *copied += 1;
        let child = around(left, piece, b.left.clone(), copied);
        balance(child, b.piece.clone(), b.right.clone(), copied)
    } else {
        node(left, piece, right)
    }
}

fn take_first(n: &Node, copied: &mut u64) -> (Piece, Link) {
    *copied += 1;
    let Some(child) = n.left.as_deref() else { return (n.piece.clone(), n.right.clone()) };
    let (first, left) = take_first(child, copied);
    (first, balance(left, n.piece.clone(), n.right.clone(), copied))
}

fn join(a: Link, b: Link, copied: &mut u64) -> Link {
    let Some(left) = a else { return b };
    let Some(right) = b else { return Some(left) };
    // In particular, deleting matches from the end of one source leaves
    // a single prefix. Use it directly instead of unpacking the suffix.
    if left.pieces == 1 {
        *copied += 1;
        return around(None, left.piece.clone(), Some(right), copied);
    }
    let (first, rest) = take_first(&right, copied);
    around(Some(left), first, rest, copied)
}

fn split(n: &Link, at: u64, enc: Enc, copied: &mut u64) -> (Link, Link) {
    let Some(n) = n else { return (None, None) };
    // Even a cut exactly at an edge can leave this root reachable
    // only from undo, for example when replacing a whole document.
    *copied += 1;
    if at == 0 {
        return (None, Some(n.clone()));
    }
    if at == n.len {
        return (Some(n.clone()), None);
    }
    let l = len(&n.left);
    if at <= l {
        let (a, b) = split(&n.left, at, enc, copied);
        (a, around(b, n.piece.clone(), n.right.clone(), copied))
    } else if at >= l + n.piece.len {
        let (a, b) = split(&n.right, at - l - n.piece.len, enc, copied);
        (around(n.left.clone(), n.piece.clone(), a, copied), b)
    } else {
        let (a, b) = n.piece.split(at - l, enc);
        (around(n.left.clone(), a, None, copied), around(None, b, n.right.clone(), copied))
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
        if self.enc.is_legacy() || self.format.is_some_and(|f| f.start == 0) {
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

    pub(crate) fn cr_mode(&self) -> Option<bool> {
        match (self.format, self.base()) {
            (Some(f), _) => Some(f.eol == Eol::Cr),
            (None, Some(src)) if !src.is_empty() => src.line_index(self.enc).map(|ix| ix.cr_only),
            _ => Some(false),
        }
    }

    pub fn cr_only(&self) -> bool {
        self.cr_mode().unwrap_or(false)
    }

    /// An edit containing LF cannot be committed until we know whether
    /// the original uses CR alone. Other edits need not wait for the index.
    pub(crate) fn check_breaks(&self, text: &[u8]) -> io::Result<()> {
        let mode = self.cr_mode();
        if mode == Some(false) || self.enc.after_nth_newline(text, 1).is_none() {
            return Ok(());
        }
        if mode.is_none() {
            return Err(io::Error::new(io::ErrorKind::WouldBlock, "尚未完成換行索引"));
        }
        Err(io::Error::new(io::ErrorKind::InvalidInput, "純 CR 文件請先統一換行格式"))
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
        let cr = self.cr_mode().ok_or_else(|| io::Error::other("尚未完成換行索引"))?;
        let (text, off, len) = match part {
            Part::File(src, off, len) => {
                if src.line_index(self.enc).is_none() {
                    return Err(io::Error::other("尚未完成換行索引"));
                }
                (Text::File(src.clone()), off, len)
            }
            Part::Added(b) => (Text::added(b.into(), Some(cr), self.enc), 0, b.len() as u64),
        };
        let mut piece = Piece { text, off, len, newlines: None };
        // Many short ranges can share one page. Count each directly rather
        // than scanning the prefix of that page again for every endpoint.
        let page = crate::source::PAGE as u64;
        piece.newlines = match &piece.text {
            Text::File(src) if off / page == (off + len - 1) / page => {
                src.chunk(off, Access::Block).map(|c| self.enc.count_breaks(&c[..len as usize], cr))
            }
            _ => piece.newlines_in(len, self.enc, Access::Block),
        };
        if piece.newlines.is_none() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.root = around(self.root.take(), piece, None, &mut 0);
        self.added_bound = added(&self.root);
        Ok(())
    }

    pub fn from_source(src: Arc<Source>, enc: Enc) -> Snapshot {
        let (len, newlines) = (src.len(), src.line_index(enc).map(|i| i.total));
        let root = if len == 0 {
            None
        } else {
            node(None, Piece { text: Text::File(src.clone()), off: 0, len, newlines }, None)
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
        // Batches run right to left. Detach the growing suffix first so
        // the second split does not copy its paths into the undo budget.
        let (before, b) = split(&self.root, end, self.enc, &mut copied);
        let (a, _) = split(&before, start, self.enc, &mut copied);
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
            Some(Piece { text, off: 0, len: allocated, newlines })
        };
        let retained = mid.as_ref().map_or(0, |p| p.text.retained());
        let root = match mid {
            Some(piece) => around(a, piece, b, &mut copied),
            None => join(a, b, &mut copied),
        };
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
            if cr.is_none() {
                return Err(io::Error::new(io::ErrorKind::WouldBlock, "尚未完成換行索引"));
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
            Ok(node(go(&x.left, enc, cr, cancel)?, p, go(&x.right, enc, cr, cancel)?))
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

    // Measure independently of the implementation and without recursing
    // through a malformed tree if balancing regresses.
    fn depth(s: &Snapshot) -> u32 {
        let mut pending = vec![(&s.root, 0)];
        let mut max = 0;
        while let Some((link, d)) = pending.pop() {
            if let Some(node) = link {
                assert!(height(&node.left).abs_diff(height(&node.right)) <= 1);
                max = max.max(d + 1);
                pending.extend([(&node.left, d + 1), (&node.right, d + 1)]);
            }
        }
        assert_eq!(max, height(&s.root));
        max
    }

    #[test]
    fn a_single_page_delta_requires_the_original_cr_mode() {
        let path = crate::source::support::TempFile::new("unknown-cr", b"a\rb\r");
        let src = Source::from_pinned(&path, std::fs::File::open(&path).unwrap(), 4, Arc::new(|| {}));
        let mut s = Snapshot::empty(Enc::Utf8);
        assert!(s.append_part(Part::File(&src, 0, 4)).is_err());
        assert!(s.is_empty());
        s.base = Some(src.clone());
        assert!(s.append_part(Part::File(&src, 0, 4)).is_err());
        assert!(s.is_empty());
        assert!(src.build_index(Enc::Utf8, 1, &AtomicBool::new(false), &|_| {}));
        s.append_part(Part::File(&src, 0, 4)).unwrap();
        assert_eq!(s.newlines(), Some(2));
        assert_eq!(s.line_start(1, Access::Block), Some(2));
    }

    #[test]
    fn mixed_edits_keep_every_subtrees_bytes_height_and_line_counts() {
        fn check(link: &Link) -> (u32, u64, u64, u64, u64) {
            let Some(node) = link else { return (0, 0, 0, 0, 0) };
            let (lh, ll, lp, ln, la) = check(&node.left);
            let (rh, rl, rp, rn, ra) = check(&node.right);
            let p = &node.piece;
            assert!(p.len > 0 && lh.abs_diff(rh) <= 1);
            let n = ln + p.newlines.unwrap() + rn;
            let actual = (lh.max(rh) + 1, ll + p.len + rl, lp + 1 + rp, n, la + p.text.retained() + ra);
            assert_eq!((node.height, node.len, node.pieces, node.newlines.unwrap(), node.added), actual);
            actual
        }
        let mut bytes = b"abcd\n".repeat(160);
        let mut s = Snapshot::from_source(Source::from_bytes(bytes.clone(), Enc::Utf8), Enc::Utf8);
        let mut seed = 42_u64;
        let mut pick = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            (seed >> 32) as usize % n
        };
        for step in 0..2048 {
            let start = pick(bytes.len() + 1);
            let end = if step % 3 == 0 { start } else { (start + 1 + pick(9)).min(bytes.len()) };
            let text = [b"add\nhere".as_slice(), b"", b"x\n"][step % 3];
            let old_bound = s.added_bound;
            s = s.replace(start as u64, end as u64, text).0;
            bytes.splice(start..end, text.iter().copied());
            let (_, len, _, lines, retained) = check(&s.root);
            assert_eq!(len as usize, bytes.len());
            assert_eq!(lines as usize, bytes.iter().filter(|&&c| c == b'\n').count());
            assert!(s.added_bound <= retained && s.added_bound <= old_bound + 1024);
            assert_eq!(s.read(0, len, Access::Cached).unwrap(), bytes);
        }
    }

    #[test]
    fn deleting_separated_ranges_of_one_piece_keeps_logarithmic_depth() {
        let count = 96;
        for order in 0..3 {
            let bytes = [b"a-".repeat(count), vec![b'a']].concat();
            let mut snap = Snapshot::from_source(Source::from_bytes(bytes, Enc::Utf8), Enc::Utf8);
            let mut pending: Vec<_> = (0..count).collect();
            let mut seed = 1234_u64;
            while !pending.is_empty() {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                let rank = match order {
                    0 => 0,
                    1 => pending.len() - 1,
                    _ => (seed >> 32) as usize % pending.len(),
                };
                // Every preceding pair still has its 'a', only rank
                // preceding pairs also have a hyphen left.
                let offset = (pending.remove(rank) + 1 + rank) as u64;
                snap = snap.replace(offset, offset + 1, b"").0;
            }
            let n = pieces(&snap.root);
            assert_eq!(n, count as u64 + 1);
            let d = depth(&snap);
            assert!(d <= 2 * (1 + n.ilog2()), "order {order}, {n} pieces, depth {d}");
            assert_eq!(snap.read(0, snap.len(), Access::Block).unwrap(), vec![b'a'; count + 1]);
        }
    }

    #[test]
    fn a_batch_of_deletions_keeps_the_original_snapshot_and_one_undo_step() {
        use crate::batch::Change;
        use crate::source::{open_shared, support::TempFile};
        use crate::Document;
        let count = 96;
        let bytes = [b"a-".repeat(count), b"\n".to_vec()].concat();
        let path = TempFile::new("batch-delete", &bytes);
        let src = Source::from_file(&path, open_shared(&path).unwrap(), bytes.len() as u64, Arc::new(|| {}));
        // Build the index but leave the snapshot's counts pending.
        let original = Snapshot::from_source(src.clone(), Enc::Utf8);
        assert!(src.build_index(Enc::Utf8, 1, &AtomicBool::new(false), &|_| {}));
        let mut doc = Document::new(original.clone());
        let changes: Vec<_> = (0..count as u64)
            .map(|i| Change { start: 2 * i + 1, end: 2 * i + 2, text: "" })
            .collect();
        assert!(doc.edit_many(&changes, 3).unwrap());
        let edited = doc.snapshot().clone();
        assert!(depth(&edited) <= 2 * (1 + pieces(&edited.root).ilog2()));
        assert_eq!(edited.newlines(), None);
        assert_eq!(edited.resolve(&AtomicBool::new(true)).err().unwrap().kind(), io::ErrorKind::Interrupted);
        let resolved = edited.resolve(&AtomicBool::new(false)).unwrap();
        assert_eq!(depth(&resolved), depth(&edited));
        let mut output = vec![];
        resolved.read_into(0, resolved.len(), &mut output).unwrap();
        assert_eq!(output, [vec![b'a'; count], b"\n".to_vec()].concat());
        assert_eq!(resolved.newlines(), Some(1));
        assert_eq!(original.read(0, original.len(), Access::Block).unwrap(), bytes);
        assert!(doc.history_bytes() < crate::document::HISTORY_BYTES);
        assert_eq!(doc.undo(0), Some(3));
        assert!(doc.snapshot().same_as(&original));
        assert!(doc.undo(0).is_none());
        assert_eq!(doc.redo(3), Some(0));
        assert!(doc.snapshot().same_as(&edited));
    }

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
