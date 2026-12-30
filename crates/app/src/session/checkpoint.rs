//! A backup belongs to one immutable revision of one tab. A prepared
//! file is not a receipt until the referencing session has been synced.
use super::*;
use crate::files::{self, store::backup::{BatchFiles, Remaining, Saved, Unverified}};
use fastedit_core::session::recordable;
use crate::tab::{Buffer, Version};
use fastedit_core::SMALL_FILE;
use std::sync::{Weak, mpsc};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, Debug)]
pub(crate) struct Receipt {
    pub revision: u64,
    pub source: u64,
    pub saved: Saved,
}

impl Buffer {
    pub fn dormant_draft(&self) -> bool {
        matches!(self.parked, Some(Parked::Draft(_)))
    }

    pub fn protected(&self) -> bool {
        self.dormant_draft()
            || (self.backup_warning.is_none()
                && self.receipt.is_some_and(|r| {
                    r.revision == self.doc.revision() && r.source == self.source.id()
                        && (r.saved.encrypted
                            || (!self.backup_stamp().is_some_and(|s| s.encrypted) && !r.saved.requires_encryption()))
                }))
    }
}

/// What is left to do for a sign-out once the write under way has ended.
pub(super) enum Ending {
    /// That write began earlier: make another one.
    Again(Weak<()>),
    /// Ask about whatever it did not protect.
    Ask(Weak<()>),
}

type Completion = Box<dyn FnOnce(&mut App) + Send>;

/// The normal queue wake and the final sign-out may race to collect the
/// same write. A late wake must not take a newer writer's completion.
struct Writer {
    ticket: Arc<()>,
    reply: mpsc::Receiver<Completion>,
    purge: bool,
    recent: bool,
}

/// Drop the last sender before waking the UI, including when a worker
/// unwinds. A disconnected channel must not look like a pending write.
struct Reply {
    ticket: Arc<()>,
    send: Option<mpsc::Sender<Completion>>,
}

impl Drop for Reply {
    fn drop(&mut self) {
        drop(self.send.take());
        let ticket = self.ticket.clone();
        post(move |a| {
            if a.journal.schedule.writer.as_ref().is_some_and(|w| Arc::ptr_eq(&w.ticket, &ticket))
                && a.receive_checkpoint(Duration::ZERO)
            {
                a.writing_ended();
                a.advance();
            }
        });
    }
}

#[derive(Default)]
pub(super) struct Schedule {
    pending: Vec<(u64, u64, u64)>,
    first: Option<Instant>,
    change: Option<Instant>,
    writer: Option<Writer>,
}

impl Schedule {
    /// The timer ticks every 530 ms. Reserve two ticks for detecting an
    /// edit and dispatching a write, even if input never stops.
    fn due(&mut self, changes: Vec<(u64, u64, u64)>, largest: u64, now: Instant) -> bool {
        if changes.is_empty() {
            *self = Self::default();
            return false;
        }
        if self.pending != changes {
            self.pending = changes;
            self.change = Some(now);
        }
        let idle = match largest {
            0..=1_048_576 => 500,
            1_048_577..=16_777_216 => 1500,
            16_777_217..=SMALL_FILE => 3000,
            _ => 4500,
        };
        let first = *self.first.get_or_insert(now);
        now.duration_since(first) >= Duration::from_millis(5800)
            || self.change.is_some_and(|last| now.duration_since(last) >= Duration::from_millis(idle))
    }
}

struct Work {
    index: usize,
    tab: u64,
    token: u64,
    revision: u64,
    original: Option<PathBuf>,
    local_only: bool,
    stamp: Option<Stamp>,
    encrypted: bool,
    /// Seen without encryption when it was opened.
    opened_plain: bool,
    /// The look at the original did not say whether it is encrypted now.
    unknown: bool,
    probing: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
    protection: Arc<crate::protection::Protection>,
    current: bool,
    snap: Snapshot,
    source: Arc<Source>,
    previous: Option<Receipt>,
    verify_base: bool,
    // The older, still-published draft if this revision cannot be written.
    fallback: Option<Entry>,
}

struct Batch {
    record: Session,
    work: Vec<Work>,
    unverified: Unverified,
    unrecorded: Vec<(u64, &'static str)>,
}

struct Upgrade {
    tab: u64,
    token: u64,
    path: PathBuf,
    stamp: Option<Stamp>,
}

#[derive(Default)]
struct Report {
    receipts: Vec<(u64, u64, Receipt)>,
    encrypted: Vec<Upgrade>,
    failed: Vec<(u64, u64, String)>,
    cleanup: Option<String>,
    recent_warning: Option<String>,
    unsure: bool,
    left: Option<Remaining>,
}

/// Held by the one look at an original that has not come back yet.
struct Probing(Arc<AtomicBool>);

impl Drop for Probing {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl Batch {
    /// Never wait for an unavailable share while holding the store lock.
    /// A single, bounded window covers every probe. Unknown requires EFS.
    fn probe(&mut self, report: &mut Report) {
        // Rendezvous makes a late send unambiguous, even at the deadline.
        let (send, receive) = mpsc::sync_channel(0);
        let start = Instant::now();
        for (i, w) in self.work.iter_mut().enumerate() {
            if w.encrypted || w.current {
                continue;
            }
            let Some(path) = w.original.clone() else { continue };
            w.encrypted = true;
            w.unknown = true;
            // An unreachable share must not collect one job per checkpoint.
            if w.probing.swap(true, Ordering::AcqRel) {
                continue;
            }
            let pending = Probing(w.probing.clone());
            let send = send.clone();
            let (stamp, local_only) = (w.stamp, w.local_only);
            let (tab, token, protection) = (w.tab, w.token, w.protection.clone());
            let _ = background::open_job(&path.clone(), tab, move || {
                let found = files::must_encrypt(stamp, Some(&path), local_only);
                if matches!(found, Ok(true)) {
                    protection.require();
                }
                if let Err(mpsc::SendError((_, Ok(true)))) = send.send((i, found)) {
                    // The batch stopped waiting. Update only the same
                    // original, including its current protection object.
                    post(move |a| {
                        if let Some(i) = a.at(tab) {
                            a.tabs[i].buf.observed_encryption(tab, token, Some(&path), stamp);
                        }
                    });
                }
                drop(pending);
            });
        }
        drop(send);
        let wait = Duration::from_millis(500);
        while let Ok((i, encrypted)) = receive.recv_timeout(wait.saturating_sub(start.elapsed())) {
            let w = &mut self.work[i];
            w.encrypted = encrypted.as_ref().copied().unwrap_or(true);
            w.unknown = encrypted.is_err();
            // A live EFS observation follows the content, even after a
            // disconnect. Encryption inherited by the backup directory
            // alone says nothing about the original.
            if matches!(encrypted, Ok(true)) {
                if let Some(path) = w.original.take() {
                    report.encrypted.push(Upgrade { tab: w.tab, token: w.token, path, stamp: w.stamp });
                }
                // A crash can occur before the UI observes the result. Record
                // the decision now, without attaching a name or file ID to
                // a draft whose original could not be recorded.
                let entry = &mut self.record.tabs[w.index];
                entry.stamp.get_or_insert_default().encrypted = true;
                entry.confirm_original |= entry.path.is_some();
            }
        }
    }

