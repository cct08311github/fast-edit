//! One document and what is known of its file, with opening, copying and saving.
//! Work for it runs on other threads and comes back with the tab's number and the
//! version it was started for.
mod doing;

use crate::app::{deliver, repaint_later, App, Ask};
use crate::background;
use crate::files::{self, Elsewhere, Probe, SaveError, Stamp};
use crate::text::plain;
use crate::view::View;
use crate::watch;
use fastedit_core::tabs::Mark;
use fastedit_core::timing::Retry;
use fastedit_core::{Document, Enc, Snapshot, Source};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

/// The precise destination and content behind an overwrite confirmation.
/// Neither a changed file nor a later edit inherits permission to overwrite.
pub(crate) struct Replacement {
    pub path: PathBuf,
    target: Option<files::FileVersion>,
    owner: Option<files::OwnerSid>,
    original: Option<PathBuf>,
    version: Version,
}

impl Replacement {
    pub(crate) fn missing(&self) -> bool {
        self.target.is_none()
    }
}

enum SaveMode {
    Normal,
    Copy,
    Approved(Option<files::FileVersion>),
}

/// A worker that unwinds may already have published the file. Release
/// its waiters without acknowledging any revision or retrying the write.
struct SaveAttempt {
    tab: u64,
    path: PathBuf,
    copy: bool,
    revision: u64,
    token: u64,
}

impl SaveAttempt {
    fn start(self, work: impl FnOnce() + Send + 'static) -> io::Result<()> {
        files::write_job(move || {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).is_err() {
                let error = SaveError::Unconfirmed(io::Error::other("存檔工作中斷"), String::new());
                deliver(self.tab, Version::Any, move |a, i| {
                    a.save_ended(i, Err(error), self.path, self.copy, self.revision, self.token);
                });
            }
        })
    }
}

// No write has been attempted by these workers. Under unwind, turn a
// failed read into the ordinary retryable error before posting its reply.
fn file_read<T>(read: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(read))
        .unwrap_or_else(|_| Err(io::Error::other("檔案讀取工作中斷")))
}

fn same_original(expected: Option<Stamp>, observed: Option<Stamp>) -> bool {
    expected.zip(observed).is_some_and(|(a, b)| a == b)
}

#[derive(Clone, PartialEq, Eq)]
pub enum After {
    /// Go on with the round of closing tabs.
    Close,
    Open(PathBuf),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    /// Shown but not completely loaded or indexed.
    Loading,
    /// All content is in memory or in a private copy.
    Ready,
    /// Too big for memory; a private copy is needed before editing.
    ReadOnly,
    /// Could not validate the read. Never turn this view into an editable copy.
    Incomplete,
    Copying,
}

/// Line counts an edit could not take from cached pages are read in the background.
#[derive(Default)]
pub enum Counting {
    #[default]
    Idle,
    /// The flag that stops it, and the revision it counts.
    Running(Arc<AtomicBool>, u64),
    /// The read failed; the timer tries again.
    Failed,
}

/// The state of one document. Two views of it would share this.
pub struct Buffer {
    pub doc: Document,
    pub source: Arc<Source>,
    pub path: Option<PathBuf>,
    pub stamp: Option<Stamp>,
    pub state: State,
    /// The encoding is provisional until the initial scan completes.
    pub guessing: bool,
    pub restoring: bool,
    pub receipt: Option<crate::session::Receipt>,
    pub backup_warning: Option<String>,
    /// A draft whose session record may or may not have been published.
    pub unconfirmed: Option<crate::session::Receipt>,
    /// Set while a look at the original for its encryption has not returned.
    pub probing: Arc<AtomicBool>,
    /// The draft of this dormant tab could not be read the last time.
    pub unrestorable: Option<String>,
    pub confirm_original: bool,
    /// A restored draft's original is being read back: until that ends, whether a
    /// save has to ask is not known.
    pub checking_original: bool,
    pub local_only: bool,
    /// A move across volumes waits for a byte comparison before Save.
    pub comparing: bool,
    pub changing: Option<crate::conversion::Pending>,
    /// Revision and the requested Save As name, if any, before the comparison.
    waiting_revision: Option<(u64, Option<PathBuf>)>,
    save_after_copy: Option<(PathBuf, bool)>,
    pub omit_open: Option<u64>,
    pub omit_save: bool,
    pub temporary: bool,
    pub destination: crate::instance::Destination,
    pub location_ticket: u64,
    /// Revision and view when the open request began waiting for line counts.
    pub location_origin: Option<(u64, u64, u64, u64)>,
    /// Request, content and revision of the outstanding placement scan.
    pub location_pending: Option<(u64, u64, u64)>,
    /// Empty document until we have verified the bytes in the background.
    pub parked: Option<crate::memory::Parked>,
    pub counting: Counting,
    /// Holds the next try back after a count has failed.
    count_retry: Retry,
    /// Only available for an original source completely read and checked.
    pub digest: Option<[u8; 32]>,
    /// Changes whenever another document takes this one's place.
    pub token: u64,
    /// The latest request to open a file; the current one stays usable until it succeeds.
    pub opening: u64,
    /// The file that request is for, until it has been answered.
    pub wanted: Option<PathBuf>,
    /// The latest request is to read this document's file again.
    pub reloading: bool,
    /// Keeps repeated paints from asking twice about the same queued input.
    pub copy_asked: bool,
    /// The number an unnamed document is called by.
    pub untitled: u32,
    /// The name of a built-in text: shown read-only, with no file, never to be saved.
    pub fixed: Option<&'static str>,
    pub cancel: Arc<AtomicBool>,
    pub progress: Arc<AtomicU64>,
    /// Where the text starts, after a byte order mark.
    pub start: u64,
    pub crlf: bool,
    pub external: Option<&'static str>,
    /// The content shown is older than the file, which the watcher cannot tell
    /// once it has started over from the newer version. Kept until reread.
    pub stale: bool,
    /// The file was marked read-only when opened.
    pub locked: bool,
    /// The user's editing restriction follows the document across Save As.
    pub read_only: bool,
    pub(crate) file_action: Option<crate::file_actions::Change>,
    pub message: String,
    /// Opening warnings which still apply after a verified eviction.
    pub resume_notice: String,
    /// A pending undo-close is itself recoverable if closed before it loads.
    pub pending_back: Option<crate::shelving::Back>,
    pub saving: bool,
    /// Consent applies only to this spelling and the original owner's SID.
    owner_consent: Option<(PathBuf, files::OwnerSid)>,
    /// Where that save is writing to.
    pub saving_to: Option<PathBuf>,
    /// The revision a save can publish before the reply arrives, and
    /// whether protection was already required before this attempt.
    /// A copy, attribute change or rename cannot replace this document's bytes.
    publishing: Option<(u64, bool)>,
    pub(crate) protection: Arc<crate::protection::Protection>,
    /// What to do once it is safe to leave this document.
    pub after: Option<After>,
}

