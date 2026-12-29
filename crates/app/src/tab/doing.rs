//! What is being done to a document's file or bytes.
use super::Buffer;
use crate::file_actions::Change;
use std::path::PathBuf;

/// Identifies one operation of a tab. Never reused while the tab lives.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Op(u64);

/// What is being done to this document's file or bytes: at most one thing at a time.
#[derive(Default)]
pub(crate) enum Doing {
    #[default]
    Idle,
    /// A rename or an attribute change.
    FileAction { op: Op, change: Change, omit_recent: bool },
}

impl Doing {
    fn op(&self) -> Option<Op> {
        match self {
            Doing::Idle => None,
            Doing::FileAction { op, .. } => Some(*op),
        }
    }
}

impl Buffer {
    /// A save or a file operation is under way, or waits for something before it.
    pub(crate) fn writing(&self) -> bool {
        self.saving
            || match self.doing {
                Doing::Idle => false,
                Doing::FileAction { .. } => true,
            }
    }

    /// The name it is going to write, if it takes one.
    pub(crate) fn saving_to(&self) -> Option<&PathBuf> {
        match &self.doing {
            Doing::Idle => self.saving_to.as_ref(),
            Doing::FileAction { change: Change::Rename(to), .. } => Some(to),
            Doing::FileAction { change: Change::ReadOnly(_), .. } => None,
        }
    }

    pub(crate) fn changing_attribute(&self) -> bool {
        match &self.doing {
            Doing::Idle => false,
            Doing::FileAction { change: Change::ReadOnly(_), .. } => true,
            Doing::FileAction { change: Change::Rename(_), .. } => false,
        }
    }

    fn next_op(&mut self) -> Op {
        self.next_op += 1;
        Op(self.next_op)
    }

    pub(crate) fn begin_file_action(&mut self, change: Change) -> Op {
        let op = self.next_op();
        self.doing = Doing::FileAction { op, change, omit_recent: false };
        op
    }

    /// Takes what is under way, leaving nothing, for the reply that belongs to it.
    /// A reply to an earlier operation gets nothing and changes nothing.
    fn settle(&mut self, op: Op) -> Option<Doing> {
        (self.doing.op() == Some(op)).then(|| std::mem::take(&mut self.doing))
    }

    /// Ends a file action; whether its new name is to be kept off the recent list.
    pub(crate) fn settle_file_action(&mut self, op: Op) -> Option<bool> {
        match self.settle(op)? {
            Doing::FileAction { omit_recent, .. } => Some(omit_recent),
            Doing::Idle => None,
        }
    }

    /// The recent list was cleared: what is under way does not add to it again.
    pub(crate) fn omit_recent(&mut self) {
        self.omit_save |= self.saving;
        match &mut self.doing {
            Doing::Idle => {}
            Doing::FileAction { omit_recent, .. } => *omit_recent = true,
        }
    }

    /// Ends what was meant for the bytes that are being replaced.
    pub(super) fn end_for_new_bytes(&mut self) {
        match self.doing {
            Doing::Idle => {}
            Doing::FileAction { .. } => self.doing = Doing::Idle,
        }
    }
}

/// Puts a tab in a state for a test, without the worker that would end it.
#[cfg(test)]
impl Buffer {
    pub(crate) fn pretend_writing(&mut self, to: Option<PathBuf>) {
        self.doing = Doing::Idle;
        (self.saving, self.saving_to) = (true, to);
    }

    pub(crate) fn pretend_idle(&mut self) {
        self.doing = Doing::Idle;
        (self.saving, self.saving_to) = (false, None);
    }

    pub(crate) fn file_action(&self) -> Option<&Change> {
        match &self.doing {
            Doing::Idle => None,
            Doing::FileAction { change, .. } => Some(change),
        }
    }
}
