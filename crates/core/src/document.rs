use crate::encoding::Eol;
use crate::tree::{EditCost, Format, Snapshot};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EditKind {
    Typing,
    Deleting,
    /// Always its own undo step: paste, an IME commit, replace.
    Single,
}

/// Estimated undo and redo storage, shared by all open documents.
pub const HISTORY_BYTES: u64 = 512 * 1024 * 1024;

/// Revisions are local to a document. This orders steps across documents, even
/// when the tabs move or a step changes direction.
static NEXT_STEP: AtomicU64 = AtomicU64::new(0);

struct State {
    order: u64,
    cost: EditCost,
    snap: Snapshot,
    caret: u64,
    id: u64,
    /// Lengths left untouched at either end by a contiguous edit. They
    /// stay the same when the snapshots swap places on Undo and Redo.
    edges: Option<(u64, u64)>,
}

impl State {
    fn bytes(&self) -> u64 {
        // Include room for growth of the deque, even for a zero-byte edit.
        // Anything too large to keep is removed immediately, without overflow.
        self.cost.bytes().saturating_add(2 * size_of::<State>() as u64).min(HISTORY_BYTES + 1)
    }
}

/// The editable document: the current snapshot plus undo and redo.
pub struct Document {
    cur: Snapshot,
    /// In edit order. Before the cursor each step stores its previous snapshot,
    /// from the cursor onward its next one. Neither direction needs to reallocate.
    history: VecDeque<State>,
    cursor: usize,
    held: u64,
    trimmed: usize,
    id: u64,
    next_id: u64,
    saved_id: u64,
    group: Option<(EditKind, u64)>,
}

impl Document {
    pub fn new(snap: Snapshot) -> Document {
        Document {
            cur: snap,
            history: VecDeque::new(),
            cursor: 0,
            held: 0,
            trimmed: 0,
            id: 0,
            next_id: 1,
            saved_id: 0,
            group: None,
        }
    }
    pub fn snapshot(&self) -> &Snapshot {
        &self.cur
    }
    /// The last saved bytes, if still held by the document or its undo
    /// or redo history. Looking them up must not keep another copy alive.
    pub fn saved_snapshot(&self) -> Option<&Snapshot> {
        if self.id == self.saved_id {
            return Some(&self.cur);
        }
        // Undo and redo swap the current state with a neighbour, so the
        // other revisions stay ordered even across a branch or a trim.
        let index = self.history.binary_search_by_key(&self.saved_id, |s| s.id).ok()?;
        Some(&self.history[index].snap)
    }

    /// Changes whenever the content does.
    pub fn revision(&self) -> u64 {
        self.id
    }
    /// Even an empty, clean document may still hold text reachable with Redo.
    pub fn has_history(&self) -> bool {
        !self.history.is_empty()
    }
    /// An incremental estimate for both directions, not the resident size of
    /// shared snapshots, source files or the current document.
    pub fn history_bytes(&self) -> u64 {
        self.held
    }
    pub fn dirty(&self) -> bool {
        self.id != self.saved_id
    }
    /// The content is not what any file holds: it stays unsaved, undone or not, until
    /// it is written somewhere.
    pub fn unsaved(&mut self) {
        self.saved_id = u64::MAX;
    }
    /// The next edit starts a new undo step.
    pub fn break_group(&mut self) {
        self.group = None;
    }

    /// Whether a new edit will share the previous step's undo target.
    pub fn continues_group(&self, start: u64, end: u64, kind: EditKind) -> bool {
        match (self.group, kind) {
            (_, EditKind::Single) => false,
            (Some((k, at)), _) => k == kind && (start == at || end == at) && self.id != self.saved_id,
            _ => false,
        }
    }

    /// Convenience for known-valid test and benchmark fixtures only.
    /// Use [`Self::try_edit`] for all application input.
    ///
    /// # Panics
    /// Panics if the range or line endings are invalid, including in release tests.
    #[track_caller]
    pub fn edit(&mut self, start: u64, end: u64, text: &[u8], caret: u64, kind: EditKind) {
        self.try_edit(start, end, text, caret, kind).expect("invalid edit in fixture");
    }