/// What a result was computed for, besides the tab.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Version {
    /// The tab is all that matters; the receiver checks the rest itself.
    Any,
    /// The latest request to open a file.
    Opening(u64),
    /// A document, however it has been edited since.
    Content(u64),
    /// A document exactly as it was: `token` and revision.
    Revision(u64, u64),
}

impl Buffer {
    pub(crate) fn changing_attribute(&self) -> bool {
        matches!(self.file_action, Some(crate::file_actions::Change::ReadOnly(_)))
    }

    /// Only a reservation made by a rename or attribute change is ours to release.
    pub(crate) fn end_file_action(&mut self) {
        if self.file_action.take().is_some() {
            self.saving = false;
            self.saving_to = None;
        }
    }

    /// Undo can reach the last acknowledged revision after a different
    /// one has replaced it on disk. Keep the visible bytes recoverable.
    pub(crate) fn needs_backup(&self) -> bool {
        self.doc.dirty() || self.publishing.is_some_and(|(revision, _)| revision != self.doc.revision())
    }

    /// A file saved with EFS can already be on disk. Inherit its
    /// protection, never its name or identity. A detached draft without
    /// an original has no file ID and cannot authorize an overwrite.
    pub(crate) fn backup_stamp(&self) -> Option<Stamp> {
        if self.protection.required() {
            let old = self.stamp.unwrap_or_else(|| fastedit_core::session::FileState::default().into());
            Some(Stamp { encrypted: true, ..old })
        } else {
            self.stamp
        }
    }

    /// A newly observed EFS requirement belongs to the source, even if
    /// the write fails. Never import a different file's identity.
    pub(crate) fn observed_encryption(&mut self, tab: u64, token: u64, path: Option<&Path>, stamp: Option<Stamp>) {
        let same = self.path.as_deref().zip(path).is_some_and(|(a, b)| a.as_os_str() == b.as_os_str());
        if self.token == token && same && self.stamp == stamp {
            self.protection.require();
            let old = stamp.unwrap_or_else(|| fastedit_core::session::FileState::default().into());
            self.set_backup_stamp(tab, Some(Stamp { encrypted: true, ..old }));
            self.confirm_original = true;
        }
    }

    fn set_backup_stamp(&mut self, tab: u64, stamp: Option<Stamp>) {
        if let (Some(path), Some(old), Some(new)) = (self.path.as_deref(), self.stamp, stamp) {
            watch::restamp(tab, self.token, path, old, new);
        }
        self.stamp = stamp;
    }

    fn end_publication(&mut self) {
        let Some((_, inherited)) = self.publishing.take() else { return };
        // Retire a destination's requirement only for this attempt. Queued
        // work keeps it. A confirmed source upgrade lives on in the stamp.
        if !inherited && self.protection.required() {
            let source_encrypted = self.stamp.is_some_and(|s| s.encrypted);
            self.protection = Arc::new(self.protection.next_attempt(source_encrypted));
        }
    }

    /// Line numbers are unknown but on their way.
    pub(crate) fn lines_pending(&self) -> bool {
        self.doc.snapshot().newlines().is_none()
            && self.parked.is_none()
            && !matches!(self.state, State::Loading | State::Incomplete)
            && !matches!(self.counting, Counting::Failed)
            && self.source.index().is_some()
    }

    pub(crate) fn can_reinterpret(&self) -> bool {
        !self.doc.dirty() && self.doc.revision() == 0 && !self.doc.has_history() && self.doc.snapshot().is_whole_source(&self.source)
    }

    pub(crate) fn explain_reinterpret(&mut self) {
        self.message = if self.doc.dirty() {
            "請先存檔，再切換編碼"
        } else {
            "這個頁籤已有編輯紀錄。請先重新載入檔案，再切換編碼"
        }.into();
    }

    pub(crate) fn pending_paths(&self) -> impl Iterator<Item = &PathBuf> {
        self.wanted.iter().chain(&self.saving_to)
    }

    /// Typing and saving in a blank tab can give it a file of its own
    /// before a different file finishes opening. Both names stay reserved.
    pub(crate) fn held_paths(&self) -> impl Iterator<Item = &PathBuf> {
        self.path.iter().chain(self.pending_paths())
    }

    fn same_name(&self, path: &Path) -> bool {
        self.path.as_ref().is_some_and(|p| files::name_key(p) == files::name_key(path))
    }

    /// A user-selected Save As target has its own scope. Keep the
    /// restriction on the original even with a different spelling.
    fn restrict_destination(&self, path: &Path) -> bool {
        self.local_only && self.same_name(path)
    }

    /// Consent is for the literal path shown when the user was asked.
    /// Spelling equivalence can preserve a restriction, never confer permission.
    fn owner_approval(&self, path: &Path) -> Option<&files::OwnerSid> {
        let (approved, owner) = self.owner_consent.as_ref()?;
        (approved.as_os_str() == path.as_os_str()).then_some(owner)
    }

    /// Only a separate pending open uses the incoming file's restrictions.
    /// A write or rename belongs to the current document.
    pub(crate) fn local_only_for(&self, path: &Path) -> bool {
        if self.wanted.as_ref().is_some_and(|p| files::name_key(p) == files::name_key(path)) {
            self.destination.local_only || (self.local_only && self.same_name(path))
        } else {
            self.local_only
        }
    }

    fn probe(&self, path: &Path) -> Probe {
        Probe::new(path, self.parked.is_some() || self.local_only_for(path))
    }

    /// An empty, unnamed document that nothing is under way for: a file may take its place.
    pub fn is_blank(&self) -> bool {
        self.path.is_none() && self.fixed.is_none() && self.wanted.is_none() && self.parked.is_none() && !self.doc.dirty()
            && !self.doc.has_history() && self.changing.is_none() && !self.saving && self.doc.snapshot().is_empty() && self.state == State::Ready
    }

    /// Reject a blank placeholder for both Save and Save As. Text typed while
    /// opening the file belongs to a separate draft and can still be saved.
    pub fn can_save(&self) -> bool {
        self.state != State::Incomplete
            && (self.path.is_none() || !self.doc.dirty() || self.state == State::Ready || self.comparing)
            && self.parked.is_none()
            && !self.saving
            && self.fixed.is_none()
            && (self.wanted.is_none() || self.path.is_some() || self.doc.dirty())
    }
    /// Stops what runs for it, and hands over what takes time to free.
    pub fn close(self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Counting::Running(stop, _) = self.counting {
            stop.store(true, Ordering::Relaxed);
        }
        background::release_document(self.path.as_deref(), (self.doc, self.source));
    }
}

pub struct Tab {
    /// Never used for another tab while the program runs.
    pub id: u64,
    pub buf: Buffer,
    pub view: View,
    pub mark: Mark,
}

