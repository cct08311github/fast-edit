//! What is being done to a document's file or bytes.
use super::{Buffer, Tab};
#[cfg(test)]
use crate::app::App;
use crate::conversion::Pending;
use crate::file_actions::Change;
#[cfg(test)]
use crate::files::{self, SaveError};
use std::path::PathBuf;

/// Identifies one operation of a tab. Never reused while the tab lives.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Op(u64);

/// What is being done to this document's file or bytes: at most one thing at a time.
#[derive(Default)]
pub(crate) enum Doing {
    #[default]
    Idle,
    /// A change of encoding or line ends, being worked out or asked about.
    Converting(Op, Pending),
    /// A save that starts once a private copy exists.
    CopyFirst { to: PathBuf, copy: bool },
    /// A save that starts once the moved file has been compared.
    CompareFirst { path: PathBuf, to: Option<PathBuf>, revision: u64 },
    /// Looking at the target before asking whether to replace it.
    CheckingTarget { op: Op, to: PathBuf },
    Saving(Saving),
    /// A rename or an attribute change.
    FileAction { op: Op, change: Change, omit_recent: bool },
}

/// The original being read in the background. A save may run beside it.
#[derive(Default, PartialEq)]
pub(crate) enum Check {
    #[default]
    None,
    /// Whether a restored draft's original is still what it was.
    Original(Op),
    /// Whether a file moved across volumes has the same bytes.
    Moved(Op),
}

/// What is on its way into the tab from disk. `Buffer::opening` numbers the request.
#[derive(Default)]
pub(crate) enum Incoming {
    #[default]
    None,
    /// `reload` asks for this document's own file again.
    Opening { path: PathBuf, reload: bool },
    /// A draft being read back.
    Restoring,
}

/// The reasons a tab is not free for something else.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct UnderWay(u16);

impl UnderWay {
    pub(crate) const NONE: Self = Self(0);
    pub(crate) const WRITING: Self = Self(1);
    pub(crate) const CONVERTING: Self = Self(2);
    pub(crate) const COMPARING: Self = Self(4);
    pub(crate) const CHECKING: Self = Self(8);
    pub(crate) const OPENING: Self = Self(16);
    pub(crate) const RESTORING: Self = Self(32);
    pub(crate) const TYPING: Self = Self(64);
    /// Something is to follow: a close, or another file.
    pub(crate) const LEAVING: Self = Self(128);

    pub(crate) const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub(crate) const fn and(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    pub(crate) const fn minus(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    pub(crate) const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    pub(crate) const fn is_empty(self) -> bool {
        self.0 == 0
    }

    fn when(self, now: bool, reason: Self) -> Self {
        if now { self.union(reason) } else { self }
    }
}

/// What may be asked of a tab while something else is under way.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Act {
    Save,
    /// The answer "replace" to the question about a target.
    Replace,
    SaveInBatch,
    EditorLock,
    FileAction,
    Convert,
    ApplyConversion,
    Reload,
    Move,
    Separate,
    /// Into a session saved by hand.
    Record,
    /// Giving up the bytes to save memory.
    Park,
    Discard,
}

impl Act {
    /// What this act can go on beside. A reason that is not named blocks it.
    fn tolerates(self) -> UnderWay {
        type U = UnderWay;
        // A save ends a conversion, and waits or refuses by itself for the rest.
        const SAVE: U = U::CONVERTING.union(U::COMPARING).union(U::CHECKING).union(U::OPENING).union(U::RESTORING).union(U::LEAVING);
        match self {
            Act::Save | Act::Reload => SAVE,
            // The save it starts answers typing with its own message.
            Act::Replace => SAVE.union(U::TYPING),
            Act::SaveInBatch => U::COMPARING.union(U::CHECKING).union(U::RESTORING),
            Act::EditorLock => U::COMPARING.union(U::CHECKING).union(U::RESTORING).union(U::LEAVING),
            Act::FileAction => U::NONE,
            Act::Convert => U::CHECKING,
            Act::ApplyConversion => U::CHECKING.union(U::CONVERTING),
            Act::Move => U::TYPING.union(U::CHECKING),
            Act::Separate => U::CHECKING,
            Act::Record => U::CHECKING.union(U::LEAVING),
            Act::Park => U::CHECKING.union(U::RESTORING),
            Act::Discard => U::OPENING.union(U::RESTORING).union(U::COMPARING).union(U::CHECKING),
        }
    }
}

impl Tab {
    pub(crate) fn under_way(&self) -> UnderWay {
        self.buf.under_way().when(self.view.pending_edits(), UnderWay::TYPING)
    }

