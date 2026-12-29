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
    /// A save that starts once a private copy exists.
    CopyFirst { to: PathBuf, copy: bool },
    /// A save that starts once the moved file has been compared.
    CompareFirst { path: PathBuf, to: Option<PathBuf>, revision: u64 },
    /// Looking at the target before asking whether to replace it.
    CheckingTarget { op: Op, to: PathBuf },
    /// A rename or an attribute change.
    FileAction { op: Op, change: Change, omit_recent: bool },
}

impl Doing {
    fn op(&self) -> Option<Op> {
        match self {
            Doing::Idle | Doing::CopyFirst { .. } | Doing::CompareFirst { .. } => None,
            Doing::CheckingTarget { op, .. } | Doing::FileAction { op, .. } => Some(*op),
        }
    }
}

impl Buffer {
    /// A save or a file operation is under way, or waits for something before it.
    pub(crate) fn writing(&self) -> bool {
        self.saving
            || match self.doing {
                Doing::Idle => false,
                Doing::CopyFirst { .. }
                | Doing::CompareFirst { .. }
                | Doing::CheckingTarget { .. }
                | Doing::FileAction { .. } => true,
            }
    }

    /// The name it is going to write, if it takes one.
    pub(crate) fn saving_to(&self) -> Option<&PathBuf> {
        match &self.doing {
            Doing::Idle => self.saving_to.as_ref(),
            Doing::CopyFirst { to, .. } => Some(to),
            Doing::CompareFirst { path, .. } => Some(path),
            Doing::CheckingTarget { to, .. } => Some(to),
            Doing::FileAction { change: Change::Rename(to), .. } => Some(to),
            Doing::FileAction { change: Change::ReadOnly(_), .. } => None,
        }
    }

    pub(crate) fn changing_attribute(&self) -> bool {
        match &self.doing {
            Doing::Idle | Doing::CopyFirst { .. } | Doing::CompareFirst { .. } | Doing::CheckingTarget { .. } => false,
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

    pub(super) fn begin_copy_first(&mut self, to: PathBuf, copy: bool) {
        self.doing = Doing::CopyFirst { to, copy };
    }

    pub(super) fn begin_compare_first(&mut self, path: PathBuf, to: Option<PathBuf>) {
        let revision = self.doc.revision();
        self.doing = Doing::CompareFirst { path, to, revision };
    }

    pub(super) fn begin_checking(&mut self, to: PathBuf) -> Op {
        let op = self.next_op();
        self.doing = Doing::CheckingTarget { op, to };
        op
    }

    /// Ends the look at a target; false for the reply of an earlier one.
    pub(super) fn settle_checking(&mut self, op: Op) -> bool {
        match self.settle(op) {
            Some(Doing::CheckingTarget { .. }) => true,
            None | Some(Doing::Idle | Doing::CopyFirst { .. } | Doing::CompareFirst { .. } | Doing::FileAction { .. }) => false,
        }
    }

    /// The save that waits for a private copy, which is now over.
    pub(super) fn take_copy_first(&mut self) -> Option<(PathBuf, bool)> {
        match std::mem::take(&mut self.doing) {
            Doing::CopyFirst { to, copy } => Some((to, copy)),
            other @ (Doing::Idle | Doing::CompareFirst { .. } | Doing::CheckingTarget { .. } | Doing::FileAction { .. }) => {
                self.doing = other;
                None
            }
        }
    }

    /// The save that waits for the comparison, which is now over: where to, and the
    /// revision it was asked for.
    pub(super) fn take_compare_first(&mut self) -> Option<(Option<PathBuf>, u64)> {
        match std::mem::take(&mut self.doing) {
            Doing::CompareFirst { to, revision, .. } => Some((to, revision)),
            other @ (Doing::Idle | Doing::CopyFirst { .. } | Doing::CheckingTarget { .. } | Doing::FileAction { .. }) => {
                self.doing = other;
                None
            }
        }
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
            Doing::Idle | Doing::CopyFirst { .. } | Doing::CompareFirst { .. } | Doing::CheckingTarget { .. } => None,
        }
    }

    /// The recent list was cleared: what is under way does not add to it again.
    pub(crate) fn omit_recent(&mut self) {
        self.omit_save |= self.saving;
        match &mut self.doing {
            // The save they lead to starts over with the list.
            Doing::Idle | Doing::CopyFirst { .. } | Doing::CompareFirst { .. } | Doing::CheckingTarget { .. } => {}
            Doing::FileAction { omit_recent, .. } => *omit_recent = true,
        }
    }

    /// Ends what was meant for the bytes that are being replaced.
    pub(super) fn end_for_new_bytes(&mut self) {
        match self.doing {
            // The look at the target reports back and finds the document changed.
            Doing::Idle | Doing::CheckingTarget { .. } => {}
            Doing::CopyFirst { .. } | Doing::CompareFirst { .. } | Doing::FileAction { .. } => self.doing = Doing::Idle,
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

    pub(crate) fn pretend_copy_first(&mut self, to: PathBuf, copy: bool) {
        self.pretend_idle();
        self.begin_copy_first(to, copy);
    }

    pub(crate) fn pretend_compare_first(&mut self, to: Option<PathBuf>) {
        self.pretend_idle();
        let path = to.clone().or_else(|| self.path.clone()).unwrap_or_default();
        self.begin_compare_first(path, to);
    }

    pub(crate) fn pretend_checking(&mut self, to: PathBuf) -> Op {
        self.pretend_idle();
        self.begin_checking(to)
    }

    pub(crate) fn copy_waits(&self) -> bool {
        match self.doing {
            Doing::CopyFirst { .. } => true,
            Doing::Idle | Doing::CompareFirst { .. } | Doing::CheckingTarget { .. } | Doing::FileAction { .. } => false,
        }
    }

    pub(crate) fn file_action(&self) -> Option<&Change> {
        match &self.doing {
            Doing::Idle | Doing::CopyFirst { .. } | Doing::CompareFirst { .. } | Doing::CheckingTarget { .. } => None,
            Doing::FileAction { change, .. } => Some(change),
        }
    }
}