fn empty() -> (Document, Arc<Source>) {
    let s = Source::from_bytes(vec![], Enc::Utf8);
    (Document::new(Snapshot::from_source(s.clone(), Enc::Utf8)), s)
}

impl Tab {
    /// An empty, unnamed document.
    pub fn new() -> Tab {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let (doc, source) = empty();
        let buf = Buffer {
            doc,
            source,
            path: None,
            stamp: None,
            state: State::Ready,
            guessing: false,
            restoring: false,
            receipt: None,
            backup_warning: None,
            unconfirmed: None,
            probing: Default::default(),
            unrestorable: None,
            confirm_original: false,
            checking_original: false,
            local_only: false,
            comparing: false,
            changing: None,
            waiting_revision: None,
            save_after_copy: None,
            omit_open: None,
            omit_save: false,
            temporary: false,
            destination: Default::default(),
            location_ticket: 0,
            location_origin: None,
            location_pending: None,
            parked: None,
            counting: Counting::Idle,
            count_retry: Retry::default(),
            digest: None,
            token: 0,
            opening: 0,
            wanted: None,
            reloading: false,
            copy_asked: false,
            untitled: 1,
            fixed: None,
            cancel: Default::default(),
            progress: Default::default(),
            start: 0,
            crlf: true,
            external: None,
            stale: false,
            locked: false,
            read_only: false,
            file_action: None,
            message: String::new(),
            resume_notice: String::new(),
            pending_back: None,
            saving: false,
            owner_consent: None,
            saving_to: None,
            publishing: None,
            protection: Arc::default(),
            after: None,
        };
        Tab { id: NEXT.fetch_add(1, Ordering::Relaxed), buf, view: View::default(), mark: Mark::default() }
    }

    /// The file it has, or is waiting for.
    pub fn file(&self) -> Option<&PathBuf> {
        self.buf.path.as_ref().or(self.buf.wanted.as_ref())
    }
    /// The short name, as shown on the tab and the window.
    pub fn name(&self) -> String {
        if let Some(n) = self.buf.fixed {
            return n.into();
        }
        match self.file().and_then(|p| p.file_name()) {
            Some(n) => plain(&n.to_string_lossy()),
            None => format!("未命名 {}", self.buf.untitled),
        }
    }
    pub fn title(&self) -> String {
        format!("{}{} - FastEdit", if self.buf.doc.dirty() { "*" } else { "" }, self.name())
    }
    pub fn full_name(&self) -> String {
        self.file().map_or_else(|| self.name(), |p| plain(&p.to_string_lossy()))
    }

    pub fn is(&self, v: Version) -> bool {
        match v {
            Version::Any => true,
            Version::Opening(n) => self.buf.opening == n,
            Version::Content(token) => self.buf.token == token,
            Version::Revision(token, revision) => self.buf.token == token && self.buf.doc.revision() == revision,
        }
    }

    /// Replaces the bytes while retaining the tab's position and pending input.
    pub(crate) fn replace_bytes(&mut self, doc: Document, source: Arc<Source>) {
        self.view.invalidate_find();
        let b = &mut self.buf;
        b.cancel.store(true, Ordering::Relaxed);
        b.cancel = Default::default();
        b.progress = Default::default();
        b.token += 1;
        b.end_file_action();
        b.location_origin = None;
        b.location_pending = None;
        b.publishing = None;
        b.protection = Arc::default();
        b.comparing = false;
        b.checking_original = false;
        b.changing = None;
        if let Counting::Running(stop, _) = std::mem::take(&mut b.counting) {
            stop.store(true, Ordering::Relaxed);
        }
        b.count_retry = Retry::default();
        if b.waiting_revision.take().is_some() || b.save_after_copy.take().is_some() {
            (b.saving, b.saving_to) = (false, None);
        }
        b.receipt = None;
        b.unconfirmed = None;
        b.unrestorable = None;
        let old = (std::mem::replace(&mut b.doc, doc), std::mem::replace(&mut b.source, source));
        // Freeing a large document takes a while, which the screen must not notice.
        // Share handles keep a background owner even when the queue is full.
        background::release_document(b.path.as_deref(), old);
    }

    /// Puts another document in the tab.
    pub fn reset(&mut self, doc: Document, source: Arc<Source>) {
        self.replace_bytes(doc, source);
        let b = &mut self.buf;
        b.parked = None;
        b.resume_notice.clear();
        b.pending_back = None;
        b.owner_consent = None;
        b.digest = None;
        b.guessing = false;
        b.restoring = false;
        b.backup_warning = None;
        b.confirm_original = false;
        b.local_only = false;
        b.start = 0;
        b.external = None;
        b.stale = false;
        b.locked = false;
        b.read_only = false;
        b.fixed = None;
        b.copy_asked = false;
        b.message.clear();
        if self.view.queue.iter().any(|c| matches!(c, crate::edit::Cmd::Pasting(_))) {
            b.message = "文件已重新載入或更換，貼上已取消".into();
        }
        self.view.reset();
    }

    /// An empty tab that nothing is waiting to go into: it may be given to another document.
    pub fn is_unused(&self) -> bool {
        self.buf.is_blank() && !self.view.pending_edits()
    }

    /// Reads the same bytes with another encoding. Only for an unedited document.
    pub fn set_encoding(&mut self, enc: Enc) {
        let Tab { buf, view, .. } = self;
        if buf.parked.is_some() {
            return;
        }
        // Saving does not rebase the piece tree onto the new file. Rebuilding it
        // from the original Source here would discard saved edits or a redo.
        if !buf.can_reinterpret() {
            buf.explain_reinterpret();
            return;
        }
        if enc.unit() != buf.doc.snapshot().enc.unit() {
            buf.message = "此檔案不能在 UTF-16 與其他編碼之間切換".into();
            return;
        }
        // Detection can change the byte offsets of a match without changing
        // either the source token or the document revision (still zero).
        view.invalidate_find();
        buf.doc = Document::new(Snapshot::from_source(buf.source.clone(), enc));
        // Detection can finish with typing still queued. An old selection
        // appended to that queue would move the caret back after insertion.
        view.clear_texts();
        view.rows.clear();
    }
}

impl App {
    /// Empties the tab. Only for one with nothing to lose.
    #[cfg(any(test, feature = "bench"))]
    pub fn new_file(&mut self, tab: u64) {
        let Some(i) = self.at(tab) else { return };
        let number = self.free_number(tab);
        let t = &mut self.tabs[i];
        let (doc, source) = empty();
        t.reset(doc, source);
        (t.buf.path, t.buf.stamp, t.buf.state, t.buf.crlf) = (None, None, State::Ready, true);
        (t.buf.wanted, t.buf.untitled) = (None, number);
        watch::unwatch(tab);
    }