    pub(crate) fn can_start(&self, act: Act) -> bool {
        self.under_way().minus(act.tolerates()).is_empty()
    }

    /// What closing the tab or leaving has to wait for.
    pub(crate) fn keeps_open(&self) -> UnderWay {
        self.under_way().and(UnderWay::WRITING.union(UnderWay::TYPING))
    }
}

/// A save that has been sent to the writer.
pub(crate) struct Saving {
    op: Op,
    pub(super) to: PathBuf,
    pub(super) copy: bool,
    /// Which content is being written.
    pub(super) revision: u64,
    pub(super) token: u64,
    /// The revision a save can publish before the reply arrives, and
    /// whether protection was already required before this attempt.
    /// A copy, attribute change or rename cannot replace this document's bytes.
    pub(super) publishing: Option<(u64, bool)>,
    pub(super) omit_recent: bool,
}

impl Doing {
    fn op(&self) -> Option<Op> {
        match self {
            Doing::Idle | Doing::CopyFirst { .. } | Doing::CompareFirst { .. } => None,
            Doing::Converting(op, _) | Doing::CheckingTarget { op, .. } | Doing::FileAction { op, .. } => Some(*op),
            Doing::Saving(saving) => Some(saving.op),
        }
    }
}

impl Buffer {
    /// All but typing, which only the tab's view knows of.
    pub(crate) fn under_way(&self) -> UnderWay {
        UnderWay::NONE
            .when(self.writing(), UnderWay::WRITING)
            .when(self.converting(), UnderWay::CONVERTING)
            .when(self.comparing(), UnderWay::COMPARING)
            .when(self.checking_original(), UnderWay::CHECKING)
            .when(self.wanted().is_some(), UnderWay::OPENING)
            .when(self.restoring(), UnderWay::RESTORING)
            .when(self.after.is_some(), UnderWay::LEAVING)
    }

    /// The file that has been asked for, until it has been answered.
    pub(crate) fn wanted(&self) -> Option<&PathBuf> {
        match &self.incoming {
            Incoming::Opening { path, .. } => Some(path),
            Incoming::None | Incoming::Restoring => None,
        }
    }

    /// The latest request is to read this document's file again.
    pub(crate) fn reloading(&self) -> bool {
        matches!(self.incoming, Incoming::Opening { reload: true, .. })
    }

    pub(crate) fn restoring(&self) -> bool {
        matches!(self.incoming, Incoming::Restoring)
    }

    pub(crate) fn set_opening(&mut self, path: PathBuf, reload: bool) {
        self.incoming = Incoming::Opening { path, reload };
    }

    /// Leaves a draft being read back alone.
    pub(crate) fn end_opening(&mut self) {
        if let Incoming::Opening { .. } = self.incoming {
            self.incoming = Incoming::None;
        }
    }

    pub(crate) fn begin_restoring(&mut self) {
        self.incoming = Incoming::Restoring;
    }

    /// Leaves a file on its way alone.
    pub(crate) fn end_restoring(&mut self) {
        if let Incoming::Restoring = self.incoming {
            self.incoming = Incoming::None;
        }
    }

    /// A save or a file operation is under way, or waits for something before it.
    pub(crate) fn writing(&self) -> bool {
        match self.doing {
            Doing::Idle | Doing::Converting(..) => false,
            Doing::CopyFirst { .. }
            | Doing::CompareFirst { .. }
            | Doing::CheckingTarget { .. }
            | Doing::Saving(_)
            | Doing::FileAction { .. } => true,
        }
    }

    /// The name it is going to write, if it takes one.
    pub(crate) fn saving_to(&self) -> Option<&PathBuf> {
        match &self.doing {
            Doing::Idle | Doing::Converting(..) => None,
            Doing::CopyFirst { to, .. } => Some(to),
            Doing::CompareFirst { path, .. } => Some(path),
            Doing::CheckingTarget { to, .. } => Some(to),
            Doing::Saving(saving) => Some(&saving.to),
            Doing::FileAction { change: Change::Rename(to), .. } => Some(to),
            Doing::FileAction { change: Change::ReadOnly(_), .. } => None,
        }
    }

