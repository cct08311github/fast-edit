//! A backup belongs to one immutable revision of one tab. A prepared
//! file is not a receipt until the referencing session has been synced.
use super::*;
use crate::files::{self, store::backup::{BatchFiles, Saved}};
use crate::tab::{Buffer, Version};
use fastedit_core::SMALL_FILE;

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
}

#[derive(Default)]
struct Report {
    receipts: Vec<(u64, u64, Receipt)>,
    encrypted: Vec<(u64, u64, Stamp)>,
    failed: Vec<(u64, u64, String)>,
    cleanup: Option<String>,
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
            let send = send.clone();
            let (stamp, local_only) = (w.stamp, w.local_only);
            let _ = background::open_job(&path.clone(), w.tab, move || {
                let _ = send.send((i, files::must_encrypt(stamp, Some(&path), local_only)));
            });
        }
        drop(send);
        let wait = Duration::from_millis(500);
        while let Ok((i, encrypted)) = receive.recv_timeout(wait.saturating_sub(start.elapsed())) {
            let w = &mut self.work[i];
            w.encrypted = encrypted.as_ref().copied().unwrap_or(true);
            // A live EFS observation follows the content, even after a
            // disconnect. Encryption inherited by the backup directory
            // alone says nothing about the original.
            if matches!(encrypted, Ok(true)) {
                if let Some(stamp) = w.stamp {
                    report.encrypted.push((w.tab, w.token, stamp));
                    self.record.tabs[w.index].stamp = Some(Stamp { encrypted: true, ..stamp }.into());
                }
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
                entry.confirm_original |= w.original.is_some() && !w.stamp.is_some_and(|s| s.encrypted);
            }
            let encrypted = w.encrypted || required;
            if w.current && (!encrypted || w.previous.is_some_and(|r| r.saved.encrypted)) {
                continue;
            }
            let saved = if let Some(previous) = w.previous.filter(|r| r.revision == w.revision).map(|r| r.saved) {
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
                        old.mark = self.record.tabs[w.index].mark;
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

    fn prepare(&self) -> io::Result<Batch> {
        let mut record = Session::default();
        let mut work = vec![];
        let mut unverified = HashSet::new();
        let check_receipts = self.round.as_ref().is_some_and(|r| r.plan.is_quit());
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
            let mut entry = if separate { None } else { tab.session_entry()? };
            if draft {
                let e = entry.get_or_insert_with(Entry::default);
                // A clean revision only needs a draft if another revision
                // may already be on disk. Require confirmation after restart.
                let stamp = b.backup_stamp();
                e.confirm_original |= b.path.is_some() && (!b.doc.dirty() || stamp != b.stamp);
                e.mark = tab.mark;
                e.untitled = b.untitled;
                e.stamp = stamp.map(Into::into);
                e.enc = Some(b.doc.snapshot().enc);
                e.crlf = b.crlf;
                (e.top, e.caret, e.anchor, e.x) = (tab.view.top, tab.view.caret, tab.view.anchor, tab.view.x);
                let old = match b.parked {
                    Some(Parked::Draft(id)) => Some(id),
                    _ => b.receipt.map(|r| r.saved.id),
                }.and_then(|id| published.get(&id).copied());
                e.previous_backup = old.and_then(|e| e.previous_backup);
                match b.parked {
                    Some(Parked::Draft(id)) => {
                        unverified.insert(id);
                        e.backup = Some(id);
                    }
                    Some(_) => return Err(io::Error::other("尚未讀取的內容不能當作空白草稿")),
                    None => {
                        // Even a reusable plain receipt may need upgrading
                        // after a save discovers EFS on the destination.
                        let current = !check_receipts && b.protected();
                        if current {
                            e.backup = b.receipt.map(|r| r.saved.id);
                        }
                        let fallback = match old {
                            Some(old) => Some(old.clone()),
                            None if separate => None,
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
                            protection: b.protection.clone(),
                            current,
                            snap: b.doc.snapshot().clone(),
                            source: b.source.clone(),
                            // A conversion or its undo can swap bases at the same length.
                            // Keep the old receipt as fallback but never splice it into new bytes.
                            previous: b.receipt.filter(|r| r.source == b.source.id()),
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
            if separate {
                if let Some(pending) = tab.session_entry()? {
                    record.tabs.push(pending);
                }
            }
        }
        if self.recent_files.on {
            record.recent = self.recent_files.files.iter().map(|p| spelling(p)).collect::<io::Result<_>>()?;
        }
        Ok(Batch { record, work, unverified })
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
            if self.journal.failed && self.journal.checked.is_some_and(|t| now.duration_since(t) < Duration::from_secs(5)) {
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
        let mut batch = match self.prepare() {
            Ok(s) => s,
            Err(e) => {
                self.session_error(e);
                return false;
            }
        };
        let settings = self.settings();
        let prefs = self.journal.settings != Some(settings);
        let recent = self.journal.purge_recent;
        let purge = self.journal.purge_backups;
        let session = purge || recent || batch.work.iter().any(|w| !w.current) || self.journal.last.as_ref() != Some(&batch.record);
        if !session && !prefs {
            self.journal.failed = false;
            return true;
        }
        self.journal.writing = true;
        self.journal.purge_recent = false;
        self.journal.purge_backups = false;
        self.journal.schedule = Schedule::default();
        let started = files::write_job(move || {
            let (mut recorded, mut configured) = (!session, !prefs);
            let mut report = Report::default();
            batch.probe(&mut report);
            let result = (|| {
                let mut s = store.lock().map_err(|_| io::Error::other("工作階段寫入中斷"))?;
                let mut staged = BatchFiles::default();
                let write = if session {
                    batch.write(&mut s, &mut report, &mut staged)
                } else {
                    Ok(())
                };
                recorded = write.is_ok();
                let config = if prefs { s.write_settings(&settings) } else { Ok(()) };
                configured = config.is_ok();
                write?;
                if recent {
                    s.forget_old_recent()?;
                }
                config?;
                if purge {
                    s.forget_old_drafts()?;
                    s.clean_backups()?;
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
                        if b.stamp == Some(stamp) {
                            b.stamp = Some(Stamp { encrypted: true, ..stamp });
                            b.confirm_original = true;
                        }
                    }
                }
                if recorded {
                    a.accept_batch(batch.record, &mut report);
                }
                if configured {
                    a.journal.settings = Some(settings);
                }
                if let Some(why) = report.cleanup {
                    a.kept = Some(why);
                }
                for (id, token, reason) in &report.failed {
                    if let Some(i) = a.at(*id).filter(|&i| a.tabs[i].is(Version::Content(*token))) {
                        a.tabs[i].buf.backup_warning = Some(reason.clone());
                    }
                }
                match result {
                    Ok(()) => {
                        a.journal.failed = !report.failed.is_empty();
                        if purge {
                            a.kept = Some("已停用備份並清理未使用的檔案，關閉時會詢問未儲存的修改".into());
                        }
                    }
                    Err(e) => {
                        a.journal.purge_recent |= recent;
                        a.journal.purge_backups |= purge;
                        a.session_error(e);
                    }
                }
                a.advance();
            });
        });
        if let Err(e) = started {
            self.journal.writing = false;
            self.journal.purge_recent |= recent;
            self.journal.purge_backups |= purge;
            self.session_error(e);
        }
        false
    }

    fn accept_batch(&mut self, session: Session, report: &mut Report) {
        for (id, token, receipt) in report.receipts.drain(..) {
            if let Some(i) = self.at(id).filter(|&i| self.tabs[i].is(Version::Content(token))) {
                let b = &mut self.tabs[i].buf;
                b.receipt = Some(receipt);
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