    pub fn make_copy(&mut self, tab: u64) {
        let Some(i) = self.at(tab) else { return };
        let buf = &mut self.tabs[i].buf;
        if buf.state != State::ReadOnly {
            return;
        }
        buf.copy_asked = false;
        buf.state = State::Copying;
        buf.progress = Default::default();
        let token = buf.token;
        let of = Version::Content(token);
        let (cancel, progress) = (buf.cancel.clone(), buf.progress.clone());
        let (src, path, stamp, enc) = (buf.source.clone(), buf.path.clone(), buf.stamp, buf.doc.snapshot().enc);
        // An elevated encryption requirement changes no file identity.
        let protected = buf.backup_stamp();
        let protection = buf.protection.clone();
        let local_only = buf.local_only;
        let started = background::spawn(move || {
            let mut observed = false;
            let mut same = false;
            let r = file_read(|| {
                let encrypted = files::must_encrypt(protected, path.as_deref(), local_only)?;
                observed = !protected.is_some_and(|s| s.encrypted) && encrypted;
                if observed {
                    protection.require();
                }
                let copy = files::local_copy(&src, enc, &cancel, &|n| progress.store(n, Ordering::Relaxed), repaint_later(), encrypted || protection.required())?;
                same = same_original(stamp, path.as_deref().and_then(|p| Stamp::probe(p, local_only).ok()));
                Ok(copy)
            });
            deliver(tab, of, move |a, i| {
                if observed {
                    a.tabs[i].buf.observed_encryption(tab, token, path.as_deref(), stamp);
                }
                a.copy_ended(i, r, same);
            });
        });
        if let Err(e) = started {
            self.copy_ended(i, Err(e), true);
        }
    }

    fn copy_ended(&mut self, i: usize, r: io::Result<Arc<Source>>, same: bool) {
        let Tab { id: tab, buf, view, .. } = &mut self.tabs[i];
        match r {
            Ok(copy) => {
                // The copy has its own bytes, also starting at revision zero.
                view.invalidate_find();
                let doc = Document::new(Snapshot::from_source(copy.clone(), buf.doc.snapshot().enc));
                // The last handle of the original may be among these, on a share.
                let old = (std::mem::replace(&mut buf.doc, doc), std::mem::replace(&mut buf.source, copy));
                background::release_document(buf.path.as_deref(), old);
                let len = buf.doc.snapshot().len();
                view.caret = view.caret.min(len);
                view.anchor = view.anchor.min(len);
                view.shrunk(len);
                buf.state = State::Ready;
                buf.confirm_original |= !same;
                buf.message = if same {
                    "已建立本機副本，可以編輯".into()
                } else {
                    "已建立本機副本；原檔在複製期間有變動，存檔前請留意".into()
                };
            }
            Err(e) => {
                let tab = *tab;
                buf.state = State::ReadOnly;
                buf.changing = None;
                let saving = buf.save_after_copy.take().is_some();
                if saving {
                    (buf.saving, buf.saving_to) = (false, None);
                    buf.message.clear();
                    self.cancel_pending_save(tab);
                }
                let name = self.tabs[i].full_name();
                let note = if saving { "，未寫入目標檔案" } else { "" };
                self.ask(tab, Ask::error(crate::diagnostics::Stage::Copy, e.raw_os_error(), format!("無法建立本機副本{note}：{name}\n\n{e}")));
                return;
            }
        }
        self.after_copy(i, same);
        let b = &mut self.tabs[i].buf;
        if let Some((to, copy)) = b.save_after_copy.take() {
            b.saving = false;
            b.saving_to = None;
            let id = self.tabs[i].id;
            if !same || self.tabs[i].buf.state != State::Ready || self.tabs[i].view.pending_edits() {
                return self.give_up_saving(id, "無法確認大型檔案在複製期間沒有變動，未寫入目標。".into());
            }
            self.save(id, Some(to), copy);
        }
    }

    /// Starts counting wherever line numbers are unknown, one job for each tab.
    pub(crate) fn count_lines(&mut self) {
        for t in &mut self.tabs {
            let b = &mut t.buf;
            if let Counting::Running(stop, revision) = &b.counting {
                // Overtaken by an edit: it reports back and is then started again.
                if *revision != b.doc.revision() {
                    stop.store(true, Ordering::Relaxed);
                }
                continue;
            }
            // A conversion or save works on this very snapshot; count afterwards.
            if !b.lines_pending() || b.changing.is_some() || b.saving {
                continue;
            }
            let (tab, of) = (t.id, Version::Content(b.token));
            let (snap, stop) = (b.doc.snapshot().clone(), Arc::new(AtomicBool::new(false)));
            b.counting = Counting::Running(stop.clone(), b.doc.revision());
            let started = background::spawn(move || {
                let counted = snap.resolve(&stop);
                let sources = background::Sources::snapshots(&snap, counted.as_ref().ok());
                crate::app::deliver_sources(tab, of, sources, move |a, i| a.lines_counted(i, snap, counted));
            });
            if started.is_err() {
                b.counting = Counting::Failed;
                b.count_retry.failed(Instant::now());
                crate::separate::unavailable(&mut self.window_request, tab);
            }
        }
    }

    /// The timer's turn to try again what could not be read.
    pub(crate) fn recount_lines(&mut self, now: Instant) {
        for t in &mut self.tabs {
            if matches!(t.buf.counting, Counting::Failed) && !t.buf.count_retry.blocked(now) {
                t.buf.counting = Counting::Idle;
            }
        }
        self.count_lines();
    }

    fn lines_counted(&mut self, i: usize, snap: Snapshot, counted: io::Result<Snapshot>) {
        let b = &mut self.tabs[i].buf;
        let Counting::Running(_, revision) = std::mem::take(&mut b.counting) else {
            return background::Sources::snapshots(&snap, counted.as_ref().ok()).release((snap, counted));
        };
        let current = revision == b.doc.revision() && b.changing.is_none() && !b.saving;
        match &counted {
            Ok(counted) if current && b.doc.counted(&snap, counted.clone()) => {
                b.count_retry.succeeded();
                // What waited for line numbers can go on.
                self.window_loaded(i);
                self.position_if_ready(i);
            }
            // Stopped or overtaken work is not a failure of the file.
            Err(e) if current && e.kind() != io::ErrorKind::Interrupted => {
                b.counting = Counting::Failed;
                b.count_retry.failed(Instant::now());
                crate::separate::unavailable(&mut self.window_request, self.tabs[i].id);
            }
            _ => {}
        }
        // It may hold the last handle of a source that history has let go.
        background::Sources::snapshots(&snap, counted.as_ref().ok()).release((snap, counted));
    }