    /// Serialize immutable snapshots on the store thread, before changing
    /// the session. An inaccessible volume or EFS failure in one tab must
    /// not stop the others from receiving their backups.
    fn write(&mut self, store: &mut Store, report: &mut Report, files: &mut BatchFiles) -> io::Result<()> {
        let mut work = std::mem::take(&mut self.work);
        // Reusable receipts usually need only the final session commit.
        // Leave them unlocked while other tabs write large drafts.
        work.sort_by_key(|w| w.current);
        // Start guarding each plain draft only when we reach it. A save
        // in a later tab need not wait for earlier drafts to be staged.
        let mut plain = Vec::new();
        let mut omit = Vec::new();
        for w in &work {
            let mut blocked = None;
            if !w.encrypted {
                match w.protection.checkpoint() {
                    Ok(Some(guard)) => plain.push(guard),
                    Ok(None) => {}
                    Err(e) => blocked = Some(e),
                }
            }
            let required = w.protection.required();
            if required {
                let entry = &mut self.record.tabs[w.index];
                entry.stamp.get_or_insert_default().encrypted = true;
                entry.confirm_original |= entry.path.is_some() && !w.stamp.is_some_and(|s| s.encrypted);
            }
            let inherited = w.previous.is_some_and(|r| r.saved.requires_encryption());
            let encrypted = w.encrypted || required || inherited;
            if blocked.is_none() && w.current && (!encrypted || w.previous.is_some_and(|r| r.saved.encrypted)) {
                continue;
            }
            let verify = |previous| store.check_backup_while(previous, w.snap.enc, encrypted, &w.cancel);
            let mut stage = |protect, reuse| {
                store.stage_backup_while(&w.snap, &w.source, protect, reuse, files, &w.cancel)
            };
            let mut saved = if let Some(e) = blocked {
                Err(e)
            } else if let Some(previous) = w.previous
                .filter(|r| r.revision == w.revision && (!encrypted || r.saved.encrypted))
                .map(|r| r.saved)
            {
                // A receipt alone cannot prove that the file still exists.
                match verify(previous) {
                    Ok(()) => Ok(previous),
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => Err(e),
                    Err(_) => stage(encrypted, None),
                }
            } else {
                // A new revision can still refer to an older base. Do
                // not trust its timestamps as the last check before exit.
                let reuse = w.previous.and_then(|r| {
                    let base = r.saved.base?;
                    // Verify the old pair under its actual protection.
                    // save_base_while enforces the new requirement before
                    // reusing a copy, even when the draft was plain.
                    if w.verify_base && store.check_backup_while(r.saved, w.snap.enc, false, &w.cancel).is_err() {
                        return None;
                    }
                    Some(base)
                });
                stage(encrypted, reuse)
            };
            // Only a guess asked for encryption, and this computer or disk
            // cannot provide it: a plain draft is better than none.
            if w.unknown && w.opened_plain && !required && !inherited
                && saved.as_ref().is_err_and(|e| e.kind() != io::ErrorKind::Interrupted && store.cannot_encrypt(e))
            {
                match w.protection.checkpoint() {
                    Ok(Some(guard)) => {
                        plain.push(guard);
                        saved = stage(false, None);
                    }
                    Ok(None) => {}
                    Err(e) => saved = Err(e),
                }
            }
            match saved {
                Ok(saved) => {
                    let entry = &mut self.record.tabs[w.index];
                    entry.backup = Some(saved.id);
                    if let Some(old) = w.fallback.as_ref().filter(|old| old.backup != entry.backup) {
                        entry.previous_backup = old.backup;
                    }
                    report.receipts.push((w.tab, w.token, Receipt { revision: w.revision, source: w.source.id(), saved }));
                }
                Err(e) => {
                    // The old document may have been closed or replaced
                    // while we scanned it. Keep its last committed entry.
                    if e.kind() != io::ErrorKind::Interrupted || !w.cancel.load(Ordering::Relaxed) {
                        crate::diagnostics::failure(crate::diagnostics::Stage::Backup, e.raw_os_error());
                        report.failed.push((w.tab, w.token, format!("未能備份最新修改，請先存檔（{e}）")));
                    }
                    if let Some(mut old) = w.fallback.clone() {
                        if let Some(id) = old.backup {
                            self.unverified.track(id, &w.cancel);
                        }
                        let new = &self.record.tabs[w.index];
                        old.mark = new.mark;
                        // Do not apply the new EFS stamp to an older plain
                        // draft. It must remain readable even if the app
                        // exits before it receives the failure notification.
                        if old.backup.is_some() && new.stamp.is_some_and(|s| s.encrypted) {
                            old.encrypt_next = !old.stamp.is_some_and(|s| s.encrypted);
                            old.confirm_original |= old.path.is_some();
                        }
                        self.record.tabs[w.index] = old;
                    } else {
                        omit.push(w.index);
                    }
                }
            }
        }
        omit.sort_unstable();
        for index in omit.into_iter().rev() {
            self.record.tabs.remove(index);
            if index < self.record.active {
                self.record.active -= 1;
            }
        }
        self.record.active = self.record.active.min(self.record.tabs.len().saturating_sub(1));
        store.write_checked(&self.record, &self.unverified)
    }
}

// A prior receipt can survive Save As. Its bytes belong to
// neither the old path nor the new one after the name changes.
fn retained_entry(tab: &Tab, kept: &Entry, number: impl FnOnce() -> u32) -> Entry {
    let b = &tab.buf;
    let mut previous = Entry { mark: tab.mark, ..kept.clone() };
    if previous.path.as_deref().map(std::ffi::OsStr::new) != b.path.as_deref().map(Path::as_os_str) {
        previous.path = None;
        // A named tab's old number may already be in use.
        previous.untitled = number();
        previous.stamp = detached_stamp(previous.stamp.map(Into::into)).map(Into::into);
        previous.digest = None;
        previous.confirm_original = false;
        previous.local_only = false;
    }
    if previous.backup.is_some() && b.backup_stamp().is_some_and(|s| s.encrypted)
        && !previous.stamp.is_some_and(|s| s.encrypted)
    {
        previous.encrypt_next = true;
        previous.confirm_original |= previous.path.is_some();
    }
    previous
}

impl App {
    fn dirty_for_backup(&self, tab: &Tab) -> bool {
        tab.buf.needs_backup() && !tab.buf.temporary && !self.journal.backup_off && !tab.buf.protected()
    }

