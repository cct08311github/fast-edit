//! Reclaim only bytes that can be read again. Unsaved changes, history,
//! unverified sources and private copies never become empty placeholders.
use crate::app::{deliver, repaint_later, App};
use crate::background;
use crate::edit::Cmd;
use crate::files::{self, Opened, Scan, Stamp};
use crate::tab::{Act, State, Tab, Version};
use crate::watch;
use fastedit_core::document::{trim_history, HISTORY_BYTES};
use fastedit_core::{Access, Document, Enc, Snapshot, Source, SMALL_FILE};
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Security::Cryptography::{
    Core::{CryptographicHash, HashAlgorithmNames, HashAlgorithmProvider},
    CryptographicBuffer,
};

/// Budget for reloadable bytes, including the front tab. A larger front tab
/// is allowed on its own. Private or edited content must stay available.
pub const RESIDENT_LIMIT: u64 = 64 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Parked {
    /// Only its first page has been read. Still needs full encoding detection.
    First([u8; 32]),
    /// Not opened in this process. Positions are untrusted until checked.
    Session(Option<Enc>),
    /// Restored from a separately validated, private draft.
    Draft([u8; 16]),
    /// Read in full before eviction. Content must match before it is shown.
    Verified([u8; 32]),
}

/// Hash the actual save buffers incrementally. Limit temporary WinRT buffers
/// even for a single large paste. A failed digest never implies a match.
pub(crate) struct Fingerprint(CryptographicHash);

impl Fingerprint {
    pub fn new() -> io::Result<Self> {
        let provider = HashAlgorithmProvider::OpenAlgorithm(&HashAlgorithmNames::Sha256()?)?;
        Ok(Self(provider.CreateHash()?))
    }

    pub fn update(&mut self, bytes: &[u8]) -> io::Result<()> {
        for block in bytes.chunks(1 << 20) {
            self.0.Append(&CryptographicBuffer::CreateFromByteArray(block)?)?;
        }
        Ok(())
    }

    pub fn finish(self) -> io::Result<[u8; 32]> {
        let mut bytes = windows::core::Array::<u8>::new();
        CryptographicBuffer::CopyToByteArray(&self.0.GetValueAndReset()?, &mut bytes)?;
        bytes[..].try_into().map_err(|_| io::ErrorKind::InvalidData.into())
    }
}

/// Use the same bounded buffers and provider for memory and file data.
pub fn sha256(bytes: &[u8]) -> io::Result<[u8; 32]> {
    let mut hash = Fingerprint::new()?;
    hash.update(bytes)?;
    hash.finish()
}

pub fn fingerprint(source: &Source) -> Option<[u8; 32]> {
    if source.is_empty() || !source.in_memory() || source.len() > SMALL_FILE {
        return None;
    }
    let bytes = source.chunk(0, Access::Cached)?;
    if bytes.len() as u64 != source.len() {
        return None;
    }
    sha256(&bytes).ok()
}

impl Tab {
    fn resident(&self, active: bool) -> u64 {
        let b = &self.buf;
        if b.parked.is_some() {
            // Reserve for a re-read already on the way.
            return if b.wanted().is_some() { b.stamp.filter(|s| s.len <= SMALL_FILE).map_or(0, |s| s.len) } else { 0 };
        }
        if b.path.is_none() {
            return 0;
        }
        if b.source.len() <= SMALL_FILE {
            // Reserve the foreground and every scan still on the way. A
            // pinned background buffer is outside the re-readable budget.
            if active || b.state == State::Loading || self.parkable() { b.source.len() } else { 0 }
        } else {
            b.source.cached_bytes() as u64
        }
    }

    fn parkable(&self) -> bool {
        self.buf.state == State::Ready && self.buf.digest.is_some()
            && self.reclaimable() && !watch::unavailable(self.id, self.buf.token)
    }

    fn reclaimable(&self) -> bool {
        let b = &self.buf;
        b.parked.is_none()
            && b.path.is_some()
            // A temporary source can disappear and has no recovery record.
            && !b.temporary_file()
            && b.stamp.is_some()
            && b.fixed.is_none()
            && self.can_start(Act::Park)
            && !b.confirm_original
            && b.external.is_none()
            && !b.doc.dirty()
            && b.doc.revision() == 0
            && !b.doc.has_history()
            && self.view.comp.is_none()
            && self.view.queue.is_empty()
    }