    pub(crate) fn compared(&mut self, i: usize, verified: bool) {
        let tab = self.tabs[i].id;
        let b = &mut self.tabs[i].buf;
        b.comparing = false;
        b.confirm_original = !verified;
        if verified && std::mem::take(&mut b.stale) {
            b.external = None;
        }
        b.message = if verified {
            "已更新路徑，移動後的檔案內容相同".into()
        } else {
            "無法確認移動前後內容相同，存檔前需確認".into()
        };
        let Some((revision, to)) = b.waiting_revision.take() else { return };
        b.saving = false;
        b.saving_to = None;
        if revision != b.doc.revision() || self.tabs[i].view.comp.is_some() {
            self.tabs[i].buf.message = "等候比對時內容已變更，請重新儲存".into();
            return self.cancel_pending_save(tab);
        }
        self.save(tab, to, false);
    }

    // ---- Saving --------------------------------------------------------------------

    /// Saving a copy writes a new name and never marks any revision as saved.
    pub fn save(&mut self, tab: u64, to: Option<PathBuf>, copy: bool) {
        self.start_save(tab, to, if copy { SaveMode::Copy } else { SaveMode::Normal });
    }

    pub(crate) fn replace_named_file(&mut self, tab: u64, request: Replacement) {
        let Some(i) = self.at(tab) else { return };
        let t = &self.tabs[i];
        if !t.is(request.version) || t.buf.path != request.original || t.buf.saving || t.buf.state != State::Ready {
            return self.give_up_saving(tab, "確認時文件或位置已變更，未取代檔案。".into());
        }
        self.start_save(tab, Some(request.path), SaveMode::Approved(request.target));
    }

    /// The answer "go on" to `Ask::Owner`.
    pub(crate) fn accept_owner(&mut self, tab: u64, request: Replacement) {
        let Some(i) = self.at(tab) else { return };
        let t = &self.tabs[i];
        // Consent survives the retry. Reject stale answers before recording it.
        if !t.is(request.version) || t.buf.path != request.original || t.buf.saving || t.buf.state != State::Ready
            || t.view.pending_edits() || !self.save_answer_is_current(tab)
        {
            return self.give_up_saving(tab, "確認時文件或位置已變更，沒有寫入。".into());
        }
        let Some(owner) = request.owner else {
            return self.give_up_saving(tab, "無法確認檔案擁有者，沒有寫入。".into());
        };
        self.tabs[i].buf.owner_consent = Some((request.path.clone(), owner));
        let mode = request.target.map_or(SaveMode::Normal, |target| SaveMode::Approved(Some(target)));
        self.start_save(tab, Some(request.path), mode);
    }

    /// Probe on a worker before the question. A Yes can never mean
    /// "whatever happens to be there by the time the answer is processed".
    fn changed_target(&mut self, i: usize, path: PathBuf, version: Version) {
        let t = &mut self.tabs[i];
        let tab = t.id;
        if !t.is(version) {
            return self.give_up_saving(tab, "核對時文件已變更，請重新儲存。".into());
        }
        // What was agreed to was the file as it then was.
        t.buf.owner_consent = None;
        let original = t.buf.path.clone();
        let local = t.buf.restrict_destination(&path);
        t.buf.saving = true;
        t.buf.saving_to = Some(path.clone());
        t.buf.message = "正在核對目標檔案…".into();
        let started = background::spawn(move || {
            let observed = file_read(|| files::FileVersion::capture(&path, local));
            deliver(tab, Version::Any, move |a, i| match observed {
                Ok(target) => a.offer_replacement(i, Replacement { path, target, owner: None, original, version }, true),
                Err(e) => a.cannot_confirm(i, e),
            });
        });
        if let Err(e) = started {
            self.cannot_confirm(i, e);
        }
    }

    fn cannot_confirm(&mut self, i: usize, e: io::Error) {
        let t = &mut self.tabs[i];
        (t.buf.saving, t.buf.saving_to) = (false, None);
        t.buf.message.clear();
        let tab = t.id;
        self.give_up_saving(tab, format!("無法核對檔案，未寫入。請重新儲存或另存新檔。\n\n{e}"));
    }

    fn offer_replacement(&mut self, i: usize, request: Replacement, changed: bool) {
        let t = &mut self.tabs[i];
        let tab = t.id;
        t.buf.end_publication();
        (t.buf.saving, t.buf.saving_to) = (false, None);
        t.buf.message.clear();
        if !t.is(request.version) || t.buf.path != request.original {
            return self.give_up_saving(tab, "核對時文件或位置已變更，未取代檔案。".into());
        }
        let request = Box::new(request);
        self.ask(tab, if changed { Ask::SaveChanged(request) } else { Ask::Replace(request) });
    }

