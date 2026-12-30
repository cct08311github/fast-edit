//! Closed tabs that can be brought back, and the files opened lately.
use crate::app::{App, Ask};
use crate::files::{self, Opened, Stamp};
use crate::session::{detached_stamp, position};
use crate::opening::Load;
use crate::tab::{State, Tab};
use crate::text::plain;
use crate::view::UI;
use crate::watch;
use fastedit_core::shelf::{fits, Content, Shelf, KEPT_DOC};
use fastedit_core::tabs::{zone, Mark};
use fastedit_core::{Access, Document, Enc, Snapshot, Source};
use std::io;
use std::path::{Path, PathBuf};

/// What is remembered of a closed tab, besides its content.
pub struct Gone {
    index: usize,
    mark: Mark,
    path: Option<PathBuf>,
    /// The version of the file that was opened or last saved.
    stamp: Option<Stamp>,
    digest: Option<[u8; 32]>,
    confirm_original: bool,
    local_only: bool,
    enc: Enc,
    crlf: bool,
    start: u64,
    locked: bool,
    untitled: u32,
    caret: u64,
    anchor: u64,
    top: u64,
}

/// What to put back once a closed tab's file has been read again.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Back {
    pub(crate) local_only: bool,
    top: u64,
    caret: u64,
    anchor: u64,
    stamp: Option<Stamp>,
    enc: Enc,
    /// The version matched, but the opening thread could not verify positions.
    unaligned: bool,
    /// Unsaved changes were given up and could not be kept.
    lost: bool,
    generation: u64,
}

impl Back {
    fn entry(self, t: &Tab, index: usize, path: PathBuf) -> Gone {
        Gone {
            local_only: self.local_only, index, mark: t.mark, path: Some(path), stamp: self.stamp,
            digest: None, confirm_original: false, enc: self.enc, crlf: true, start: 0, locked: false,
            untitled: t.buf.untitled, caret: self.caret, anchor: self.anchor, top: self.top,
        }
    }

    /// Runs on the opening thread. An unchanged stamp does not prove the
    /// bytes are the same, so no position may end up inside a character.
    pub(crate) fn aligned(mut self, o: &Opened) -> Self {
        if self.stamp == Some(o.stamp) && self.enc == o.enc {
            let snap = Snapshot::from_source(o.source.clone(), o.enc);
            let place = (self.top, self.caret, self.anchor);
            if let Some(place) = files::header(&snap, Access::Block).and_then(|(start, _)| position(&snap, start, place)) {
                (self.top, self.caret, self.anchor) = place;
            } else {
                // Keep the safe initial view if the bytes could not be read.
                self.unaligned = true;
            }
        }
        self
    }
}

impl Gone {
    fn back(&self, lost: bool, generation: u64) -> Back {
        Back { local_only: self.local_only, top: self.top, caret: self.caret, anchor: self.anchor, stamp: self.stamp, enc: self.enc, unaligned: false, lost, generation }
    }
    /// What it was called.
    fn name(&self) -> String {
        match self.path.as_deref().and_then(Path::file_name) {
            Some(n) => plain(&n.to_string_lossy()),
            None => format!("未命名 {}", self.untitled),
        }
    }
}

/// Whether closing the tab gives up something that would have to be kept: unsaved
/// changes, unless it is a document that never had a name or a byte.
fn gives_up(t: &Tab) -> bool {
    t.buf.doc.dirty() && (t.buf.path.is_some() || !t.buf.doc.snapshot().is_empty())
}

/// Unread drafts hold placeholders. Typing in a blank tab while a
/// temporary file opens belongs to the tab, not to that file.
fn can_shelve(t: &Tab) -> bool {
    !t.buf.temporary && !t.buf.dormant_draft() && (t.buf.doc.dirty() || !t.buf.temporary_file())
}