    fn backup_due(&mut self, now: Instant) -> bool {
        let mut largest = 0;
        let changed = self
            .tabs
            .iter()
            .filter(|t| self.dirty_for_backup(t))
            .map(|t| {
                largest = largest.max(t.buf.doc.snapshot().len());
                (t.id, t.buf.token, t.buf.doc.revision())
            })
            .collect();
        self.journal.schedule.due(changed, largest, now)
    }

    fn prepare(&self, check_receipts: bool) -> io::Result<Batch> {
        let mut record = Session::default();
        let mut work = vec![];
        let mut unverified = Unverified::default();
        let mut unrecorded = vec![];
        // Numbers for drafts that lose their name here, unlike any in use.
        let mut taken: HashSet<u32> = self.tabs.iter()
            .filter(|t| t.buf.path.is_none() && t.buf.fixed.is_none())
            .map(|t| t.buf.untitled)
            .collect();
        let mut free = 1..=u32::MAX;
        let mut number = || free.find(|n| taken.insert(*n)).unwrap_or(1);
        let published: std::collections::HashMap<_, _> = self.journal.last.iter()
            .flat_map(|s| &s.tabs)
            .filter_map(|e| Some((e.backup?, e)))
            .collect();
        for (i, tab) in self.tabs.iter().enumerate() {
            let b = &tab.buf;
            if b.temporary {
                continue;
            }
            // A confirmed "do not save" applies to this revision alone.
            let given_up = self.leaving.as_ref().is_some_and(|plan| b.doc.dirty() && !plan.asks(tab.id, tab.facts()));
            let draft = b.needs_backup() && !given_up && (!self.journal.backup_off || b.dormant_draft());
            // The bytes typed in an empty tab while open is pending do
            // not belong to the file we have not yet seen.
            let separate = draft && b.path.is_none() && b.wanted().is_some();
            // A name the record cannot hold exactly would point it elsewhere,
            // or have the whole record refused. It costs this tab its name, nobody else.
            let unspeakable = tab.file().is_some_and(|p| !p.to_str().is_some_and(recordable));
            let mut entry = if separate || unspeakable { None } else { tab.session_entry()? };
            if unspeakable {
                unrecorded.push((tab.id, if draft && !separate {
                    "檔名無法寫進工作階段，備份不含路徑，還原後會是未命名文件"
                } else {
                    "檔名無法寫進工作階段，這個檔案不會列入工作階段"
                }));
            }
            let old = match b.parked {
                Some(Parked::Draft(id)) => Some(id),
                _ => b.receipt.map(|r| r.saved.id),
            }.and_then(|id| published.get(&id).copied());
            // An interrupted switch-off can leave a recoverable draft even
            // though settings already say "off". Retain only that published
            // revision, never back up new input or give it a fresh receipt.
            let retained = old.filter(|_| {
                self.journal.backup_off && !self.journal.purge_backups && b.needs_backup()
                    && !given_up && !b.dormant_draft()
            });
            if let Some(kept) = retained {
                if let Some(id) = kept.backup { unverified.track(id, &b.cancel); }
                entry = Some(retained_entry(tab, kept, &mut number));
            } else if draft && b.parked.is_some() && !b.dormant_draft() {
                // Nothing has been read, so there is nothing to draft. Keep
                // what was published last for this tab.
                let path = b.path.as_ref().and_then(|p| p.to_str());
                let last = self.journal.last.iter().flat_map(|s| &s.tabs);
                let kept = old.or_else(|| last.into_iter().find(|e| path.is_some() && e.path.as_deref() == path));
                if let Some(kept) = kept {
                    if let Some(id) = kept.backup { unverified.track(id, &b.cancel); }
                    entry = Some(retained_entry(tab, kept, &mut number));
                }
                if !b.protected() {
                    unrecorded.push((tab.id, "內容尚未讀取，工作階段沿用上一次的紀錄"));
                }
            } else if draft {
                let e = entry.get_or_insert_with(Entry::default);
                // A clean revision only needs a draft if another revision
                // may already be on disk. Require confirmation after restart.
                // A dormant draft is still the old file. Its upgrade takes
                // effect only after reading it under the original rules.
                let stamp = if b.dormant_draft() { b.stamp } else { b.backup_stamp() };
                e.confirm_original |= e.path.is_some() && (!b.doc.dirty() || stamp != b.stamp);
                e.mark = tab.mark;
                e.untitled = b.untitled;
                e.stamp = if e.path.is_some() { stamp } else { detached_stamp(stamp) }.map(Into::into);
                e.enc = Some(b.doc.snapshot().enc);
                e.crlf = b.crlf;
                (e.top, e.caret, e.anchor, e.x) = (tab.view.top, tab.view.caret, tab.view.anchor, clamp_x(tab.view.x));
                if unspeakable && !separate {
                    (e.path, e.digest, e.confirm_original, e.local_only) = (None, None, false, false);
                    if b.path.is_some() || b.wanted().is_some() {
                        e.untitled = number();
                    }
                }
                e.previous_backup = old.and_then(|e| e.previous_backup);
                match b.parked {
                    Some(Parked::Draft(id)) => {
                        unverified.track(id, &b.cancel);
                        e.backup = Some(id);
                        e.encrypt_next = b.protection.required() && !stamp.is_some_and(|s| s.encrypted);
                        e.confirm_original |= e.encrypt_next && e.path.is_some();
                    }
                    // Handled above.
                    Some(_) => {}
                    None => {
                        // Even a reusable plain receipt may need upgrading
                        // after a save discovers EFS on the destination.
                        let current = !check_receipts && b.protected();
                        if let Some(receipt) = b.receipt.filter(|_| current) {
                            e.backup = Some(receipt.saved.id);
                            unverified.reuse(receipt.saved, &b.cancel);
                        }
                        let fallback = match old {
                            Some(old) => Some(retained_entry(tab, old, &mut number)),
                            None if separate || unspeakable => None,
                            None => tab.session_entry()?,
                        };
                        work.push(Work {
                            index: record.tabs.len(),
                            tab: tab.id,
                            token: b.token,
                            revision: b.doc.revision(),
                            original: b.path.clone(),
                            local_only: b.local_only,
                            stamp,
                            encrypted: stamp.is_some_and(|s| s.encrypted),
                            opened_plain: b.stamp.is_some_and(|s| !s.encrypted),
                            unknown: false,
                            probing: b.probing.clone(),
                            cancel: b.cancel.clone(),
                            protection: b.protection.clone(),
                            current,
                            snap: b.doc.snapshot().clone(),
                            source: b.source.clone(),
                            // A conversion or its undo can swap bases at the same length.
                            // Keep the old receipt as fallback but never splice it into new bytes.
                            // An unanswered publication left a draft to verify
                            // and use again rather than write once more.
                            previous: b.unconfirmed
                                .filter(|r| r.revision == b.doc.revision())
                                .or(b.receipt)
                                .filter(|r| r.source == b.source.id()),
                            verify_base: check_receipts,
                            fallback,
                        });
                    }
                }
            }
            if let Some(e) = entry {
                if i == self.active {
                    record.active = record.tabs.len();
                }
                record.tabs.push(e);
            }
            if separate && !unspeakable {
                if let Some(pending) = tab.session_entry()? {
                    record.tabs.push(pending);
                }
            }
        }
        if self.recent_files.on {
            record.recent = self.recent_files.files.iter()
                .filter_map(|p| p.to_str().filter(|p| recordable(p)).map(String::from))
                .collect();
        }
        Ok(Batch { record, work, unverified, unrecorded })
    }