    fn start_save(&mut self, tab: u64, to: Option<PathBuf>, mode: SaveMode) {
        let copy = matches!(mode, SaveMode::Copy);
        let approved = matches!(mode, SaveMode::Approved(_));
        let Some(i) = self.at(tab) else { return };
        if self.tabs[i].buf.saving {
            return;
        }
        if !self.save_answer_is_current(tab) {
            self.tabs[i].buf.message = "文件已改變，未套用先前的存檔選擇".into();
            self.cancel_pending_save(tab);
            return;
        }
        if self.tabs[i].view.pending_edits() {
            self.tabs[i].buf.message = "仍有輸入尚未完成，請等輸入完成後再存檔".into();
            self.cancel_pending_save(tab);
            return;
        }
        let buf = &mut self.tabs[i].buf;
        if let Some(name) = buf.fixed {
            buf.message = format!("「{name}」是唯讀內容，不能存檔");
            self.cancel_pending_save(tab);
            return;
        }
        // Neither a placeholder nor a partial original can represent the
        // edited document. A separate unnamed draft remains independently usable.
        if !buf.can_save() {
            buf.message = "文件尚未就緒，未寫入。請確認檔案讀取狀態後再試".into();
            self.cancel_pending_save(tab);
            return;
        }
        // Saving explicitly selects the current revision, not a delayed conversion.
        buf.cancel_change();
        let Some(path) = to.clone().or(buf.path.clone()) else {
            self.ask(tab, Ask::SaveAs);
            return;
        };
        // An original needing confirmation must first be independent
        // of the file it might replace. Only ready bytes can be approved.
        if buf.state == State::ReadOnly && (to.is_some() || buf.confirm_original) && !buf.comparing {
            if buf.source.index().is_none() || buf.guessing {
                return self.give_up_saving(tab, "請等檔案讀取完成後再存檔。".into());
            }
            // Reject obvious conflicts before making a potentially huge copy.
            // The normal path checks all names and identities again afterwards.
            if buf.same_name(&path) {
                if copy {
                    return self.give_up_saving(tab, "複本不能取代原檔，請換一個名稱。".into());
                }
                if buf.locked || buf.read_only {
                    return self.give_up_saving(tab, "檔案設為唯讀，請先解除唯讀或另存新檔。".into());
                }
                if !buf.doc.dirty() && !approved && !buf.confirm_original && buf.stamp.is_some() {
                    return self.finish(tab);
                }
            } else if buf.wanted.as_ref().is_some_and(|p| !buf.reloading && files::name_key(p) == files::name_key(&path))
                || self.held_elsewhere(tab, &path)
            {
                return self.refuse_save(tab, &path);
            }
            let buf = &mut self.tabs[i].buf;
            buf.saving = true;
            buf.saving_to = Some(path.clone());
            buf.save_after_copy = Some((path, copy));
            return self.make_copy(tab);
        }
        if (copy && buf.comparing) || (to.is_some() && buf.state != State::Ready) {
            return self.give_up_saving(tab, "請先完成讀取、比對或建立本機副本，再另存複本。".into());
        }
        if buf.comparing {
            buf.waiting_revision = Some((buf.doc.revision(), to));
            buf.saving = true;
            buf.saving_to = Some(path);
            buf.message = "正在比對移動後的檔案，核對完再儲存…".into();
            return;
        }
        let same = buf.same_name(&path);
        if same && copy {
            return self.give_up_saving(tab, "複本不能取代原檔，請換一個名稱。".into());
        }
        if same && (buf.read_only || buf.locked) {
            return self.give_up_saving(tab, "檔案設為唯讀，請先解除唯讀或另存新檔。".into());
        }
        // No fingerprint (e.g. a large private copy): compare the saved
        // snapshot under the final read lock. History can have been trimmed.
        let needs_bytes = same && !approved && buf.digest.is_none() && buf.stamp.is_some_and(|s| s.len != 0);
        let saved = if needs_bytes { buf.doc.saved_snapshot().cloned() } else { None };
        if same && !approved && (buf.confirm_original || buf.stamp.is_none() || (needs_bytes && saved.is_none())) {
            let version = Version::Revision(buf.token, buf.doc.revision());
            return self.changed_target(i, path, version);
        }
        if same && !buf.doc.dirty() && !approved {
            self.finish(tab);
            return;
        }
        let (mut held, mut loading) = (Vec::new(), Vec::new());
        if !same {
            // A reload belongs to the current document. A separate pending
            // open in this tab keeps its name even after saving the draft.
            if let Some(p) = buf.wanted.as_ref().filter(|_| !buf.reloading) {
                if files::name_key(p) == files::name_key(&path) {
                    return self.refuse_save(tab, &path);
                }
                loading.push(buf.probe(p));
            }
            if self.held_elsewhere(tab, &path) {
                return self.refuse_save(tab, &path);
            }
            for t in self.tabs.iter().filter(|t| t.id != tab) {
                let b = &t.buf;
                if let Some(p) = &b.path {
                    match b.stamp {
                        Some(stamp) => held.push((stamp, b.probe(p))),
                        None => loading.push(b.probe(p)),
                    }
                }
                loading.extend(b.pending_paths().map(|p| b.probe(p)));
            }
        }
        let buf = &mut self.tabs[i].buf;
        buf.saving_to = Some(path.clone());
        buf.saving = true;
        buf.omit_save = false;
        buf.message = "正在存檔…".into();
        let expect = match mode {
            SaveMode::Approved(target) => target,
            SaveMode::Normal if same => buf.stamp.map(|stamp| files::FileVersion { stamp, digest: buf.digest }),
            _ => None,
        };
        let (opened, own) = (buf.stamp, buf.path.clone());
        let protected_name = buf.read_only || buf.locked;
        let confirm_alias = !same && (!approved && buf.confirm_original || protected_name);
        let local_only = buf.local_only;
        let source_protection = buf.protection.clone();
        if !copy {
            buf.publishing = Some((buf.doc.revision(), source_protection.required()));
        }
        // A copy inherits the source requirement but cannot change it.
        let protection = if copy {
            Arc::new(crate::protection::Protection::new(buf.protection.required()))
        } else {
            buf.protection.clone()
        };
        let accept_owner = buf.owner_approval(&path).cloned();
        let cancel = buf.cancel.clone();
        let source_required = source_protection.required() || opened.is_some_and(|s| s.encrypted);
        if source_required || expect.is_some_and(|v| v.stamp.encrypted) {
            protection.require();
        }
        let (snap, id, token) = (buf.doc.snapshot().clone(), buf.doc.revision(), buf.token);
        let name = plain(&path.to_string_lossy());
        let attempt = SaveAttempt { tab, path: path.clone(), copy, revision: id, token };
        let started = attempt.start(move || {
            // Save As through a second name cannot bypass the check.
            if let Some(old) = own.as_ref().filter(|_| confirm_alias) {
                let refused = match Probe::new(&path, false).same_file(&Probe::new(old, local_only)) {
                    Some(false) => None, // Includes a known missing destination.
                    Some(true) if protected_name => Some(SaveError::Io(io::Error::other("這是唯讀文件的另一個名稱，沒有寫入"))),
                    Some(true) => Some(SaveError::Changed),
                    None => Some(SaveError::Io(io::Error::other("無法確認目標與原檔是否為同一檔案，沒有寫入。請換一個新名稱。"))),
                };
                if let Some(why) = refused {
                    deliver(tab, Version::Any, move |a, i| a.save_ended(i, Err(why), path, copy, id, token));
                    return;
                }
            }
            let elsewhere = if same { Elsewhere::No } else { files::open_elsewhere(&path, &held, loading) };
            let refused = match elsewhere {
                Elsewhere::No => None,
                Elsewhere::Yes => Some(SaveError::OpenElsewhere),
                Elsewhere::Unsure => Some(SaveError::MaybeElsewhere),
                Elsewhere::NoAnswer => Some(SaveError::NoAnswer),
            };
            if let Some(why) = refused {
                deliver(tab, Version::Any, move |a, i| a.save_ended(i, Err(why), path, copy, id, token));
                return;
            }
            // Get the destination version after any long copy. The native
            // dialog selected a name only. An absent file stays create-only.
            if !same && !approved && !copy {
                match files::FileVersion::capture(&path, false) {
                    Ok(Some(target)) => {
                        let request = Replacement { path, target: Some(target), owner: None, original: own, version: Version::Revision(token, id) };
                        deliver(tab, Version::Any, move |a, i| a.offer_replacement(i, request, false));
                        return;
                    }
                    Ok(None) => {}
                    Err(e) => {
                        deliver(tab, Version::Any, move |a, i| a.save_ended(i, Err(e.into()), path, false, id, token));
                        return;
                    }
                }
            }
            // An already protected source stays protected. A destination
            // requirement alone says nothing about the source or its drafts.
            if source_protection.required() {
                protection.require();
            }
            let (observed, unavailable) = if protection.required() {
                (false, false)
            } else {
                match files::save_source_encryption(own.as_deref(), local_only) {
                    Ok(current) => (current == Some(true), current.is_none()),
                    Err(e) => {
                        let refused = Err(SaveError::SourceEncryption(e));
                        deliver(tab, Version::Any, move |a, i| a.save_ended(i, refused, path, copy, id, token));
                        return;
                    }
                }
            };
            if observed {
                // A copy's destination cannot raise the original's policy,
                // but a real source observation also protects queued drafts.
                source_protection.require();
                protection.require();
            }
            let r = if let Some(expected) = expect {
                let options = files::SaveOptions { local_only: same && local_only, owner: accept_owner.as_ref(), cancel: Some(&cancel) };
                files::save_checked(&snap, &path, expected, saved.as_ref(), &protection, options)
            } else if same && local_only {
                crate::instance::local::pin_for_save(&path)
                    .map_err(SaveError::from)
                    .and_then(|pin| files::save_new_local(&snap, pin, &protection))
            } else {
                files::save_new(&snap, &path, &protection)
            };
            let replaced = approved && matches!(r, Err(SaveError::Changed));
            let r = match r {
                Err(SaveError::Changed) if approved => Err(SaveError::Io(std::io::Error::other("確認後目標已變更，請重新儲存或另存新檔"))),
                // Only an approved target has to be remembered for the retry.
                Err(SaveError::Owner(target, owner)) => Err(SaveError::Owner(target.filter(|_| approved), owner)),
                other => other,
            };
            // Whatever the tab holds by now, its save is over.
            deliver(tab, Version::Any, move |a, i| {
                if observed {
                    a.tabs[i].buf.observed_encryption(tab, token, own.as_deref(), opened);
                }
                if replaced {
                    a.tabs[i].buf.owner_consent = None;
                }
                a.save_result(i, r, path, copy, (id, token), unavailable)
            });
        });
        if let Err(e) = started {
            let buf = &mut self.tabs[i].buf;
            (buf.saving, buf.saving_to) = (false, None);
            buf.message.clear();
            if !copy {
                buf.end_publication();
            }
            self.stop_save(tab, e.raw_os_error(), format!("無法開始存檔：{name}\n您的內容仍在編輯器中。\n\n{e}"));
        } else if !copy {
            // The selected revision must survive the next keystroke
            // even if the background result has not reached us yet.
            self.tabs[i].buf.doc.break_group();
        }
    }

