//! Closed tabs that can be brought back, and the files opened lately.
use crate::app::App;
use crate::files::Stamp;
use crate::opening::Load;
use crate::tab::{State, Tab};
use crate::view::UI;
use crate::watch;
use fastedit_core::shelf::{Content, Shelf, KEPT_BYTES};
use fastedit_core::tabs::{zone, Mark};
use fastedit_core::{Document, Enc, Snapshot, Source};
use std::path::PathBuf;

/// What is remembered of a closed tab, besides its content.
pub struct Gone {
    index: usize,
    mark: Mark,
    path: Option<PathBuf>,
    /// The version of the file that was opened or last saved.
    stamp: Option<Stamp>,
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
    top: u64,
    caret: u64,
    anchor: u64,
    stamp: Option<Stamp>,
    enc: Enc,
    /// Unsaved changes were given up and could not be kept.
    lost: bool,
}

/// Remembers the tab about to be closed. Unsaved content is copied from memory; the
/// disk is not asked for any of it.
pub fn shelve(closed: &mut Shelf<Gone>, index: usize, t: &Tab) {
    let snap = t.buf.doc.snapshot();
    let (path, content) = if t.buf.doc.dirty() {
        // Nothing to bring back of a document that never had a name or a byte.
        if t.buf.path.is_none() && snap.is_empty() {
            return;
        }
        let bytes = (snap.len() <= KEPT_BYTES as u64).then(|| snap.read(0, snap.len(), UI)).flatten();
        (t.buf.path.clone(), bytes.map_or(Content::Lost, Content::Kept))
    } else {
        match t.file() {
            Some(p) => (Some(p.clone()), Content::Disk),
            None => return,
        }
    };
    let gone = Gone {
        index,
        mark: t.mark,
        path,
        stamp: t.buf.stamp,
        enc: snap.enc,
        crlf: t.buf.crlf,
        start: t.buf.start,
        locked: t.buf.locked,
        untitled: t.buf.untitled,
        caret: t.view.caret,
        anchor: t.view.anchor,
        top: t.view.top,
    };
    let has_file = gone.path.is_some();
    closed.push(gone, content, has_file);
}

impl App {
    /// Brings back the tab closed last, where it was.
    pub fn reopen(&mut self) {
        let Some((g, content)) = self.closed.pop() else { return };
        let holder = g.path.as_ref().and_then(|p| self.holder(&p.to_string_lossy()));
        if let (Some(tab), false) = (holder, matches!(content, Content::Kept(_))) {
            return self.activate(tab);
        }
        // An untouched empty tab, alone, gives way.
        let only = &self.tabs[0];
        let blank = (self.tabs.len() == 1 && only.buf.is_blank() && !only.mark.pinned && only.view.comp.is_none()).then_some(only.id);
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
            Content::Kept(bytes) => self.restore(n, g, bytes, holder.is_some()),
            content => {
                let Some(path) = g.path else { return };
                let back = Back { top: g.top, caret: g.caret, anchor: g.anchor, stamp: g.stamp, enc: g.enc, lost: content == Content::Lost };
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
        (t.buf.stamp, t.buf.state) = (g.stamp, State::Ready);
        (t.buf.crlf, t.buf.start, t.buf.locked) = (g.crlf, g.start, g.locked);
        t.buf.message = if taken { "原檔已在另一個頁籤開啟；還原的內容改為未命名，請用另存新檔" } else { "已還原未存檔的內容" }.into();
        if let (Some(path), Some(stamp)) = (t.buf.path.clone(), t.buf.stamp) {
            if !watch::watch(t.id, t.buf.token, path, stamp) {
                t.buf.message = "已還原未存檔的內容；系統資源不足，暫時無法監看原檔".into();
            }
        }
    }

    /// The file of a brought back tab has been read.
    pub(crate) fn restored(&mut self, i: usize, back: Back) {
        let t = &mut self.tabs[i];
        let snap = t.buf.doc.snapshot();
        let (len, enc) = (snap.len(), snap.enc);
        if back.lost {
            t.buf.message = "未存檔的修改超過保留上限或無法讀出，沒有保留；開啟的是磁碟上的內容".into();
        } else if t.buf.stamp == back.stamp && enc == back.enc {
            (t.view.top, t.view.caret, t.view.anchor) = (back.top.min(len), back.caret.min(len), back.anchor.min(len));
        } else if back.stamp.is_some() {
            t.buf.message = "檔案或編碼與關閉時不同，游標與捲動位置沒有還原".into();
        }
    }

    /// Opens an entry of the recent list as it was last shown.
    pub fn open_recent(&mut self, n: usize) {
        if let Some(p) = self.recent_shown.get(n).cloned() {
            self.open_file(p);
        }
    }
    /// The newest ends up on screen.
    pub fn open_all_recent(&mut self) {
        let files: Vec<PathBuf> = self.recent_files.files.iter().rev().cloned().collect();
        self.open_files(files);
    }
}

#[cfg(test)]
mod tests;