    pub(crate) fn changing_attribute(&self) -> bool {
        match &self.doing {
            Doing::Idle
            | Doing::Converting(..)
            | Doing::CopyFirst { .. }
            | Doing::CompareFirst { .. }
            | Doing::CheckingTarget { .. }
            | Doing::Saving(_) => false,
            Doing::FileAction { change: Change::ReadOnly(_), .. } => true,
            Doing::FileAction { change: Change::Rename(_), .. } => false,
        }
    }

    /// What a save under way may have put on disk before it has replied.
    pub(super) fn publishing(&self) -> Option<(u64, bool)> {
        match &self.doing {
            Doing::Idle
            | Doing::Converting(..)
            | Doing::CopyFirst { .. }
            | Doing::CompareFirst { .. }
            | Doing::CheckingTarget { .. }
            | Doing::FileAction { .. } => None,
            Doing::Saving(saving) => saving.publishing,
        }
    }

    /// Until this ends, whether a save has to ask is not known.
    pub(crate) fn checking_original(&self) -> bool {
        matches!(self.check, Check::Original(_))
    }

    /// Save waits for this comparison.
    pub(crate) fn comparing(&self) -> bool {
        matches!(self.check, Check::Moved(_))
    }

    pub(crate) fn begin_original_check(&mut self) -> Op {
        let op = self.next_op();
        self.check = Check::Original(op);
        op
    }

    /// The number is taken first: the comparison only counts once its worker runs.
    pub(crate) fn begin_comparison(&mut self, op: Op) {
        self.check = Check::Moved(op);
    }

    /// Ends the check a reply belongs to; false for an earlier one.
    pub(crate) fn settle_check(&mut self, op: Op) -> bool {
        let current = matches!(self.check, Check::Original(now) | Check::Moved(now) if now == op);
        if current {
            self.check = Check::None;
        }
        current
    }

    pub(super) fn end_comparison(&mut self) {
        if self.comparing() {
            self.check = Check::None;
        }
    }

    pub(crate) fn next_op(&mut self) -> Op {
        self.next_op += 1;
        Op(self.next_op)
    }

    pub(crate) fn converting(&self) -> bool {
        matches!(self.doing, Doing::Converting(..))
    }

    pub(crate) fn conversion(&self) -> Option<(Op, &Pending)> {
        let Doing::Converting(op, pending) = &self.doing else { return None };
        Some((*op, pending))
    }

    pub(crate) fn begin_conversion(&mut self, pending: Pending) -> Op {
        debug_assert!(matches!(self.doing, Doing::Idle));
        let op = self.next_op();
        self.doing = Doing::Converting(op, pending);
        op
    }