    pub(crate) fn held_elsewhere(&self, tab: u64, path: &Path) -> bool {
        let key = files::name_key(path);
        let mut held = self.tabs.iter().filter(|t| t.id != tab).flat_map(|t| t.buf.held_paths());
        held.any(|p| files::name_key(p) == key)
    }
    fn refuse_save(&mut self, tab: u64, path: &Path) {
        let name = plain(&path.to_string_lossy());
        self.give_up_saving(
            tab,
            format!("無法存到 {name}\n這個檔案正在開啟，或已由另一個頁籤使用。請等候操作完成。若已開啟，請先關閉那個頁籤，或換一個名稱再存。\n檔案沒有被寫入，您的內容仍在編輯器中。"),
        );
    }
    /// A save that did not happen: whatever waited for it is called off, as by Cancel.
    #[track_caller]
    fn give_up_saving(&mut self, tab: u64, why: String) {
        self.stop_save(tab, None, why);
    }

    fn cancel_pending_save(&mut self, tab: u64) {
        if let Some(i) = self.at(tab) {
            self.tabs[i].buf.after = None;
        }
        if self.round.as_ref().is_some_and(|r| r.plan.covers(tab)) {
            self.call_off();
        }
    }

    #[track_caller]
    fn stop_save(&mut self, tab: u64, code: Option<i32>, why: String) {
        self.cancel_pending_save(tab);
        self.ask(tab, Ask::error(crate::diagnostics::Stage::Save, code, why));
    }
    /// `id` and `token` tell which content was written.
    pub(crate) fn save_ended(&mut self, i: usize, r: Result<files::FileVersion, SaveError>, path: PathBuf, copy: bool, id: u64, token: u64) {
        self.save_result(i, r, path, copy, (id, token), false)
    }