/// Remembers the tabs about to be closed, the last one first, so that bringing them back
/// one by one finds their places. Unsaved content is copied from memory, only if it will
/// be kept; the disk is not asked for any of it.
pub fn shelve(closed: &mut Shelf<Gone>, tabs: &[Tab], gone: &[u64]) {
    let going = || tabs.iter().enumerate().filter(|(_, t)| can_shelve(t) && gone.contains(&t.id));
    // The first in the row is remembered last, and so is kept first.
    let mut keep = fits(going().filter(|(_, t)| gives_up(t)).map(|(_, t)| t.buf.doc.snapshot().len()));
    for (index, t) in going().rev() {
        // The placeholder has neither the file version nor its old position.
        // Preserve the original entry until the read succeeds. A draft
        // typed into this tab in the meantime takes precedence.
        if let Some(back) = t.buf.pending_back.filter(|_| !gives_up(t) && t.buf.path.is_none()) {
            if let Some(path) = t.buf.wanted().cloned().filter(|_| back.generation == closed.generation()) {
                let gone = back.entry(t, index, path);
                closed.push(gone, if back.lost { Content::Lost } else { Content::Disk });
            }
            continue;
        }
        let snap = t.buf.doc.snapshot();
        let (path, content) = if t.buf.doc.dirty() {
            if !gives_up(t) {
                continue;
            }
            let bytes = keep.pop().filter(|&k| k).and_then(|_| snap.read(0, snap.len(), UI));
            (t.buf.path.clone(), bytes.map_or(Content::Lost, Content::Kept))
        } else {
            match t.file() {
                Some(p) => (Some(p.clone()), Content::Disk),
                None => continue,
            }
        };
        let stamp = t.buf.backup_stamp();
        let gone = Gone {
            index,
            mark: t.mark,
            local_only: path.as_deref().is_some_and(|p| t.buf.local_only_for(p)),
            path,
            stamp,
            digest: t.buf.digest,
            confirm_original: t.buf.confirm_original || stamp != t.buf.stamp,
            enc: snap.enc,
            crlf: t.buf.crlf,
            start: t.buf.start,
            locked: t.buf.locked,
            untitled: t.buf.untitled,
            caret: t.view.caret,
            anchor: t.view.anchor,
            top: t.view.top,
        };
        closed.push(gone, content);
    }
}

impl App {
    /// Brings back the tab closed last, where it was.
    pub fn reopen(&mut self) {
        // An untouched empty tab, alone, gives way. The room calculation
        // has already excluded a pristine tab, but counts a marked one.
        let only = &self.tabs[0];
        let blank = (self.tabs.len() == 1 && only.is_unused() && !only.mark.pinned).then_some(only.id);
        // Asked before anything is taken off the shelf. Going to a tab that has the
        // file, or saying that nothing is left, takes no room.
        if let Some((g, content)) = self.closed.peek() {
            let kept = matches!(content, Content::Kept(_));
            let held = g.path.as_ref().is_some_and(|p| self.holder_path(p).is_some());
            let opens = kept || !held && !(g.path.is_none() && *content == Content::Lost);
            // Kept content whose file is taken comes back unnamed.
            let path = g.path.as_deref().filter(|_| !held).unwrap_or(Path::new("")).to_path_buf();
            if opens && !self.room().take(blank.is_none() || self.pristine(), &path) {
                return self.refuse_full();
            }
        }
        let Some((g, content)) = self.closed.pop() else { return };
        if content == Content::Lost && g.path.is_none() {
            // Said, rather than passed over for one closed earlier.
            let why = format!("「{}」沒有檔名，關閉時的內容超過保留上限或無法讀出，沒有保留，無法復原。", g.name());
            return self.ask(self.id(), Ask::error(crate::diagnostics::Stage::Command, None, why));
        }
        let holder = g.path.as_ref().and_then(|p| self.holder_path(p));
        if let (Some(tab), false) = (holder, matches!(content, Content::Kept(_))) {
            if let Some(path) = &g.path {
                self.check_spelling(tab, path, g.local_only);
            }
            self.activate(tab);
            if content == Content::Lost {
                self.tab_mut().buf.open_notice("沒有保留關閉時的未存檔修改，顯示的是先前已開啟的頁籤");
            }
            return;
        }
        let mut tab = Tab::new();
        tab.mark = g.mark;
        let id = tab.id;
        let zone = zone(g.mark.pinned, self.pinned() + g.mark.pinned as usize, self.tabs.len() + 1);
        let at = g.index.clamp(zone.start, zone.end - 1);
        self.tabs.insert(at, tab);
        if at <= self.active {
            self.active += 1;
        }
        self.recent.add(id);
        match blank {
            Some(b) => self.remove_tabs(&[b], id),
            None => self.activate(id),
        }
        let taken = self.tabs.iter().any(|t| t.id != id && t.file().is_none() && t.buf.fixed.is_none() && t.buf.untitled == g.untitled);
        let number = if taken { self.free_number(id) } else { g.untitled };
        let Some(n) = self.at(id) else { return };
        self.tabs[n].buf.untitled = number;
        match content {
            Content::Kept(bytes) => {
                // A second spelling (e.g. a drive and a share) can also be taken.
                // Keep the draft, without assuming that a shared identity is unique.
                let alias = g.stamp.is_some_and(|s| self.tabs.iter().any(|t|
                    t.id != id && t.buf.path.is_some() && t.buf.stamp.is_some_and(|other| s.identity_hint(&other))));
                self.restore(n, g, bytes, holder.is_some() || alias);
            }
            content => {
                let back = g.back(content == Content::Lost, self.closed.generation());
                let Some(path) = g.path else { return };
                self.load(id, path, false, Load::Back(back));
            }
        }
    }

