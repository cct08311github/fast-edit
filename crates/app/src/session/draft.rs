//! Restore from a private draft first. Contacting the original file may
//! take arbitrarily long and is never a prerequisite for seeing the edits.
use super::*;
use crate::app::{deliver, repaint_later};
use crate::files::{
    self,
    store::backup::{Id, PinnedBackup, Recovered},
};
use crate::tab::Version;
use crate::watch;
use fastedit_core::{Access, SMALL_FILE};
use std::sync::atomic::Ordering;

pub(super) struct Ready {
    data: Recovered,
    start: u64,
    place: (u64, u64, u64),
}

// A separate statement boundary ensures the mutex guard cannot survive
// into the checksum, indexing or decoding work in PinnedBackup::read.
pub(super) fn pin_draft(store: &Mutex<Store>, id: Id, encrypted: bool, cancel: &AtomicBool) -> io::Result<PinnedBackup> {
    store.lock().map_err(|_| io::Error::other("備份讀取中斷"))?.pin_backup(id, encrypted, cancel)
}

/// A worker that unwinds must release its placeholder through the
/// normal failure path. A process abort leaves the published draft intact.
pub(super) fn read_draft(
    tab: u64, version: Version, id: Id, cancel: &AtomicBool,
    read: impl FnOnce() -> io::Result<Ready>,
) {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(read))
        .unwrap_or_else(|_| Err(io::Error::other("備份讀取中斷")));
    if !cancel.load(Ordering::Relaxed) {
        deliver(tab, version, move |a, i| a.got_draft(i, id, result));
    }
}

impl App {
    pub fn backup_enabled(&self) -> bool {
        self.journal.store.is_some() && !self.journal.backup_off
    }

    pub fn can_change_backup(&self) -> bool {
        self.journal.store.is_some() && !self.journal.writing && !self.quit && self.round.is_none()
    }

    pub fn set_backup(&mut self, enabled: bool) {
        if !self.can_change_backup() || enabled == self.backup_enabled() {
            return;
        }
        if !enabled {
            // A placeholder may be the only reference to a person's changes.
            if let Some(tab) = self.tabs.iter().find(|t| t.buf.dormant_draft()) {
                let id = tab.id;
                if let Some(why) = tab.buf.unrestorable.clone() {
                    return self.ask(id, Ask::Unrestorable { why, disabling: true });
                }
                self.activate(id);
                self.ask(id, Ask::error(crate::diagnostics::Stage::Backup, None, "仍有尚未還原的修改。請先確認這些頁籤的內容，再關閉備份。已保留備份。".into()));
                return;
            }
            self.journal.purge_backups = true;
        } else {
            // Switching it off may still be waiting for the settings.
            self.journal.purge_backups = false;
        }
        self.journal.backup_off = !enabled;
        self.checkpoint(true);
    }

    /// The person gives up a draft that cannot be read. One that has been
    /// read since the question was put, or is being tried again, stays.
    pub fn drop_unrestorable(&mut self, tab: u64, disabling: bool) {
        let Some(i) = self.at(tab).filter(|&i| self.tabs[i].buf.dormant_draft()) else { return };
        let b = &mut self.tabs[i].buf;
        if b.restoring() || b.unrestorable.is_none() {
            b.message = "正在重試還原，頁籤與備份都保留".into();
            return;
        }
        if disabling && !self.can_change_backup() {
            self.tabs[i].buf.message = "正在寫入備份，還不能停用；頁籤與備份都保留，請稍後再試".into();
            return;
        }
        self.remove_tabs(&[tab], self.id());
        if disabling {
            self.set_backup(false);
        }
    }

    pub(crate) fn resume_draft_at(&mut self, i: usize, id: Id) {
        let Some(store) = self.journal.store.as_ref().or(self.journal.recovery.as_ref()).cloned() else { return };
        let t = &mut self.tabs[i];
        let b = &mut t.buf;
        if b.restoring() || !matches!(b.parked, Some(Parked::Draft(was)) if was == id) {
            return;
        }
        b.begin_restoring();
        b.unrestorable = None;
        b.opening += 1;
        b.message = "正在還原未儲存的修改…".into();
        let version = Version::Opening(b.opening);
        let (tab, enc, cancel) = (t.id, b.doc.snapshot().enc, b.cancel.clone());
        let encrypted = b.stamp.is_some_and(|s| s.encrypted);
        let place = (t.view.top, t.view.caret, t.view.anchor);
        // Use a dedicated local queue key. A stored path may be offline
        // or point at an arbitrary share, but the draft is always local.
        let started = background::scan_job(Path::new("backups"), tab, false, move || {
            read_draft(tab, version, id, &cancel, || {
                let pinned = pin_draft(&store, id, encrypted, &cancel)?;
                let data = pinned.read(enc, &cancel, repaint_later())?;
                let (start, _) = files::header(&data.snap, Access::Block).ok_or(io::ErrorKind::UnexpectedEof)?;
                let place = restore::position(&data.snap, start, place).ok_or(io::ErrorKind::UnexpectedEof)?;
                io::Result::Ok(Ready { data, start, place })
            });
        });
        if let Err(e) = started {
            self.got_draft(i, id, Err(e));
        }
    }