    fn save_result(
        &mut self, i: usize, r: Result<files::FileVersion, SaveError>, path: PathBuf, copy: bool,
        (id, token): (u64, u64), source_unavailable: bool,
    ) {
        let notice = if source_unavailable { "，無法確認原檔目前的加密狀態，已沿用原有保護要求" } else { "" };
        let (tab, buf) = (self.tabs[i].id, &mut self.tabs[i].buf);
        let backup_stamp = buf.backup_stamp();
        if !copy {
            buf.end_publication();
        }
        let code = match &r {
            Err(SaveError::Io(e) | SaveError::NoTemp(e) | SaveError::SourceEncryption(e) | SaveError::Unconfirmed(e, _)) => e.raw_os_error(),
            _ => None,
        };
        (buf.saving, buf.saving_to) = (false, None);
        buf.message.clear();
        if buf.token != token {
            // Another document has taken this one's place; there is nothing to mark.
            if let Err(e) = r {
                let why = save_failed(&path, e);
                self.stop_save(tab, code, format!("{why}\n\n這個頁籤的內容在存檔期間已經換過，請確認檔案的內容。"));
            }
            return self.advance();
        }
        // A reload started before a possible switch must not replace the
        // document even when the save acknowledgement never arrived.
        let cancel_reload = !copy && matches!(r, Ok(_) | Err(SaveError::Unconfirmed(..)))
            && buf.reloading && buf.wanted.take().is_some();
        if cancel_reload {
            buf.opening += 1;
            buf.reloading = false;
        }
        match r {
            Ok(_) if copy => {
                buf.message = format!("已另存複本，原檔與修改狀態不變{notice}");
                self.advance();
            }
            Ok(files::FileVersion { stamp, digest }) => {
                buf.doc.saved(id);
                if buf.owner_approval(&path).is_none() {
                    buf.owner_consent = None;
                }
                buf.local_only &= buf.same_name(&path);
                buf.path = Some(path.clone());
                if !buf.omit_save && !buf.temporary {
                    self.recent_files.add(&path);
                }
                buf.stamp = Some(stamp);
                buf.digest = digest;
                buf.confirm_original = false;
                // A successful write of an older revision says nothing
                // about the draft checked during quit. Even on an exact
                // save, clearing a warning must not revive its receipt on Undo.
                if !buf.doc.dirty() && buf.backup_warning.take().is_some() {
                    buf.receipt = None;
                }
                buf.external = None;
                buf.stale = false;
                buf.locked = false;
                buf.message = "已存檔".into();
                if cancel_reload {
                    buf.message = "已存檔；先前要求的重新載入已取消".into();
                }
                if buf.doc.dirty() {
                    buf.message.push_str("，仍有未儲存的修改");
                }
                buf.message.push_str(notice);
                watch::watch(tab, buf.token, path, stamp, buf.local_only);
                // Typing during the save leaves changes that are not on disk, which
                // whatever waits for the save asks about again.
                if let Some(next @ After::Open(_)) = buf.after.take() {
                    self.leave(tab, next);
                }
                self.advance();
            }
            Err(SaveError::Changed) if copy => self.give_up_saving(tab, "複本目標已存在或已變更，沒有寫入。請換一個名稱。".into()),
            Err(SaveError::Changed) => self.changed_target(i, path, Version::Revision(token, id)),
            Err(SaveError::Owner(target, owner)) => {
                buf.owner_consent = None;
                let version = Version::Revision(token, id);
                let original = buf.path.clone();
                self.ask(tab, Ask::Owner(Box::new(Replacement { path, target: target.map(|v| *v), owner: Some(owner), original, version })));
            }
            Err(e @ SaveError::Unconfirmed(..)) => {
                // The old saved revision might no longer be on disk,
                // even if Undo reached it before this reply arrived.
                if !copy {
                    buf.doc.unsaved();
                    buf.set_backup_stamp(tab, backup_stamp);
                    buf.confirm_original = buf.path.is_some();
                }
                let mut why = save_failed(&path, e);
                if cancel_reload {
                    why.push_str("\n先前要求的重新載入已取消。");
                }
                self.stop_save(tab, code, why);
            }
            Err(e @ SaveError::SourceEncryption(_)) => self.stop_save(tab, code, save_failed(&path, e)),
            Err(SaveError::NoTemp(e)) => self.stop_save(tab, code, format!("無法安全存檔，原檔與編輯內容均已保留。請另存新檔。\n\n{e}")),
            Err(SaveError::OpenElsewhere) => self.refuse_save(tab, &path),
            Err(SaveError::MaybeElsewhere) => {
                let name = plain(&path.to_string_lossy());
                self.give_up_saving(tab, format!("無法存到 {name}\n無法判斷它和另一個頁籤裡的檔案是否相同，請確認目的檔可讀取及連線正常。為免蓋掉它，沒有寫入。\n若有其他頁籤使用這個檔案，請關閉那個頁籤再存一次，或換一個名稱存檔。\n您的內容仍在編輯器中。"));
            }
            Err(SaveError::NoAnswer) => {
                let name = plain(&path.to_string_lossy());
                self.give_up_saving(tab, format!("無法存到 {name}\n目的檔或另一個頁籤的檔案所在位置沒有回應，無法確認是不是同一個檔案。為免蓋掉它，沒有寫入。\n請確認網路或磁碟的連線後再存一次，或換一個名稱存檔。\n您的內容仍在編輯器中。"));
            }
            Err(SaveError::Io(e)) => {
                let name = plain(&path.to_string_lossy());
                self.stop_save(tab, code, format!("存檔失敗：{name}\n您的內容仍在編輯器中。\n\n{e}"));
            }
        }
    }
    fn reload_blocked(&mut self, i: usize, after: &After) -> bool {
        if !matches!(after, After::Open(_)) {
            return false;
        }
        let t = &mut self.tabs[i];
        if t.buf.saving || t.view.pending_edits() {
            t.buf.message = "檔案操作或輸入尚未完成，沒有重新載入".into();
            return true;
        }
        false
    }

    /// Runs `after`, asking first if there are unsaved changes.
    pub fn leave(&mut self, tab: u64, after: After) {
        let Some(i) = self.at(tab) else { return };
        if self.reload_blocked(i, &after) {
            return;
        }
        if self.tabs[i].buf.dormant_draft() {
            self.activate(tab);
            self.resume_file();
            return;
        }
        let buf = &mut self.tabs[i].buf;
        buf.after = Some(after.clone());
        if buf.doc.dirty() {
            self.ask(tab, Ask::Dirty(after));
        } else {
            self.finish(tab);
        }
    }
    /// The answer to that question: save first, or drop the changes.
    fn blocked_answer(&mut self, i: usize, after: &After) -> bool {
        if !self.reload_blocked(i, after) {
            return false;
        }
        let waiting = &mut self.tabs[i].buf.after;
        if matches!((&*waiting, after), (Some(After::Open(a)), After::Open(b)) if a.as_os_str() == b.as_os_str()) {
            *waiting = None;
        }
        true
    }

    pub fn save_then(&mut self, tab: u64, after: After) {
        let Some(i) = self.at(tab) else { return };
        if self.blocked_answer(i, &after) {
            return;
        }
        self.tabs[i].buf.after = Some(after);
        self.save(tab, None, false);
    }
    pub fn discard_then(&mut self, tab: u64, after: After) {
        let Some(i) = self.at(tab) else { return };
        if matches!(after, After::Close) {
            let content = self.tabs[i].facts().content;
            if let Some(round) = &mut self.round {
                round.plan.drop_changes(tab, content);
            }
            return self.advance();
        }
        if self.blocked_answer(i, &after) {
            return;
        }
        let buf = &mut self.tabs[i].buf;
        buf.after = Some(after);
        self.finish(tab);
    }
    /// A question was answered with no: stay.
    pub fn stay(&mut self, tab: u64) {
        let Some(i) = self.at(tab) else { return };
        self.tabs[i].buf.after = None;
        self.call_off();
    }
    pub fn finish(&mut self, tab: u64) {
        let Some(i) = self.at(tab) else { return };
        let buf = &mut self.tabs[i].buf;
        if buf.saving {
            // Never stop in the middle of writing a file; the save calls this again.
            return;
        }
        match buf.after.take() {
            Some(After::Close) => self.advance(),
            Some(After::Open(p)) => {
                let keep = buf.same_name(&p);
                self.open(tab, p, keep)
            }
            None => {}
        }
    }
}

/// For an inconclusive save or a document no longer there to ask about.
fn save_failed(path: &Path, e: SaveError) -> String {
    let name = plain(&path.to_string_lossy());
    let why = match e {
        SaveError::Unconfirmed(e, left) if left.is_empty() => {
            return format!("無法確認是否已存檔：{name}\n請先核對目標檔案。\n\n{e}");
        }
        SaveError::Unconfirmed(e, left) => {
            return format!("無法確認是否已存檔：{name}\n請先核對目標檔案。同一資料夾中可能留有暫存檔 {left}。\n\n{e}");
        }
        SaveError::Owner(..) => "這個檔案屬於其他使用者".into(),
        SaveError::SourceEncryption(e) => format!("無法確認原檔目前的加密狀態，沒有寫入。請確認原檔的存取權限與連線。\n\n{e}"),
        SaveError::Changed => "這個檔案已被其他程式修改或移除".into(),
        SaveError::NoTemp(e) => format!("無法用安全的方式存檔：{e}"),
        SaveError::OpenElsewhere | SaveError::MaybeElsewhere | SaveError::NoAnswer => "它可能正在開啟，或已由另一個頁籤使用".into(),
        SaveError::Io(e) => e.to_string(),
    };
    format!("存檔失敗：{name}\n\n{why}")
}

#[cfg(test)]
mod tests;