    /// Puts kept content back, still unsaved. It keeps the version of the file it was
    /// made from, so that saving asks before writing over anyone else's work.
    fn restore(&mut self, i: usize, g: Gone, bytes: Vec<u8>, taken: bool) {
        let source = Source::from_bytes(bytes, g.enc);
        let mut doc = Document::new(Snapshot::from_source(source.clone(), g.enc));
        doc.unsaved();
        let t = &mut self.tabs[i];
        t.reset(doc, source);
        let len = t.buf.doc.snapshot().len();
        (t.view.top, t.view.caret, t.view.anchor) = (g.top.min(len), g.caret.min(len), g.anchor.min(len));
        t.buf.path = g.path.filter(|_| !taken);
        if t.buf.path.is_some() {
            t.buf.digest = g.digest;
            t.buf.confirm_original = g.confirm_original;
            t.buf.local_only = g.local_only;
            t.buf.locked = g.locked;
            t.buf.stamp = g.stamp;
        } else {
            t.buf.stamp = detached_stamp(g.stamp);
        }
        t.buf.state = State::Ready;
        (t.buf.crlf, t.buf.start) = (g.crlf, g.start);
        t.buf.message = if taken { "原檔可能已在另一個頁籤開啟；還原的內容改為未命名，請用另存新檔" } else { "已還原未存檔的內容" }.into();
        if let (Some(path), Some(stamp)) = (t.buf.path.clone(), t.buf.stamp) {
            if !watch::watch(t.id, t.buf.token, path, stamp, t.buf.local_only) {
                t.buf.message = "已還原未存檔的內容；系統資源不足，暫時無法監看原檔".into();
            }
        }
    }