    fn park(&mut self, why: Parked) {
        let enc = self.buf.doc.snapshot().enc;
        let source = Source::from_bytes(vec![], enc);
        self.replace_bytes(Document::new(Snapshot::from_source(source.clone(), enc)), source);
        if !self.buf.message.contains(&self.buf.resume_notice) {
            self.buf.resume_notice.clear();
        }
        self.buf.parked = Some(why);
        self.buf.state = State::Loading;
        self.view.drop_layouts();
        self.view.rows.clear();
        watch::unwatch(self.id);
    }
}

impl App {
    pub fn trim_undo(&mut self) {
        let removed = trim_history(&mut self.tabs, self.active, HISTORY_BYTES, |t| &mut t.buf.doc);
        if removed != 0 && self.tab().buf.message.is_empty() {
            self.tab_mut().buf.message = format!("復原記錄已達上限，已移除較遠的 {removed} 個復原或重做步驟");
        }
    }

    /// Decide before the background worker allocates the full buffer. A batch
    /// of concurrent opens must not transiently materialise all its files.
    pub fn defer_scan(&mut self, i: usize, head: Option<[u8; 32]>) -> bool {
        let Some(head) = head else { return false };
        if i == self.active || self.tabs[i].buf.source.len() > SMALL_FILE || !self.tabs[i].reclaimable() {
            return false;
        }
        if self.resident_bytes() <= RESIDENT_LIMIT {
            return false;
        }
        self.tabs[i].park(Parked::First(head));
        true
    }

    pub fn trim_files(&mut self) {
        self.trim_to(RESIDENT_LIMIT);
    }

    fn resident_bytes(&self) -> u64 {
        self.tabs.iter().enumerate().map(|(i, t)| t.resident(i == self.active)).sum()
    }

    fn trim_to(&mut self, budget: u64) {
        let mut bytes = self.resident_bytes();
        if bytes <= budget {
            return;
        }
        for id in self.recent.oldest_first() {
            let Some(i) = self.tabs.iter().position(|t| t.id == id) else { continue };
            if i == self.active {
                continue;
            }
            let t = &mut self.tabs[i];
            let size = t.resident(false);
            if size == 0 || t.buf.parked.is_some() {
                continue;
            }
            if t.buf.source.len() > SMALL_FILE {
                // Pages, unlike the backing file or private copy, are expendable.
                t.buf.source.drop_pages();
            } else if t.parkable() {
                let Some(hash) = t.buf.digest else { continue };
                t.park(Parked::Verified(hash));
            } else {
                continue;
            }
            bytes = bytes.saturating_sub(size);
            if bytes <= budget {
                break;
            }
        }
    }

    /// Only the active tab asks to come back. Opening and verification run in
    /// the same background job. No unverified bytes reach the display.
    pub fn resume_file(&mut self) {
        if let Some(Parked::Draft(id)) = self.tab().buf.parked {
            return self.resume_draft_at(self.active, id);
        }
        if let Some(Parked::Session(enc)) = self.tab().buf.parked {
            return self.resume_session_entry(enc);
        }
        let t = self.tab_mut();
        let b = &mut t.buf;
        let (Some(why), Some(path), Some(stamp), None) = (b.parked, b.path.clone(), b.stamp, b.wanted()) else { return };
        let (tab, enc, cancel) = (t.id, b.doc.snapshot().enc, b.cancel.clone());
        let local_only = b.local_only;
        b.opening += 1;
        let of = Version::Opening(b.opening);
        b.set_opening(path.clone(), false);
        b.message = "正在重讀並核對檔案…".into();
        crate::opening::append_notice(&mut b.message, &b.resume_notice);
        let queued = background::scan_job(&path.clone(), tab, false, move || {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let result = checked(&path, stamp, why, enc, &cancel, local_only);
            deliver(tab, of, move |a, i| a.resumed(i, result));
        });
        if let Err(e) = queued {
            self.resumed(self.active, Err(e));
        }
    }

    pub(crate) fn resumed(&mut self, i: usize, result: io::Result<(Opened, Scan, Option<[u8; 32]>)>) {
        let t = &mut self.tabs[i];
        t.buf.end_opening();
        match result {
            Err(e) => {
                crate::diagnostics::failure(crate::diagnostics::Stage::Read, e.raw_os_error());
                crate::separate::unavailable(&mut self.window_request, t.id);
                t.buf.message = format!("無法確認與原檔相同，沒有套用。按 F5 重新載入（{e}）");
                crate::opening::append_notice(&mut t.buf.message, &t.buf.resume_notice);
                self.rescue_typing(i);
            }
            Ok((o, scan, digest)) => {
                t.replace_bytes(Document::new(Snapshot::from_source(o.source.clone(), o.enc)), o.source);
                t.buf.parked = None;
                t.buf.locked = o.readonly;
                t.buf.message.clone_from(&t.buf.resume_notice);
                t.buf.external = None;
                t.buf.stale = false;
                if !watch::watch(t.id, t.buf.token, o.path, o.stamp, t.buf.local_only) {
                    crate::opening::append_notice(&mut t.buf.message, "系統資源不足，暫時無法監看這個檔案的外部變更");
                }
                self.scanned(i, scan, digest);
            }
        }
    }