    /// Called from the quit round before any dirty question. An interrupted
    /// or unsuccessful final backup falls back to asking about each change.
    pub(crate) fn awaiting_backup(&mut self) -> bool {
        if self.journal.loading.is_some() || self.journal.writing {
            return true;
        }
        if self.journal.tried_exit
            || !self.backup_enabled()
            || !self.tabs.iter().any(|t| t.buf.needs_backup() && !t.buf.temporary && !t.buf.dormant_draft())
        {
            return false;
        }
        self.journal.tried_exit = true;
        self.checkpoint(true);
        self.journal.writing
    }

    /// The timer waits for idle input. Exit and explicit settings changes
    /// bypass the timer, but never overtake an earlier writer.
    pub fn checkpoint(&mut self, exiting: bool) -> bool {
        self.run_checkpoint(exiting, self.round.as_ref().is_some_and(|r| r.plan.is_quit()))
    }

    fn run_checkpoint(&mut self, exiting: bool, check_receipts: bool) -> bool {
        self.checkpoint_at(exiting, check_receipts, Instant::now())
    }

    pub(super) fn checkpoint_at(&mut self, exiting: bool, check_receipts: bool, now: Instant) -> bool {
        if self.journal.loading.is_some() || self.journal.writing {
            return false;
        }
        let Some(store) = self.journal.store.clone() else { return true };
        if !exiting && (self.quit || self.round.as_ref().is_some_and(|r| r.plan.is_quit())) {
            return false;
        }
        if exiting && self.journal.allow_failed_exit {
            return true;
        }
        if !exiting {
            let due = self.backup_due(now);
            if self.journal.retry.blocked(now) {
                return false;
            }
            if !due
                && !self.journal.purge_recent
                && !self.journal.purge_backups
                && (!self.journal.schedule.pending.is_empty()
                    || self.journal.checked.is_some_and(|t| now.duration_since(t) < Duration::from_secs(2)))
            {
                return false;
            }
        }
        self.journal.checked = Some(now);
        let mut batch = match self.prepare(check_receipts) {
            Ok(s) => s,
            Err(e) => {
                self.session_error(e);
                return false;
            }
        };
        self.say_unrecorded(&batch.unrecorded);
        let settings = self.settings();
        let pending_prefs = self.journal.rewrite_settings || self.journal.settings != Some(settings);
        let prefs = pending_prefs && (exiting || !self.journal.prefs_retry.blocked(now));
        let recent = self.journal.purge_recent;
        let purge = self.journal.purge_backups;
        let session = purge || recent || self.journal.rewrite_session
            || batch.work.iter().any(|w| !w.current) || self.journal.last.as_ref() != Some(&batch.record);
        if !session && !prefs {
            if pending_prefs {
                return false;
            }
            self.journal.failed = false;
            self.journal.retry.succeeded();
            return true;
        }
        // Drafts go only once the setting that gives them up is on disk. Until
        // then the record that names them is left as it is.
        if purge && !prefs && pending_prefs {
            return false;
        }
        self.journal.writing = true;
        self.journal.purge_recent = false;
        self.journal.purge_backups = false;
        let (send, reply) = mpsc::channel::<Completion>();
        let ticket = Arc::new(());
        self.journal.schedule = Schedule {
            writer: Some(Writer { ticket: ticket.clone(), reply, purge, recent }),
            ..Default::default()
        };
        let started = files::write_job(move || {
            let reply = Reply { ticket, send: Some(send) };
            // A skipped operation may still be waiting for its own retry.
            // Acknowledge only writes that actually succeeded.
            let (mut recorded, mut configured) = (false, false);
            let mut config_error = None;
            let mut report = Report::default();
            batch.probe(&mut report);
            let result = (|| {
                let mut s = store.lock().map_err(|_| io::Error::other("工作階段寫入中斷"))?;
                let mut staged = BatchFiles::default();
                if purge && prefs {
                    config_error = s.write_settings(&settings).err();
                    if config_error.is_some() {
                        return Ok(());
                    }
                    configured = true;
                }
                let write = if session {
                    batch.write(&mut s, &mut report, &mut staged)
                } else {
                    Ok(())
                };
                recorded = session && write.is_ok();
                if prefs && !purge {
                    config_error = s.write_settings(&settings).err();
                    configured = config_error.is_none();
                }
                if let Err(e) = write {
                    report.unsure = s.unsure();
                    // Nothing refers to what was just created. Without
                    // this, every retry would leave another full draft.
                    if !report.unsure {
                        s.discard(staged);
                    }
                    return Err(e);
                }
                if recent {
                    report.recent_warning = s.forget_old_recent()?;
                }
                if purge {
                    s.forget_old_drafts()?;
                    s.clean_backups()?;
                    report.left = Some(s.left_backups()?);
                } else if session {
                    // One failed draft must not disable collection for other tabs.
                    if let Err(e) = s.clean_except(staged) {
                        report.cleanup = Some(format!("已保留舊備份，暫停清理（{e}）"));
                    }
                }
                io::Result::Ok(())
            })();
            let owner = Arc::downgrade(&store);
            drop(store);
            let finish: Completion = Box::new(move |a| {
                if !a.journal.store.as_ref().is_some_and(|active| owner.ptr_eq(&Arc::downgrade(active))) {
                    return;
                }
                a.journal.writing = false;
                for Upgrade { tab, token, path, stamp } in report.encrypted.drain(..) {
                    if let Some(i) = a.at(tab) {
                        a.tabs[i].buf.observed_encryption(tab, token, Some(&path), stamp);
                    }
                }
                if recorded {
                    a.accept_batch(batch.record, &mut report);
                } else if report.unsure {
                    a.journal.rewrite_session = true;
                    for (id, token, receipt) in report.receipts.drain(..) {
                        if let Some(i) = a.at(id).filter(|&i| a.tabs[i].is(Version::Content(token))) {
                            a.tabs[i].buf.unconfirmed = Some(receipt);
                        }
                    }
                }
                if configured {
                    a.journal.settings = Some(settings);
                    a.journal.rewrite_settings = false;
                    a.journal.prefs_retry.succeeded();
                } else if config_error.is_some() {
                    a.journal.rewrite_settings = true;
                }
                let result_failed = result.is_err();
                let other_notice = purge || config_error.is_some() || result_failed || report.cleanup.is_some();
                if let Some(why) = report.cleanup {
                    a.kept = Some(why);
                }
                for (id, token, reason) in &report.failed {
                    if let Some(i) = a.at(*id).filter(|&i| a.tabs[i].is(Version::Content(*token))) {
                        a.tabs[i].buf.backup_warning = Some(reason.clone());
                    }
                }
                let held = purge && config_error.is_some();
                match result {
                    Ok(()) if held => {
                        a.journal.purge_recent |= recent;
                        a.journal.purge_backups = true;
                        a.journal.failed = true;
                        a.journal.retry.failed(Instant::now());
                    }
                    Ok(()) => {
                        a.journal.failed = !report.failed.is_empty();
                        // One tab's failure is retried at the shortest
                        // interval: the others are being backed up.
                        a.journal.retry.succeeded();
                        if a.journal.failed {
                            a.journal.retry.failed(Instant::now());
                        }
                        if purge {
                            a.kept = Some(match report.left.take() {
                                Some(Remaining { drafts, copies, parts, folder }) if (drafts, copies, parts) != (0, 0, 0) => {
                                    format!(
                                        "已停用備份。仍有舊備份沒有刪除，請檢查 {drafts} 份草稿、{copies} 份副本、{parts} 份未完成的暫存檔（.part）。位置：{}",
                                        folder.display()
                                    )
                                }
                                _ => "已停用備份並清理未使用的檔案，關閉時會詢問未儲存的修改".into(),
                            });
                        }
                    }
                    Err(e) => {
                        a.journal.purge_recent |= recent;
                        a.journal.purge_backups |= purge;
                        a.record_error(e, recorded);
                    }
                }
                if let Some(e) = config_error {
                    if recent && result_failed && report.recent_warning.is_none() {
                        report.recent_warning = a.kept.take();
                    }
                    a.settings_error(e, held);
                }
                if let Some(mut notice) = report.recent_warning {
                    if let Some(why) = a.kept.take().filter(|_| other_notice) {
                        notice.push(' ');
                        notice.push_str(&why);
                    }
                    a.kept = Some(notice);
                }
            });
            if let Some(send) = &reply.send {
                let _ = send.send(finish);
            }
        });
        if let Err(e) = started {
            self.journal.schedule.writer = None;
            self.journal.writing = false;
            self.journal.purge_recent |= recent;
            self.journal.purge_backups |= purge;
            self.session_error(e);
            self.writing_ended();
        }
        false
    }