    /// Check the range and line endings before moving any view positions.
    /// Callers that require character boundaries must still use can_splice.
    pub fn check_edit(&self, start: u64, end: u64, text: &[u8]) -> std::io::Result<()> {
        if start > end || end > self.cur.len() {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "修改範圍錯誤或超出文件，已保留原文"));
        }
        if self.cur.cr_only() && self.cur.enc.after_nth_newline(text, 1).is_some() {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "純 CR 文件請先統一換行格式"));
        }
        Ok(())
    }

    /// Replace `[start, end)` or report invalid input before changing any state.
    /// `caret` is the original position to restore on undo.
    pub fn try_edit(&mut self, start: u64, end: u64, text: &[u8], caret: u64, kind: EditKind) -> std::io::Result<()> {
        self.check_edit(start, end, text)?;
        let after = start + text.len() as u64;
        let joins = self.continues_group(start, end, kind);
        let (next, cost) = self.cur.replace(start, end, text);
        let edges = Some((start, self.cur.len() - end));
        self.record(next, cost, caret, joins, (kind != EditKind::Single).then_some((kind, after)), edges);
        Ok(())
    }

    /// Install a verified conversion as a single undoable revision. The
    /// caller built the complete, indexed, immutable result off-thread.
    pub fn converted(&mut self, expected: &Snapshot, mut result: Snapshot, before: Format, after: Format, caret: u64) -> std::io::Result<()> {
        if self.cur.enc != expected.enc || !self.cur.same_as(expected) {
            return Err(std::io::Error::other("轉換期間文件已變更，未套用"));
        }
        let valid = |s: &Snapshot, format: Format| {
            s.signature() == Some(format.start)
                && s.base().is_some_and(|src| src.index().is_some())
                && (s.newlines() == Some(0) || s.cr_only() == (format.eol == Eol::Cr))
        };
        if !valid(&self.cur, before) || !valid(&result, after) || !result.base().is_some_and(|s| result.is_whole_source(s)) {
            return Err(std::io::Error::other("轉換內容不完整，未套用"));
        }
        let cost = EditCost::conversion(&self.cur, &result);
        result.format = Some(after);
        self.single(result, cost, caret)?;
        self.history[self.cursor - 1].snap.format = Some(before);
        Ok(())
    }

    /// Either retain the whole change for a single Undo or do nothing.
    pub(crate) fn single(&mut self, next: Snapshot, cost: EditCost, caret: u64) -> std::io::Result<()> {
        if cost.bytes().saturating_add(2 * size_of::<State>() as u64) > HISTORY_BYTES {
            return Err(std::io::Error::other("整批修改超過可復原的容量，未套用"));
        }
        self.record(next, cost, caret, false, None, None);
        Ok(())
    }

    fn record(&mut self, next: Snapshot, cost: EditCost, caret: u64, joins: bool, group: Option<(EditKind, u64)>, edges: Option<(u64, u64)>) {
        if self.cursor < self.history.len() {
            for s in self.history.drain(self.cursor..) {
                self.held -= s.bytes();
            }
            self.compact();
        }
        if joins {
            let step = &mut self.history[self.cursor - 1];
            self.held -= step.bytes();
            step.cost.extend(cost);
            step.edges = step.edges.zip(edges).map(|((l, r), (a, b))| (l.min(a), r.min(b)));
        } else {
            self.history.push_back(State {
                snap: self.cur.clone(),
                caret,
                id: self.id,
                cost,
                order: NEXT_STEP.fetch_add(1, Ordering::Relaxed),
                edges,
            });
            self.cursor += 1;
        }
        self.cur = next;
        self.id = self.next_id;
        self.next_id += 1;
        self.group = group;

        // Bound a standalone document as well as a long batch of queued edits.
        self.held += self.history[self.cursor - 1].bytes();
        while self.held > HISTORY_BYTES {
            self.forget();
            self.trimmed = self.trimmed.saturating_add(1);
        }
    }

    fn neighbour(&self, undo: bool) -> Option<&State> {
        let index = if undo { self.cursor.checked_sub(1)? } else { self.cursor };
        self.history.get(index)
    }

    /// Inspect the destination revision without moving the history cursor.
    pub fn history_target(&self, undo: bool) -> Option<(u64, &Snapshot)> {
        let step = self.neighbour(undo)?;
        Some((step.id, &step.snap))
    }

    /// (start, old end, new end) for the next Undo or Redo. A conversion
    /// or a batch is not one contiguous edit; do not guess its offsets.
    pub fn history_span(&self, undo: bool) -> Option<(u64, u64, u64)> {
        let step = self.neighbour(undo)?;
        let (start, suffix) = step.edges?;
        Some((start, self.cur.len() - suffix, step.snap.len() - suffix))
    }

    /// Returns where to put the caret.
    pub fn undo(&mut self, caret: u64) -> Option<u64> {
        self.cursor = self.cursor.checked_sub(1)?;
        Some(self.swap(self.cursor, caret))
    }
    pub fn redo(&mut self, caret: u64) -> Option<u64> {
        if self.cursor == self.history.len() {
            return None;
        }
        self.cursor += 1;
        Some(self.swap(self.cursor - 1, caret))
    }
    fn swap(&mut self, index: usize, caret: u64) -> u64 {
        let s = &mut self.history[index];
        std::mem::swap(&mut self.cur, &mut s.snap);
        std::mem::swap(&mut self.id, &mut s.id);
        let previous = std::mem::replace(&mut s.caret, caret);
        self.group = None;
        previous.min(self.cur.len())
    }

    fn compact(&mut self) {
        if self.history.is_empty() || self.history.len() < self.history.capacity() / 4 {
            self.history.shrink_to_fit();
        }
    }

    /// Only an endpoint can go without leaving a gap. The oldest undo is
    /// always older than any redo. With only redos left, drop the farthest.
    fn candidate(&self) -> Option<u64> {
        let s = if self.cursor > 0 { self.history.front() } else { self.history.back() };
        s.map(|s| s.order)
    }

    fn forget(&mut self) -> u64 {
        let step = if self.cursor > 0 {
            self.cursor -= 1;
            if self.cursor == 0 {
                self.group = None;
            }
            self.history.pop_front()
        } else {
            self.history.pop_back()
        }
        .expect("a history endpoint");
        let bytes = step.bytes();
        self.held -= bytes;
        self.compact();
        bytes
    }

    /// Takes over the line counts that `Snapshot::resolve` found for `expected`,
    /// if that is still the content. Nothing else changes: no undo step, and
    /// revision, saved state and history stay as they are.
    pub fn counted(&mut self, expected: &Snapshot, resolved: Snapshot) -> bool {
        let same = self.cur.same_as(expected)
            && resolved.same_source(expected)
            && resolved.len() == expected.len()
            && resolved.newlines().is_some();
        if same {
            self.cur = resolved;
        }
        same
    }

    /// The revision `id` was written to disk. The pieces stay valid because an
    /// editable document only refers to memory or to a private copy, never to the target.
    /// Break the group when dispatching an asynchronous save. Its reply
    /// must not split a later run of typing at an arbitrary character.
    pub fn saved(&mut self, id: u64) {
        self.saved_id = id;
        if id == self.id {
            self.break_group();
        }
    }
}