    /// Why this tab's content might not come back if given up now, to say so before the
    /// person decides.
    pub fn unrecoverable(&self, tab: u64) -> Option<&'static str> {
        let i = self.at(tab)?;
        if self.tabs[i].buf.temporary {
            return Some("暫時檔案不會保留備份或關閉紀錄。請先儲存需要的內容。");
        }
        if self.tabs[i].buf.dormant_draft() {
            return Some("這份草稿尚未讀入，放棄後無法用「復原關閉的頁籤」找回。");
        }
        let round = self.round.as_ref().map(|r| &r.plan);
        // At the end of the program nothing closed is kept, as everyone knows.
        if !can_shelve(&self.tabs[i]) || !gives_up(&self.tabs[i]) || round.is_some_and(|r| r.is_quit()) {
            return None;
        }
        let len = |t: &Tab| t.buf.doc.snapshot().len();
        if len(&self.tabs[i]) > KEPT_DOC as u64 {
            return Some("這份內容超過 16 MB，選「否」之後無法用「復原關閉的頁籤」找回。");
        }
        if !self.tabs[i].buf.source.in_memory() {
            return Some("部分內容可能不在記憶體中，選「否」之後可能無法復原。請先存檔以保留修改。");
        }
        // Those before it that close in the same round are kept in preference to it.
        let with = self.tabs[..=i].iter().filter(|t| {
            t.id == tab || (can_shelve(t) && gives_up(t) && round.is_some_and(|r| r.covers(t.id)))
        });
        let room = fits(with.map(len)).pop() == Some(true);
        (!room).then_some("這次關閉的未存檔內容超過保留上限，選「否」之後這一份可能無法復原。")
    }

    /// Reading a brought back tab's file failed: what is remembered of it stays, to be
    /// tried again. A file that is certainly gone is given up, or it would stand in the
    /// way of all closed before it.
    pub(crate) fn not_brought_back(&mut self, i: usize, path: &Path, back: Back, e: &io::Error) {
        if e.kind() == io::ErrorKind::NotFound && !watch::offline(e) {
            return;
        }
        let gone = back.entry(&self.tabs[i], i, path.to_path_buf());
        self.closed.retry(gone, back.lost, back.generation);
    }

    /// Check again at the point of deletion, including entries below the top one.
    pub fn forget_if_safe(&mut self, confirmed: bool) -> bool {
        if !confirmed && self.closed.has_content() {
            return false;
        }
        self.forget();
        true
    }

    /// Empties the recent list and forgets the closed tabs, with any content kept.
    pub fn forget(&mut self) {
        self.recent_shown.clear();
        self.clear_recent();
        self.closed.clear();
    }

    /// The file of a brought back tab has been read.
    pub(crate) fn restored(&mut self, i: usize, back: Back) {
        let t = &mut self.tabs[i];
        let snap = t.buf.doc.snapshot();
        // A deferred open holds the header and stamp, but no document bytes.
        let len = if t.buf.parked.is_some() { t.buf.stamp.map_or(0, |s| s.len) } else { snap.len() };
        let enc = snap.enc;
        if back.lost {
            t.buf.open_notice("未存檔的修改超過保留上限或無法讀出，沒有保留；開啟的是磁碟上的內容");
        } else if back.unaligned {
            t.buf.open_notice("無法確認文字位置，游標與捲動位置沒有還原");
        } else if back.stamp.is_some() && t.buf.stamp == back.stamp && enc == back.enc {
            let bound = |n: u64| n.clamp(t.buf.start.min(len), len);
            (t.view.top, t.view.caret, t.view.anchor) = (back.top.min(len), bound(back.caret), bound(back.anchor));
        } else if back.stamp.is_some() {
            t.buf.open_notice("檔案或編碼與關閉時不同，游標與捲動位置沒有還原");
        }
    }

    /// Opens an entry of the recent list as it was last shown.
    pub fn open_recent(&mut self, n: usize) {
        if let Some(p) = self.recent_shown.get(n).cloned() {
            self.open_file(p);
        }
    }
    /// Outside a menu there is no displayed list to refer to.
    pub fn open_all_recent(&mut self) {
        self.open_recent_list(self.recent_files.files.clone());
    }

    pub fn open_shown_recent(&mut self) {
        self.open_recent_list(self.recent_shown.clone());
    }

    /// The newest ends up on screen.
    fn open_recent_list(&mut self, mut recent: Vec<PathBuf>) {
        // Let the normal batch handle duplicate detection whenever even
        // the worst case fits. Only a tight budget needs individual checks.
        let mut room = self.room();
        if recent.iter().all(|p| room.take(true, p)) {
            recent.reverse();
            return self.open_files(recent);
        }
        // Reserve room newest first, then keep the usual opening order.
        // Visiting an older open tab must not consume a reusable blank tab.
        room = self.room();
        let mut reuse = self.tab().is_unused() && !self.pristine();
        let mut files = Vec::new();
        let mut newest_held = None;
        for path in recent {
            if let Some(tab) = self.holder_path(&path) {
                self.check_spelling(tab, &path, false);
                if files.is_empty() {
                    newest_held.get_or_insert(tab);
                }
            } else if room.take(!reuse, &path) {
                reuse = false;
                files.push(path);
            } else {
                self.refuse_full();
            }
        }
        files.reverse();
        self.open_files(files);
        if let Some(tab) = newest_held {
            self.activate(tab);
        }
    }
}

#[cfg(test)]
mod tests;
