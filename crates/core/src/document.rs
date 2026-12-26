use crate::tree::Snapshot;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EditKind {
    Typing,
    Deleting,
    /// Always its own undo step: paste, an IME commit, replace.
    Single,
}

/// Text kept only for undo. Past this, the oldest steps are forgotten.
const UNDO_BYTES: u64 = 512 * 1024 * 1024;

struct State {
    /// Bytes added by the edit that followed.
    added: u64,
    snap: Snapshot,
    caret: u64,
    id: u64,
}

/// The editable document: the current snapshot plus undo and redo.
pub struct Document {
    cur: Snapshot,
    undo: Vec<State>,
    redo: Vec<State>,
    id: u64,
    next_id: u64,
    saved_id: u64,
    group: Option<(EditKind, u64)>,
}

impl Document {
    pub fn new(snap: Snapshot) -> Document {
        Document { cur: snap, undo: vec![], redo: vec![], id: 0, next_id: 1, saved_id: 0, group: None }
    }
    pub fn snapshot(&self) -> &Snapshot {
        &self.cur
    }
    /// Changes whenever the content does.
    pub fn revision(&self) -> u64 {
        self.id
    }
    /// Even an empty, clean document may still hold text reachable with Redo.
    pub fn has_history(&self) -> bool {
        !self.undo.is_empty() || !self.redo.is_empty()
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

    /// Replaces `[start, end)`. `caret` is where the caret was, for undo.
    pub fn edit(&mut self, start: u64, end: u64, text: &[u8], caret: u64, kind: EditKind) {
        debug_assert!(start <= end && end <= self.cur.len());
        let after = start + text.len() as u64;
        let joins = match (self.group, kind) {
            (_, EditKind::Single) => false,
            (Some((k, at)), _) => k == kind && (start == at || end == at) && self.id != self.saved_id,
            _ => false,
        };
        if !joins {
            self.undo.push(State { snap: self.cur.clone(), caret, id: self.id, added: 0 });
        }
        if let Some(s) = self.undo.last_mut() {
            s.added += text.len() as u64;
        }
        let mut held: u64 = self.undo.iter().map(|s| s.added).sum();
        while held > UNDO_BYTES && self.undo.len() > 1 {
            held -= self.undo.remove(0).added;
        }
        self.redo.clear();
        self.cur = self.cur.replace(start, end, text);
        self.id = self.next_id;
        self.next_id += 1;
        self.group = (kind != EditKind::Single).then_some((kind, after));
    }

    /// Returns where to put the caret.
    pub fn undo(&mut self, caret: u64) -> Option<u64> {
        let s = self.undo.pop()?;
        Some(self.swap(s, caret, false))
    }
    pub fn redo(&mut self, caret: u64) -> Option<u64> {
        let s = self.redo.pop()?;
        Some(self.swap(s, caret, true))
    }
    fn swap(&mut self, s: State, caret: u64, redo: bool) -> u64 {
        let old = State { snap: std::mem::replace(&mut self.cur, s.snap), caret, id: self.id, added: s.added };
        if redo { self.undo.push(old) } else { self.redo.push(old) }
        self.id = s.id;
        self.group = None;
        self.index_ready();
        s.caret.min(self.cur.len())
    }

    /// Call when a line index finishes.
    pub fn index_ready(&mut self) {
        if self.cur.newlines().is_none() {
            self.cur = self.cur.resolve();
        }
    }

    /// The revision `id` was written to disk. The pieces stay valid because an
    /// editable document only refers to memory or to a private copy, never to the target.
    pub fn saved(&mut self, id: u64) {
        self.saved_id = id;
        self.group = None;
    }
}