    /// Pending insertions have no trustworthy destination after a failed
    /// verification. Keep the exact input, without applying cuts or navigation.
    pub fn rescue_typing(&mut self, i: usize) {
        const LOST: &str = "剪貼簿文字含有不成對的代理字元，沒有貼上";
        let mut input = String::new();
        let mut lost = false;
        let Tab { id, buf, view, .. } = &mut self.tabs[i];
        self.after_cut.retain(|&(tab, _)| tab != *id);
        for c in view.queue.drain(..) {
            match c {
                Cmd::Insert(text, _) => input.push_str(&text),
                Cmd::Paste(units) | Cmd::Pasting(crate::edit::Pasting { units, .. }) => match crate::text::pasted(&units) {
                    Some(text) => input.push_str(&text),
                    None => lost = true,
                },
                _ => {}
            }
        }
        if lost {
            crate::opening::append_notice(&mut buf.message, LOST);
        }
        if input.is_empty() {
            return;
        }
        let name = self.tabs[i].name();
        let encrypted = crate::session::detached_stamp(self.tabs[i].buf.backup_stamp());
        let temporary = self.tabs[i].buf.temporary_file();
        let id = self.add_tab();
        let draft = self.tabs.last_mut().unwrap();
        // As with detached closed drafts, never drop EFS protection.
        draft.buf.stamp = encrypted;
        draft.buf.temporary = temporary;
        draft.buf.message = format!("無法核對「{name}」，等待期間輸入的文字另存於此，尚未寫入磁碟");
        if lost {
            crate::opening::append_notice(&mut draft.buf.message, LOST);
        }
        if draft.buf.doc.try_edit(0, 0, input.as_bytes(), 0, fastedit_core::EditKind::Single).is_err() {
            // The queue is already drained. Even if a single undoable
            // insertion was refused, keep its bytes as an unsaved draft.
            (draft.buf.doc, draft.buf.source) = rescue_snapshot(input);
            crate::opening::append_notice(&mut draft.buf.message, "已保留文字，無法復原這次插入");
        }
        draft.view.caret = draft.buf.doc.snapshot().len();
        draft.view.anchor = draft.view.caret;
        if i == self.active && self.tabs[i].view.comp.is_none() {
            self.activate(id);
        }
        self.trim_undo();
    }
}

fn rescue_snapshot(input: String) -> (Document, std::sync::Arc<Source>) {
    let source = Source::from_bytes(input.into_bytes(), Enc::Utf8);
    let mut doc = Document::new(Snapshot::from_source(source.clone(), Enc::Utf8));
    doc.unsaved();
    (doc, source)
}

fn checked(path: &Path, stamp: Stamp, why: Parked, enc: Enc, cancel: &AtomicBool, local_only: bool) -> io::Result<(Opened, Scan, Option<[u8; 32]>)> {
    let mut o = files::open_scoped(path, repaint_later(), local_only)?;
    if o.stamp != stamp || stamp.len > SMALL_FILE {
        return Err(io::Error::other("檔案狀態已變更"));
    }
    match why {
        Parked::Verified(_) => {
            o.enc = enc;
            o.guess = false;
        }
        Parked::First(expected) if Some(expected) != o.head_hash => {
            return Err(io::Error::other("檔案開頭已變更或無法核對"));
        }
        Parked::First(_) => {}
        Parked::Session(_) | Parked::Draft(_) => return Err(io::ErrorKind::InvalidInput.into()),
    }
    let scan = files::scan(&o, cancel, &|_| {});
    if matches!(scan, Scan::Failed) {
        return Err(io::Error::other("檔案讀取不完整"));
    }
    let digest = fingerprint(&o.source);
    if let Parked::Verified(expected) = why {
        if digest != Some(expected) {
            return Err(io::Error::other("檔案內容已變更或無法核對"));
        }
    }
    if Stamp::probe(path, local_only)? != stamp {
        return Err(io::Error::other("讀取期間檔案狀態已變更"));
    }
    Ok((o, scan, digest))
}

#[cfg(test)]
mod tests;