    /// Drops a conversion, which tells its worker to stop. Nothing else is touched.
    pub(crate) fn end_conversion(&mut self) -> bool {
        let converting = self.converting();
        if converting {
            self.doing = Doing::Idle;
        }
        converting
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

    pub(super) fn begin_saving(&mut self, to: PathBuf, copy: bool, publishing: Option<(u64, bool)>) -> Op {
        let op = self.next_op();
        let (revision, token) = (self.doc.revision(), self.token);
        self.doing = Doing::Saving(Saving { op, to, copy, revision, token, publishing, omit_recent: false });
        op
    }

    /// Ends a save that was sent; nothing for the reply of an earlier one.
    pub(super) fn settle_saving(&mut self, op: Op) -> Option<Saving> {
        let Doing::Saving(saving) = self.settle(op)? else { return None };
        Some(saving)
    }

    /// Ends the look at a target; false for the reply of an earlier one.
    pub(super) fn settle_checking(&mut self, op: Op) -> bool {
        matches!(self.settle(op), Some(Doing::CheckingTarget { .. }))
    }

    /// The save that waits for a private copy, which is now over.
    pub(super) fn take_copy_first(&mut self) -> Option<(PathBuf, bool)> {
        if !matches!(self.doing, Doing::CopyFirst { .. }) {
            return None;
        }
        let Doing::CopyFirst { to, copy } = std::mem::take(&mut self.doing) else { return None };
        Some((to, copy))
    }

    /// The save that waits for the comparison, which is now over: where to, and the
    /// revision it was asked for.
    pub(super) fn take_compare_first(&mut self) -> Option<(Option<PathBuf>, u64)> {
        if !matches!(self.doing, Doing::CompareFirst { .. }) {
            return None;
        }
        let Doing::CompareFirst { to, revision, .. } = std::mem::take(&mut self.doing) else { return None };
        Some((to, revision))
    }

    /// Takes what is under way, leaving nothing, for the reply that belongs to it.
    /// A reply to an earlier operation gets nothing and changes nothing.
    pub(crate) fn settle(&mut self, op: Op) -> Option<Doing> {
        (self.doing.op() == Some(op)).then(|| std::mem::take(&mut self.doing))
    }

    /// Ends a file action; whether its new name is to be kept off the recent list.
    pub(crate) fn settle_file_action(&mut self, op: Op) -> Option<bool> {
        let Doing::FileAction { omit_recent, .. } = self.settle(op)? else { return None };
        Some(omit_recent)
    }

    /// The recent list was cleared: what is under way does not add to it again.
    pub(crate) fn omit_recent(&mut self) {
        match &mut self.doing {
            // The save they lead to starts over with the list.
            Doing::Idle
            | Doing::Converting(..)
            | Doing::CopyFirst { .. }
            | Doing::CompareFirst { .. }
            | Doing::CheckingTarget { .. } => {}
            Doing::Saving(Saving { omit_recent, .. }) | Doing::FileAction { omit_recent, .. } => *omit_recent = true,
        }
    }

    /// Ends what was meant for the bytes that are being replaced.
    pub(super) fn end_for_new_bytes(&mut self) {
        match &mut self.doing {
            // The look at the target reports back and finds the document changed.
            Doing::Idle | Doing::CheckingTarget { .. } => {}
            // The writer still reports; the new bytes have their own protection.
            Doing::Saving(saving) => saving.publishing = None,
            Doing::Converting(..) | Doing::CopyFirst { .. } | Doing::CompareFirst { .. } | Doing::FileAction { .. } => {
                self.doing = Doing::Idle;
            }
        }
    }
}

/// Puts a tab in a state for a test, without the worker that would end it.
#[cfg(test)]
impl Buffer {
    pub(crate) fn pretend_writing(&mut self, to: Option<PathBuf>) {
        self.pretend_saving(to.unwrap_or_default(), false);
    }

    pub(crate) fn pretend_saving(&mut self, to: PathBuf, copy: bool) -> Op {
        self.begin_saving(to, copy, None)
    }

    pub(crate) fn pretend_opening(&mut self, path: PathBuf, reload: bool) {
        self.set_opening(path, reload);
    }

    pub(crate) fn pretend_arrived(&mut self) {
        self.end_opening();
    }

    pub(crate) fn pretend_idle(&mut self) {
        self.doing = Doing::Idle;
    }

    pub(crate) fn pretend_checking_original(&mut self) {
        self.begin_original_check();
    }

    pub(crate) fn pretend_comparing(&mut self) {
        let op = self.next_op();
        self.begin_comparison(op);
    }

    pub(crate) fn pretend_checked(&mut self) {
        self.check = Check::None;
    }

    pub(crate) fn pretend_copy_first(&mut self, to: PathBuf, copy: bool) {
        self.begin_copy_first(to, copy);
    }

    pub(crate) fn pretend_compare_first(&mut self, to: Option<PathBuf>) {
        let path = to.clone().or_else(|| self.path.clone()).unwrap_or_default();
        self.begin_compare_first(path, to);
    }

    pub(crate) fn pretend_checking(&mut self, to: PathBuf) -> Op {
        self.begin_checking(to)
    }

    pub(crate) fn copy_waits(&self) -> bool {
        matches!(self.doing, Doing::CopyFirst { .. })
    }

    pub(crate) fn file_action(&self) -> Option<&Change> {
        let Doing::FileAction { change, .. } = &self.doing else { return None };
        Some(change)
    }
}

#[cfg(test)]
impl App {
    /// A writer's reply for the content `id` of document `token`, as if it had been sent.
    pub(crate) fn save_ended(&mut self, i: usize, r: Result<files::FileVersion, SaveError>, path: PathBuf, copy: bool, id: u64, token: u64) {
        let buf = &mut self.tabs[i].buf;
        // A save the test has already put under way keeps what it has gathered.
        let op = match &buf.doing {
            Doing::Saving(saving) => saving.op,
            _ => buf.pretend_saving(PathBuf::new(), copy),
        };
        if let Doing::Saving(saving) = &mut buf.doing {
            (saving.to, saving.copy, saving.revision, saving.token) = (path, copy, id, token);
        }
        self.save_result(i, op, r, false);
    }
}

#[cfg(test)]
mod tests;
