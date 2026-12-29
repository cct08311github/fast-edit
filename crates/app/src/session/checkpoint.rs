//! A backup belongs to one immutable revision of one tab. A prepared
//! file is not a receipt until the referencing session has been synced.
use super::*;
use crate::files::{self, store::backup::{BatchFiles, Saved}};
use fastedit_core::session::recordable;
use crate::tab::{Buffer, Version};
use fastedit_core::SMALL_FILE;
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
                        && (!self.backup_stamp().is_some_and(|s| s.encrypted) || r.saved.encrypted)
                }))
    }
}

/// What is left to do for a sign-out once the write under way has ended.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Ending {
    /// That write began earlier: make another one.
    Again,
    /// Ask about whatever it did not protect.
    Ask,
}

#[derive(Default)]
pub(super) struct Schedule {
    pending: Vec<(u64, u64, u64)>,
    first: Option<Instant>,
    change: Option<Instant>,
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
    unverified: HashSet<[u8; 16]>,
    unrecorded: Vec<(u64, &'static str)>,
}

#[derive(Default)]
struct Report {
    receipts: Vec<(u64, u64, Receipt)>,
    encrypted: Vec<(u64, u64, Option<Stamp>)>,
    failed: Vec<(u64, u64, String)>,
    cleanup: Option<String>,
    unsure: bool,
    left: Option<(usize, PathBuf)>,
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
        let (send, receive) = std::sync::mpsc::channel();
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
            let _ = background::open_job(&path.clone(), w.tab, move || {
                let found = files::must_encrypt(stamp, Some(&path), local_only);
                drop(pending);
                let _ = send.send((i, found));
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
                report.encrypted.push((w.tab, w.token, w.stamp));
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
            if !w.encrypted {
                if let Some(guard) = w.protection.checkpoint()? {
                    plain.push(guard);
                }
            }
            let required = w.protection.required();
            if required {
                let entry = &mut self.record.tabs[w.index];
                entry.stamp.get_or_insert_default().encrypted = true;
                entry.confirm_original |= entry.path.is_some() && !w.stamp.is_some_and(|s| s.encrypted);
            }
            let encrypted = w.encrypted || required;
            if w.current && (!encrypted || w.previous.is_some_and(|r| r.saved.encrypted)) {
                continue;
            }
            let mut saved = if let Some(previous) = w.previous.filter(|r| r.revision == w.revision).map(|r| r.saved) {
                // A receipt alone cannot prove that the file still exists.
                match store.check_backup(previous, w.snap.enc, encrypted) {
                    Ok(()) => Ok(previous),
                    Err(_) => store.stage_backup(&w.snap, &w.source, encrypted, None, files),
                }
            } else {
                // A new revision can still refer to an older base. Do
                // not trust its timestamps as the last check before exit.
                let reuse = w.previous.and_then(|r| {
                    let base = r.saved.base?;
                    if w.verify_base && store.check_backup(r.saved, w.snap.enc, encrypted).is_err() {
                        return None;
                    }
                    Some(base)
                });
                store.stage_backup(&w.snap, &w.source, encrypted, reuse, files)
            };
            // Only a guess asked for encryption, and this computer or disk
            // cannot provide it: a plain draft is better than none.
            if w.unknown && w.opened_plain && !required && saved.as_ref().is_err_and(|e| store.cannot_encrypt(e)) {
                if let Some(guard) = w.protection.checkpoint()? {
                    plain.push(guard);
                    saved = store.stage_backup(&w.snap, &w.source, false, None, files);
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
                    crate::diagnostics::failure(crate::diagnostics::Stage::Backup, e.raw_os_error());
                    report.failed.push((w.tab, w.token, format!("未能備份最新修改，請先存檔（{e}）")));
                    if let Some(mut old) = w.fallback.clone() {
                        if let Some(id) = old.backup {
                            self.unverified.insert(id);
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
        let mut unverified = HashSet::new();
        let mut unrecorded = vec![];
        // Numbers for drafts that lose their name here, unlike any in use.
        let mut taken: HashSet<u32> = self.tabs.iter()
            .filter(|t| t.file().is_none() && t.buf.fixed.is_none())
            .map(|t| t.buf.untitled)
            .collect();
        let mut free = 1..=u32::MAX;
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
            let separate = draft && b.path.is_none() && b.wanted.is_some();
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
            if draft && b.parked.is_some() && !b.dormant_draft() {
                // Nothing has been read, so there is nothing to draft. Keep
                // what was published last for this tab.
                let path = b.path.as_ref().and_then(|p| p.to_str());
                let last = self.journal.last.iter().flat_map(|s| &s.tabs);
                let kept = old.or_else(|| last.into_iter().find(|e| path.is_some() && e.path.as_deref() == path));
                if let Some(kept) = kept {
                    unverified.extend(kept.backup);
                    entry = Some(Entry { mark: tab.mark, ..kept.clone() });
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
                    if b.path.is_some() || b.wanted.is_some() {
                        e.untitled = free.find(|n| taken.insert(*n)).unwrap_or(1);
                    }
                }
                e.previous_backup = old.and_then(|e| e.previous_backup);
                match b.parked {
                    Some(Parked::Draft(id)) => {
                        unverified.insert(id);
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
                        if current {
                            e.backup = b.receipt.map(|r| r.saved.id);
                        }
                        let fallback = match old {
                            Some(old) => Some(old.clone()),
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
        let now = Instant::now();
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
        let prefs = self.journal.settings != Some(settings) && (exiting || !self.journal.prefs_retry.blocked(now));
        let recent = self.journal.purge_recent;
        let purge = self.journal.purge_backups;
        let session = purge || recent || batch.work.iter().any(|w| !w.current) || self.journal.last.as_ref() != Some(&batch.record);
        if !session && !prefs {
            self.journal.failed = false;
            self.journal.retry.succeeded();
            return true;
        }
        // Drafts go only once the setting that gives them up is on disk. Until
        // then the record that names them is left as it is.
        if purge && !prefs && self.journal.settings != Some(settings) {
            return false;
        }
        self.journal.writing = true;
        self.journal.purge_recent = false;
        self.journal.purge_backups = false;
        self.journal.schedule = Schedule::default();
        let started = files::write_job(move || {
            let (mut recorded, mut configured) = (!session, !prefs);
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
                recorded = write.is_ok();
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
                    s.forget_old_recent()?;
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
            post(move |a| {
                if !a.journal.store.as_ref().is_some_and(|active| Arc::ptr_eq(active, &store)) {
                    return;
                }
                a.journal.writing = false;
                for (tab, token, stamp) in report.encrypted.drain(..) {
                    if let Some(i) = a.at(tab).filter(|&i| a.tabs[i].is(Version::Content(token))) {
                        let b = &mut a.tabs[i].buf;
                        if b.stamp == stamp && b.path.is_some() {
                            b.stamp.get_or_insert_with(|| FileState::default().into()).encrypted = true;
                            b.confirm_original = true;
                        }
                    }
                }
                if recorded {
                    a.accept_batch(batch.record, &mut report);
                } else if report.unsure {
                    for (id, token, receipt) in report.receipts.drain(..) {
                        if let Some(i) = a.at(id).filter(|&i| a.tabs[i].is(Version::Content(token))) {
                            a.tabs[i].buf.unconfirmed = Some(receipt);
                        }
                    }
                }
                if configured {
                    a.journal.settings = Some(settings);
                    if prefs {
                        a.journal.prefs_retry.succeeded();
                    }
                }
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
                                Some((n, folder)) if n > 0 => format!(
                                    "已停用備份。仍有 {n} 份待檢查的舊備份沒有刪除，位置：{}",
                                    folder.display()
                                ),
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
                    a.settings_error(e, held);
                }
                a.writing_ended();
                a.advance();
            });
        });
        if let Err(e) = started {
            self.journal.writing = false;
            self.journal.purge_recent |= recent;
            self.journal.purge_backups |= purge;
            self.session_error(e);
            self.writing_ended();
        }
        false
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
        if self.journal.writing {
            self.journal.ending = Some(Ending::Again);
            return;
        }
        // A Windows sign-out is not necessarily part of a quit round.
        self.run_checkpoint(true, true);
        if self.journal.writing {
            self.journal.ending = Some(Ending::Ask);
        } else {
            self.ask_unprotected();
        }
    }

    fn writing_ended(&mut self) {
        match self.journal.ending.take() {
            Some(Ending::Again) => self.checkpoint_for_sign_out(),
            Some(Ending::Ask) => self.ask_unprotected(),
            None => {}
        }
    }

    fn ask_unprotected(&mut self) {
        if self.tabs.iter().any(|t| t.buf.doc.dirty() && !t.buf.protected()) {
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