/// Enforce a shared budget, oldest eligible steps in background tabs first.
/// Returns the number forgotten, including any discarded by individual edits
/// since the previous call. `active` is the zero-based tab on screen.
pub fn trim_history<T>(tabs: &mut [T], active: usize, budget: u64, doc: impl Fn(&mut T) -> &mut Document) -> usize {
    let mut removed = 0usize;
    let mut total = 0u128;
    for t in &mut *tabs {
        let d = doc(t);
        total += u128::from(d.history_bytes());
        removed = removed.saturating_add(std::mem::take(&mut d.trimmed));
    }
    let limit = u128::from(budget);
    if total <= limit {
        return removed;
    }
    // No heap or history walk in the common case. At most one candidate per
    // document, even when a paste displaces thousands of small steps.
    let mut oldest = BinaryHeap::new();
    for (i, t) in tabs.iter_mut().enumerate() {
        if let Some(order) = doc(t).candidate() {
            oldest.push(Reverse((i == active, order, i)));
        }
    }
    while total > limit {
        let Reverse((visible, _, i)) = oldest.pop().expect("history over budget");
        let d = doc(&mut tabs[i]);
        total -= u128::from(d.forget());
        removed = removed.saturating_add(1);
        if let Some(order) = d.candidate() {
            oldest.push(Reverse((visible, order, i)));
        }
    }
    removed
}