    fn got_draft(&mut self, i: usize, id: Id, result: io::Result<Ready>) {
        let t = &mut self.tabs[i];
        if !matches!(t.buf.parked, Some(Parked::Draft(old)) if old == id) {
            return;
        }
        t.buf.end_restoring();
        let Ready { data, start, place } = match result {
            Ok(ready) => ready,
            Err(e) => {
                crate::diagnostics::failure(crate::diagnostics::Stage::Restore, e.raw_os_error());
                t.buf.message = format!("無法還原備份，沒有覆蓋檔案。按 F5 重試（{e}）");
                t.buf.unrestorable = Some(e.to_string());
                let tab = t.id;
                if self.round.as_ref().is_some_and(|r| !r.plan.is_quit() && r.plan.covers(tab)) {
                    self.call_off();
                    self.ask(tab, Ask::Unrestorable { why: e.to_string(), disabling: false });
                }
                return self.rescue_typing(i);
            }
        };
        let Recovered { saved, snap, source } = data;
        // replace_bytes retires the previous protection object. The draft
        // has now been read, so carry any deferred EFS upgrade with it.
        let stamp = t.buf.backup_stamp();
        let mut doc = Document::new(snap);
        doc.unsaved();
        t.replace_bytes(doc, source);
        let b = &mut t.buf;
        b.stamp = stamp;
        // A once-plain draft might now rely on an encrypted copy.
        // Keep the old receipt readable until its replacement commits.
        // Directory encryption alone says nothing about the original.
        if !saved.encrypted && saved.requires_encryption() {
            b.protection.require();
            b.confirm_original |= b.path.is_some();
        }
        b.parked = None;
        b.state = State::Ready;
        b.start = start;
        b.receipt = Some(Receipt { revision: b.doc.revision(), source: b.source.id(), saved });
        (t.view.top, t.view.caret, t.view.anchor) = place;
        t.view.shrunk(b.doc.snapshot().len());
        b.message = "已還原未儲存的修改".into();
        if let Some(path) = b.path.clone() {
            let needs_confirmation = b.confirm_original;
            let local_only = b.local_only;
            b.confirm_original = true;
            let op = b.begin_original_check();
            b.message = "已還原未儲存的修改，正在核對原檔…".into();
            let (tab, token, stamp, digest, cancel) = (t.id, b.token, b.stamp, b.digest, b.cancel.clone());
            let original_path = path.clone();
            let started = background::scan_job(&path.clone(), tab, false, move || {
                let changed = std::panic::catch_unwind(|| original(&path, stamp, digest, &cancel, local_only))
                    .unwrap_or(Some("核對原檔中斷"));
                deliver(tab, Version::Content(token), move |a, i| {
                    let b = &mut a.tabs[i].buf;
                    if !b.settle_check(op) || b.path.as_ref() != Some(&path) {
                        return;
                    }
                    // Observing EFS during the check can upgrade the same stamp.
                    // This never authorizes overwriting the now protected file.
                    let upgraded = b.stamp != stamp && b.stamp.is_some_and(|s| {
                        s.encrypted && s == Stamp { encrypted: true, ..stamp.unwrap_or_else(|| fastedit_core::session::FileState::default().into()) }
                    });
                    if b.stamp != stamp && !upgraded {
                        return;
                    }
                    b.confirm_original = needs_confirmation || upgraded || changed.is_some();
                    b.message = match changed {
                        Some(why) => format!("已還原未儲存的修改。{why}，存檔前會再詢問"),
                        None if b.confirm_original => "已還原未儲存的修改，存檔前仍須確認原檔".into(),
                        None => "已還原未儲存的修改".into(),
                    };
                    if let Some(s) = b.stamp {
                        watch::watch(tab, token, path, s, local_only);
                    }
                });
            });
            if started.is_err() {
                self.tabs[i].buf.settle_check(op);
                self.tabs[i].buf.message = "已還原未儲存的修改。無法核對原檔，存檔前會再詢問".into();
                if let Some(was) = stamp {
                    // Keep the confirmation requirement even if the
                    // watcher in this group is already running.
                    watch::watch(tab, token, original_path, was, local_only);
                }
            }
        }
        self.position_if_ready(i);
        self.trim_files();
    }
}

fn original(
    path: &Path,
    stamp: Option<Stamp>,
    digest: Option<[u8; 32]>,
    cancel: &std::sync::atomic::AtomicBool,
    local_only: bool,
) -> Option<&'static str> {
    const UNKNOWN: &str = "無法核對原檔";
    const CHANGED: &str = "原檔已變動";
    let Some(old) = stamp else { return Some(UNKNOWN) };
    match Stamp::probe(path, local_only) {
        Ok(now) if now == old => {}
        Ok(_) => return Some(CHANGED),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Some("原檔已移除或無法連線"),
        Err(_) => return Some("原檔無法讀取"),
    }
    if let Some(hash) = digest {
        if old.len > SMALL_FILE {
            return Some(UNKNOWN);
        }
        let version = files::FileVersion { stamp: old, digest: Some(hash) };
        match version.matches_original(path, local_only, cancel) {
            Ok(true) => {}
            Ok(false) => return Some(CHANGED),
            Err(_) => return Some(UNKNOWN),
        }
    } else if old.len != 0 {
        // A timestamp and length alone cannot prove that a non-empty
        // original still contains the bytes on which this draft was based.
        return Some(UNKNOWN);
    }
    None
}