    fn receive_checkpoint(&mut self, wait: Duration) -> bool {
        let Some(writer) = self.journal.schedule.writer.as_ref() else { return false };
        match writer.reply.recv_timeout(wait) {
            Ok(finish) => {
                self.journal.schedule.writer = None;
                finish(self);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => return false,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                self.journal.rewrite_session = true;
                self.journal.rewrite_settings = true;
                self.journal.purge_recent |= writer.recent;
                self.journal.purge_backups |= writer.purge;
                self.journal.schedule.writer = None;
                self.journal.writing = false;
                self.session_error(io::Error::other("工作階段寫入中斷，無法確認結果"));
            }
        }
        !self.journal.writing
    }

    /// One budget for both an earlier write and the latest snapshot. A timeout
    /// leaves its normal delivery intact. No locks on the store, dialogs or
    /// unrelated callbacks on the UI thread.
    pub(crate) fn finish_sign_out(&mut self, limit: Duration) -> bool {
        let start = Instant::now();
        self.journal.ending = None;
        if self.journal.loading.is_some() || self.journal.allow_failed_exit {
            return false;
        }
        if self.journal.store.is_none() {
            return !self.unsaved();
        }
        if self.journal.writing && !self.receive_checkpoint(limit.saturating_sub(start.elapsed())) {
            return false;
        }
        if start.elapsed() >= limit {
            return false;
        }
        // Even a successful older write says nothing about edits since it
        // started. Verify receipts just as for the original sign-out request.
        let done = self.run_checkpoint(true, true);
        (done || (self.journal.writing && self.receive_checkpoint(limit.saturating_sub(start.elapsed()))))
            && !self.journal.failed
            && !self.journal.rewrite_session && !self.journal.rewrite_settings
            && self.journal.settings == Some(self.settings())
            && self.journal.unrecorded.is_empty()
            && !self.journal.manual_writing()
            && self.tabs.iter().all(|t| {
                t.keeps_open().is_empty()
                    && (!t.buf.doc.dirty() || t.buf.dormant_draft() || (self.backup_enabled() && t.buf.protected()))
            })
    }

    /// Say once, for each tab and reason, why the record does not have it as it is.
    pub(super) fn say_unrecorded(&mut self, now: &[(u64, &'static str)]) {
        for &(id, why) in now {
            if !self.journal.unrecorded.contains(&(id, why)) {
                if let Some(i) = self.at(id) {
                    self.kept = Some(format!("「{}」{why}", self.tabs[i].name()));
                    self.tabs[i].buf.message = why.into();
                }
            }
        }
        self.journal.unrecorded = now.iter().copied().collect();
    }

    /// Make a checkpoint for a sign-out, then ask about what it could not
    /// protect. A successful one never closes the window.
    pub(crate) fn checkpoint_for_sign_out(&mut self) {
        let request = crate::window::sign_out_request();
        if self.journal.writing {
            self.journal.ending = Some(Ending::Again(request));
            return;
        }
        // A Windows sign-out is not necessarily part of a quit round.
        self.run_checkpoint(true, true);
        if self.journal.writing {
            self.journal.ending = Some(Ending::Ask(request));
        } else {
            self.ask_unprotected();
        }
    }

    fn writing_ended(&mut self) {
        match self.journal.ending.take() {
            Some(Ending::Again(request)) if request.upgrade().is_some() => self.checkpoint_for_sign_out(),
            Some(Ending::Ask(request)) if request.upgrade().is_some() => self.ask_unprotected(),
            _ => {}
        }
    }

    fn ask_unprotected(&mut self) {
        if self.tabs.iter().any(|t| t.view.pending_edits() || (t.buf.doc.dirty() && !t.buf.protected())) {
            self.in_background(|a| a.quit_asked());
        }
    }

    fn accept_batch(&mut self, session: Session, report: &mut Report) {
        for (id, token, receipt) in report.receipts.drain(..) {
            if let Some(i) = self.at(id).filter(|&i| self.tabs[i].is(Version::Content(token))) {
                let b = &mut self.tabs[i].buf;
                b.receipt = Some(receipt);
                b.unconfirmed = None;
                b.backup_warning = None;
            }
        }
        // An old revision reachable via Undo is no longer protected once
        // it disappears from the latest generation. Never reuse its ID.
        let present: HashSet<_> = session.tabs.iter().filter_map(|t| t.backup).collect();
        for t in &mut self.tabs {
            if t.buf.receipt.is_some_and(|r| !present.contains(&r.saved.id)) {
                t.buf.receipt = None;
            }
        }
        self.journal.last = Some(session);
        self.journal.rewrite_session = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::Cmd;
    use crate::session::tests::Area;
    use crate::window::{posted_alone, run_posted};
    use fastedit_core::{Access, EditKind};
    use windows::Win32::Foundation::HWND;

    fn start(d: &Area) -> App {
        let mut a = App::new(HWND::default(), 96.0).unwrap();
        a.begin_session(Some(d.0.clone()));
        run_posted(&mut a, |a| a.journal.loading.is_none() && !a.tab().buf.restoring() && a.tab().buf.state == State::Ready);
        a
    }

    #[test]
    fn final_sign_out_includes_edits_after_an_earlier_write_without_pumping_unrelated_jobs() {
        let _one = posted_alone();
        let d = Area::new();
        let mut a = start(&d);
        a.push(Cmd::Insert("a".into(), EditKind::Typing));
        let ran = Arc::new(AtomicBool::new(false));
        let flag = ran.clone();
        post(move |_| flag.store(true, Ordering::Relaxed));
        files::interruption::before_reply(|| { a.checkpoint(true); });
        a.push(Cmd::Insert("b".into(), EditKind::Typing));
        assert!(a.journal.writing);
        assert!(a.finish_sign_out(Duration::from_secs(20)));
        assert!(!ran.load(Ordering::Relaxed));
        assert!(!a.journal.writing && a.tab().buf.protected());
        assert!(!a.quit && a.modals.is_empty());
        drop(a);
        let a = start(&d);
        assert!(ran.load(Ordering::Relaxed));
        let snap = a.tab().buf.doc.snapshot();
        assert_eq!(snap.read(0, snap.len(), Access::Block).unwrap(), b"ab");
    }

    #[test]
    fn a_cancelled_sign_out_does_not_take_a_pending_quit_rounds_reply() {
        let _one = posted_alone();
        let d = Area::new();
        let mut a = start(&d);
        a.push(Cmd::Insert("keep".into(), EditKind::Typing));
        files::interruption::before_reply(|| { a.checkpoint(true); });
        a.quit_asked();
        assert!(a.round.is_some() && a.journal.writing && !a.quit);
        // WM_ENDSESSION(false) retires this request without synchronously
        // collecting the writer. The queued wake still owns the reply.
        let request = Arc::new(());
        a.journal.ending = Some(Ending::Again(Arc::downgrade(&request)));
        drop(request);
        run_posted(&mut a, |a| a.round.is_none() && !a.journal.writing);
        assert!(a.journal.ending.is_none() && a.quit && a.tab().buf.protected());
        assert!(a.modals.is_empty() && a.may_quit());
    }

    #[test]
    fn a_wake_already_taken_at_sign_out_cannot_collect_a_later_reply() {
        let _one = posted_alone();
        let d = Area::new();
        let mut a = start(&d);
        a.push(Cmd::Insert("old".into(), EditKind::Typing));
        files::interruption::before_reply(|| { a.checkpoint(true); });
        assert!(a.receive_checkpoint(Duration::ZERO));
        let between = Arc::new(AtomicBool::new(false));
        let flag = between.clone();
        post(move |_| flag.store(true, Ordering::Relaxed));
        a.push(Cmd::Insert(" new".into(), EditKind::Typing));
        files::interruption::before_reply(|| { a.checkpoint(true); });
        run_posted(&mut a, |_| between.load(Ordering::Relaxed));
        assert!(a.journal.writing && !a.tab().buf.protected());
        run_posted(&mut a, |a| !a.journal.writing);
        assert!(a.tab().buf.protected());
    }

    #[test]
    fn final_sign_out_verifies_a_current_receipt_again() {
        let _one = posted_alone();
        let d = Area::new();
        let mut a = start(&d);
        a.push(Cmd::Insert("only copy".into(), EditKind::Typing));
        a.checkpoint(true);
        run_posted(&mut a, |a| !a.journal.writing);
        let original = a.tab().buf.receipt.unwrap().saved.id;
        let drafts = d.0.join("FastEdit").join(files::store::FOLDER).join("backups");
        let path = std::fs::read_dir(drafts).unwrap().next().unwrap().unwrap().path();
        let mut bytes = std::fs::read(&path).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        std::fs::write(&path, bytes).unwrap();
        assert!(a.finish_sign_out(Duration::from_secs(20)));
        assert_ne!(a.tab().buf.receipt.unwrap().saved.id, original);
        drop(a);
        let a = start(&d);
        let snap = a.tab().buf.doc.snapshot();
        assert_eq!(snap.read(0, snap.len(), Access::Block).unwrap(), b"only copy");
    }

    #[test]
    fn final_sign_out_records_the_selected_clean_tab_without_waiting_for_a_timer() {
        let _one = posted_alone();
        let d = Area::new();
        d.seed(&Session { tabs: vec![d.entry(0), d.entry(1)], ..Default::default() });
        let mut a = start(&d);
        assert_eq!(a.active, 0);
        a.activate_at(1);
        run_posted(&mut a, |a| a.tab().buf.state == State::Ready && a.tab().buf.wanted().is_none());
        assert!(!a.unsaved());
        assert!(a.finish_sign_out(Duration::from_secs(20)));
        drop(a);
        let a = start(&d);
        assert_eq!(a.active, 1);
    }

    #[test]
    fn timeout_and_worker_start_failure_never_count_as_protection() {
        let _one = posted_alone();
        let d = Area::new();
        let mut a = App::new(HWND::default(), 96.0).unwrap();
        a.begin_session(Some(d.0.clone()));
        assert!(!a.finish_sign_out(Duration::from_secs(20)));
        assert!(!a.journal.writing);
        run_posted(&mut a, |a| !a.journal.starting());
        a.push(Cmd::Insert("first".into(), EditKind::Typing));
        let store = a.journal.store.clone().unwrap();
        let hold = store.lock().unwrap();
        a.checkpoint(true);
        assert!(!a.finish_sign_out(Duration::from_millis(20)));
        assert!(a.journal.writing && !a.tab().buf.protected());
        drop(hold);
        run_posted(&mut a, |a| !a.journal.writing);
        assert!(a.tab().buf.protected());
        a.push(Cmd::Insert(" second".into(), EditKind::Typing));
        crate::resources::starved(|| assert!(!a.finish_sign_out(Duration::from_secs(20))));
        assert!(a.journal.failed && !a.journal.writing && !a.tab().buf.protected());
        assert!(a.modals.is_empty());
        assert!(a.finish_sign_out(Duration::from_secs(20)));
        assert!(a.tab().buf.protected());
    }

    #[test]
    fn disconnect_after_both_renames_requires_republishing_even_the_original_values() {
        let _one = posted_alone();
        let d = Area::new();
        let mut a = start(&d);
        a.checkpoint(true);
        run_posted(&mut a, |a| !a.journal.writing);
        let before = a.journal.last.clone().unwrap();
        let prefs = a.journal.settings.unwrap();
        a.push(Cmd::Insert("abandoned".into(), EditKind::Typing));
        a.strip.single = !prefs.single_row;
        files::interruption::before_reply(|| { a.checkpoint(true); });
        // Both writes finished, but their completion will never reach the UI.
        let writer = a.journal.schedule.writer.as_mut().unwrap();
        assert!(writer.reply.try_recv().is_ok());
        assert!(a.receive_checkpoint(Duration::ZERO));
        assert!(a.journal.failed);
        assert_eq!(a.journal.last.as_ref(), Some(&before));
        a.remove_tabs(&[a.id()], a.id());
        a.strip.single = prefs.single_row;
        assert!(a.finish_sign_out(Duration::from_secs(20)));
        drop(a);
        let loaded = Store::at(d.0.clone()).unwrap().load();
        assert_eq!(loaded.session, before);
        assert_eq!(loaded.settings, prefs);
    }

    #[test]
    fn a_disconnected_writer_wakes_the_window_and_keeps_both_clear_requests_pending() {
        let _one = posted_alone();
        let d = Area::new();
        let mut a = start(&d);
        a.push(Cmd::Insert("unchanged".into(), EditKind::Typing));
        a.checkpoint(true);
        run_posted(&mut a, |a| !a.journal.writing);
        let before = a.journal.last.clone();
        a.push(Cmd::Insert(" more".into(), EditKind::Typing));
        let store = a.journal.store.as_ref().unwrap().clone();
        let ticket = Arc::new(());
        let (send, reply) = mpsc::channel::<Completion>();
        a.journal.schedule.writer = Some(Writer { ticket: ticket.clone(), reply, purge: true, recent: true });
        a.journal.writing = true;
        assert!(!a.receive_checkpoint(Duration::ZERO));
        assert!(a.journal.writing && a.journal.schedule.writer.is_some());
        let stopped = std::thread::spawn(move || {
            let _reply = Reply { ticket, send: Some(send) };
            let _held = store.lock().unwrap();
            panic!("interrupted session writer");
        });
        assert!(stopped.join().is_err());
        run_posted(&mut a, |a| !a.journal.writing);
        assert!(a.journal.failed && a.journal.schedule.writer.is_none());
        assert!(a.journal.purge_backups && a.journal.purge_recent);
        assert_eq!(a.journal.last, before);
        assert!(a.kept.as_deref().is_some_and(|s| s.contains("中斷")));
        a.checkpoint(true);
        run_posted(&mut a, |a| !a.journal.writing);
        assert!(a.journal.failed && a.journal.purge_backups && a.journal.purge_recent);
        assert!(a.kept.as_deref().is_some_and(|s| s.contains("中斷")));
        a.quit_asked();
        run_posted(&mut a, |a| !a.journal.writing);
        assert!(!a.quit && matches!(a.modals.front().map(|m| &m.ask), Some(Ask::Dirty(_))));
    }

    #[test]
    fn sign_out_waits_for_pending_input_saves_and_manual_writes_and_reports_missing_records() {
        use std::os::windows::ffi::OsStringExt;
        let _one = posted_alone();
        let d = Area::new();
        let mut a = start(&d);
        for n in 0..3 {
            a.tab_mut().view.comp = (n == 0).then_some((vec![0x4e2d], 0));
            if n == 1 {
                a.tab_mut().buf.pretend_writing(None);
            } else {
                a.tab_mut().buf.pretend_idle();
            }
            a.journal.manual = if n == 2 { manual::Transfer::Writing } else { manual::Transfer::Idle };
            assert!(a.unsaved());
            assert!(!a.finish_sign_out(Duration::from_secs(20)));
            assert!(!a.quit && a.round.is_none());
        }
        a.journal.manual = manual::Transfer::Idle;
        a.tab_mut().buf.path = Some(std::ffi::OsString::from_wide(&[0x61, 0xd800]).into());
        assert!(!a.finish_sign_out(Duration::from_secs(20)));
        assert!(!a.journal.unrecorded.is_empty());
        assert!(a.kept.as_deref().is_some_and(|s| s.contains("不會列入")));
    }

    #[test]
    fn a_missing_old_receipt_does_not_block_another_tabs_timer_checkpoint() {
        let _one = posted_alone();
        let d = Area::new();
        let mut a = start(&d);
        a.push(Cmd::Insert("first".into(), EditKind::Typing));
        a.checkpoint(true);
        run_posted(&mut a, |a| !a.journal.writing);
        let folder = d.0.join("FastEdit").join(files::store::FOLDER).join("backups");
        let path = std::fs::read_dir(folder).unwrap().next().unwrap().unwrap().path();
        std::fs::remove_file(path).unwrap();
        a.new_tab();
        a.push(Cmd::Insert("second".into(), EditKind::Typing));
        assert!(!a.backup_due(Instant::now()));
        a.journal.schedule.first = Some(Instant::now() - Duration::from_secs(6));
        assert!(!a.checkpoint(false) && a.journal.writing);
        run_posted(&mut a, |a| !a.journal.writing);
        assert!(a.tab().buf.protected());
        assert!(a.kept.as_deref().is_some_and(|s| s.contains("暫停清理")));
        drop(a);
        let a = start(&d);
        let snap = a.tab().buf.doc.snapshot();
        assert_eq!(snap.read(0, snap.len(), Access::Block).unwrap(), b"second");
    }

    #[test]
    fn continuous_typing_cannot_starve_a_checkpoint() {
        let start = Instant::now();
        for (size, idle) in [(1, 500), (8 << 20, 1500), (64 << 20, 3000), (SMALL_FILE + 1, 4500)] {
            let mut s = Schedule::default();
            let changes = vec![(7, 1, 2)];
            assert!(!s.due(changes.clone(), size, start));
            assert!(!s.due(changes.clone(), size, start + Duration::from_millis(idle - 1)));
            assert!(s.due(changes, size, start + Duration::from_millis(idle)));
            let mut s = Schedule::default();
            for tick in 0..11 {
                assert!(!s.due(vec![(7, 1, tick)], size, start + Duration::from_millis(530 * tick)));
            }
            assert!(s.due(vec![(7, 1, 11)], size, start + Duration::from_millis(530 * 11)));
        }
    }
}
