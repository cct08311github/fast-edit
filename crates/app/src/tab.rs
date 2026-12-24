//! One document and what is known of its file, with opening, copying and saving.
//! Work for it runs on other threads and comes back with the tab's number and the
//! version it was started for.
use crate::app::{deliver, repaint_later, App, Ask};
use crate::edit::Cmd;
use crate::files::{self, Opened, SaveError, Scan, Stamp};
use crate::text::plain;
use crate::view::{View, UI};
use crate::window::watch;
use fastedit_core::{Document, Enc, Snapshot, Source, SMALL_FILE};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

#[derive(Clone)]
pub enum After {
    Quit,
    New,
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
    Copying,
}

/// The state of one document. Two views of it would share this.
pub struct Buffer {
    pub doc: Document,
    pub source: Arc<Source>,
    pub path: Option<PathBuf>,
    pub stamp: Option<Stamp>,
    pub state: State,
    /// Changes whenever another document takes this one's place.
    pub token: u64,
    /// The latest request to open a file; the current one stays usable until it succeeds.
    pub opening: u64,
    cancel: Arc<AtomicBool>,
    pub progress: Arc<AtomicU64>,
    /// Where the text starts, after a byte order mark.
    pub start: u64,
    pub crlf: bool,
    pub external: Option<&'static str>,
    pub message: String,
    pub saving: bool,
    /// The person chose to drop unsaved changes.
    abandon: bool,
    /// What to do once it is safe to leave this document.
    after: Option<After>,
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

pub struct Tab {
    /// Never used for another tab while the program runs.
    pub id: u64,
    pub buf: Buffer,
    pub view: View,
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
            token: 0,
            opening: 0,
            cancel: Default::default(),
            progress: Default::default(),
            start: 0,
            crlf: true,
            external: None,
            message: String::new(),
            saving: false,
            abandon: false,
            after: None,
        };
        Tab { id: NEXT.fetch_add(1, Ordering::Relaxed), buf, view: View::default() }
    }

    fn name(&self) -> Option<String> {
        self.buf.path.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned())
    }
    pub fn title(&self) -> String {
        format!("{}{} - FastEdit", if self.buf.doc.dirty() { "*" } else { "" }, plain(&self.name().unwrap_or("未命名".into())))
    }
    pub fn full_name(&self) -> String {
        self.buf.path.as_ref().map_or("未命名".into(), |p| plain(&p.to_string_lossy()))
    }

    pub fn is(&self, v: Version) -> bool {
        match v {
            Version::Any => true,
            Version::Opening(n) => self.buf.opening == n,
            Version::Content(token) => self.buf.token == token,
            Version::Revision(token, revision) => self.buf.token == token && self.buf.doc.revision() == revision,
        }
    }

    /// Puts another document in the tab.
    pub fn reset(&mut self, doc: Document, source: Arc<Source>) {
        let b = &mut self.buf;
        b.cancel.store(true, Ordering::Relaxed);
        b.cancel = Default::default();
        b.progress = Default::default();
        b.token += 1;
        b.doc = doc;
        b.source = source;
        b.start = 0;
        b.external = None;
        b.message.clear();
        self.view.reset();
    }

    /// Reads the same bytes with another encoding. Only for an unedited document.
    pub fn set_encoding(&mut self, enc: Enc) {
        let Tab { buf, view, .. } = self;
        if buf.doc.dirty() {
            buf.message = "請先存檔，再切換編碼".into();
            return;
        }
        if enc.unit() != buf.doc.snapshot().enc.unit() {
            buf.message = "此檔案不能在 UTF-16 與其他編碼之間切換".into();
            return;
        }
        buf.doc = Document::new(Snapshot::from_source(buf.source.clone(), enc));
        view.forget_texts();
        view.queue.push_back(Cmd::Select(view.caret, view.caret));
    }
}

impl App {
    pub fn new_file(&mut self, tab: u64) {
        let Some(i) = self.at(tab) else { return };
        let t = &mut self.tabs[i];
        let (doc, source) = empty();
        t.reset(doc, source);
        (t.buf.path, t.buf.stamp, t.buf.state, t.buf.crlf) = (None, None, State::Ready, true);
        watch(None);
    }

    /// `keep` restores the caret, for reloading.
    pub fn open(&mut self, tab: u64, path: PathBuf, keep: bool) {
        let Some(i) = self.at(tab) else { return };
        let Tab { buf, view, .. } = &mut self.tabs[i];
        let seen = buf.doc.revision();
        let at = if keep { (view.top, view.caret) } else { (0, 0) };
        buf.opening += 1;
        let of = Version::Opening(buf.opening);
        buf.message = "正在開啟…".into();
        std::thread::spawn(move || {
            let r = files::open(&path, repaint_later());
            deliver(tab, of, move |a, i| a.open_ended(i, r, path, seen, at));
        });
    }

    fn open_ended(&mut self, i: usize, r: io::Result<Opened>, path: PathBuf, seen: u64, at: (u64, u64)) {
        let (tab, doc) = (self.tabs[i].id, &self.tabs[i].buf.doc);
        match r {
            // Something was typed while the file was being opened: ask again.
            Ok(_) if doc.dirty() && doc.revision() != seen => self.leave(tab, After::Open(path)),
            Ok(o) => self.opened(i, o, at),
            Err(e) => {
                self.tabs[i].buf.message.clear();
                self.ask(tab, Ask::Error(format!("無法開啟 {}\n\n{e}", plain(&path.to_string_lossy()))));
            }
        }
    }

    fn opened(&mut self, i: usize, o: Opened, at: (u64, u64)) {
        let t = &mut self.tabs[i];
        t.reset(Document::new(Snapshot::from_source(o.source.clone(), o.enc)), o.source.clone());
        let Tab { id: tab, buf, view } = t;
        let tab = *tab;
        buf.path = Some(o.path.clone());
        buf.stamp = Some(o.stamp);
        buf.state = State::Loading;
        let snap = buf.doc.snapshot();
        let head = snap.read(0, snap.len().min(65536), UI).unwrap_or_default();
        buf.start = o.enc.bom(&head) as u64;
        let u = o.enc.unit();
        buf.crlf = match o.enc.after_nth_newline(&head, 1) {
            Some(i) if i >= 2 * u => o.enc.decode(&head[i - 2 * u..i]).text.first() == Some(&13),
            Some(_) => false,
            None => true,
        };
        (view.caret, view.anchor) = (buf.start, buf.start);
        if at != (0, 0) {
            // Offsets may have moved; row_start snaps them to something valid.
            view.queue.push_back(Cmd::ScrollTo(at.0 as f64 / buf.doc.snapshot().len().max(1) as f64));
        }
        let of = Version::Content(buf.token);
        watch(Some((tab, buf.token, o.path.clone(), o.stamp)));
        let (cancel, progress) = (buf.cancel.clone(), buf.progress.clone());
        std::thread::spawn(move || {
            let r = files::scan(&o, &cancel, &|n| {
                progress.fetch_max(n, Ordering::Relaxed);
            });
            deliver(tab, of, move |a, i| a.scanned(i, r));
        });
    }

    fn scanned(&mut self, i: usize, r: Scan) {
        match r {
            Scan::Done { enc, stray } => {
                if enc != self.tabs[i].buf.doc.snapshot().enc {
                    self.tabs[i].set_encoding(enc);
                    self.tabs[i].buf.message = format!("內容不是 UTF-8，已改用 {}", enc.name());
                } else if stray {
                    self.tabs[i].buf.message = "檔案中有無法辨識的位元組，存檔時會原樣保留".into();
                }
                let buf = &mut self.tabs[i].buf;
                buf.doc.index_ready();
                let small = buf.source.len() <= SMALL_FILE;
                buf.state = if small { State::Ready } else { State::ReadOnly };
            }
            Scan::Failed => {
                let buf = &mut self.tabs[i].buf;
                buf.state = State::ReadOnly;
                buf.message = "檔案讀取不完整，目前只能檢視；按 F5 重新載入".into();
            }
        }
    }

    pub fn make_copy(&mut self, tab: u64) {
        let Some(i) = self.at(tab) else { return };
        let buf = &mut self.tabs[i].buf;
        if buf.state != State::ReadOnly {
            return;
        }
        buf.state = State::Copying;
        buf.progress = Default::default();
        let of = Version::Content(buf.token);
        let (cancel, progress) = (buf.cancel.clone(), buf.progress.clone());
        let (src, path, stamp, enc) = (buf.source.clone(), buf.path.clone(), buf.stamp, buf.doc.snapshot().enc);
        std::thread::spawn(move || {
            let r = files::must_encrypt(stamp, path.as_deref()).and_then(|encrypted| {
                files::local_copy(&src, enc, &cancel, &|n| progress.store(n, Ordering::Relaxed), repaint_later(), encrypted)
            });
            let same = path.and_then(|p| Stamp::of_path(&p).ok()) == stamp;
            deliver(tab, of, move |a, i| a.copy_ended(i, r, same));
        });
    }

    fn copy_ended(&mut self, i: usize, r: io::Result<Arc<Source>>, same: bool) {
        let Tab { id: tab, buf, view } = &mut self.tabs[i];
        match r {
            Ok(copy) => {
                buf.doc = Document::new(Snapshot::from_source(copy.clone(), buf.doc.snapshot().enc));
                buf.source = copy;
                buf.doc.index_ready();
                let len = buf.doc.snapshot().len();
                view.caret = view.caret.min(len);
                view.anchor = view.anchor.min(len);
                view.shrunk(len);
                buf.state = State::Ready;
                buf.message = if same {
                    "已建立本機副本，可以編輯".into()
                } else {
                    "已建立本機副本；原檔在複製期間有變動，存檔前請留意".into()
                };
            }
            Err(e) => {
                let tab = *tab;
                buf.state = State::ReadOnly;
                self.ask(tab, Ask::Error(format!("無法建立本機副本\n\n{e}")));
            }
        }
    }

    // ---- Saving --------------------------------------------------------------------

    pub fn save(&mut self, tab: u64, to: Option<PathBuf>, force: bool, in_place: bool) {
        let Some(i) = self.at(tab) else { return };
        let buf = &mut self.tabs[i].buf;
        if buf.saving {
            return;
        }
        let Some(path) = to.clone().or(buf.path.clone()) else {
            self.ask(tab, Ask::SaveAs);
            return;
        };
        let same = buf.path.as_ref() == Some(&path);
        if same && !buf.doc.dirty() && !force {
            self.finish(tab);
            return;
        }
        buf.saving = true;
        buf.message = "正在存檔…".into();
        let expect = if same && !force { buf.stamp } else { None };
        let (opened, own) = (buf.stamp, buf.path.clone());
        let (snap, id, token) = (buf.doc.snapshot().clone(), buf.doc.revision(), buf.token);
        std::thread::spawn(move || {
            // Encryption follows the content, under whatever name it is saved. If the original
            // cannot be reached (a dropped share), saving elsewhere must still work, so what
            // was seen when it was opened has to do.
            let keep_encrypted = files::must_encrypt(opened, own.as_deref()).unwrap_or_else(|_| opened.is_some_and(|s| s.encrypted));
            let r = files::save(&snap, &path, expect, in_place, keep_encrypted);
            // Whatever the tab holds by now, its save is over.
            deliver(tab, Version::Any, move |a, i| a.save_ended(i, r, path, force, id, token));
        });
    }
    /// `id` and `token` tell which content was written.
    fn save_ended(&mut self, i: usize, r: Result<Stamp, SaveError>, path: PathBuf, force: bool, id: u64, token: u64) {
        let (tab, buf) = (self.tabs[i].id, &mut self.tabs[i].buf);
        buf.saving = false;
        buf.message.clear();
        if buf.abandon {
            return self.finish(tab);
        }
        if buf.token != token {
            return;
        }
        match r {
            Ok(stamp) => {
                buf.doc.saved(id);
                buf.path = Some(path.clone());
                buf.stamp = Some(stamp);
                buf.external = None;
                buf.message = "已存檔".into();
                watch(Some((tab, buf.token, path, stamp)));
                // Typing during the save leaves changes that are not on disk.
                if let Some(next) = buf.after.take() {
                    self.leave(tab, next);
                }
            }
            Err(SaveError::Changed) => self.ask(tab, Ask::SaveChanged(path)),
            Err(SaveError::NoTemp(e)) => self.ask(tab, Ask::SaveInPlace { path, force, why: e.to_string() }),
            Err(SaveError::Io(e)) => {
                buf.after = None;
                self.ask(tab, Ask::Error(format!("存檔失敗，您的內容仍在編輯器中\n\n{e}")));
            }
        }
    }
    /// Runs `after`, asking first if there are unsaved changes.
    pub fn leave(&mut self, tab: u64, after: After) {
        let Some(i) = self.at(tab) else { return };
        let buf = &mut self.tabs[i].buf;
        buf.after = Some(after.clone());
        if buf.doc.dirty() {
            self.ask(tab, Ask::Dirty(after));
        } else {
            self.finish(tab);
        }
    }
    /// The answer to that question: save first, or drop the changes.
    pub fn save_then(&mut self, tab: u64, after: After) {
        let Some(i) = self.at(tab) else { return };
        self.tabs[i].buf.after = Some(after);
        self.save(tab, None, false, false);
    }
    pub fn discard_then(&mut self, tab: u64, after: After) {
        let Some(i) = self.at(tab) else { return };
        let buf = &mut self.tabs[i].buf;
        buf.after = Some(after);
        buf.abandon = true;
        self.finish(tab);
    }
    /// A question was answered with no: stay.
    pub fn stay(&mut self, tab: u64) {
        let Some(i) = self.at(tab) else { return };
        self.tabs[i].buf.after = None;
    }
    pub fn finish(&mut self, tab: u64) {
        let Some(i) = self.at(tab) else { return };
        let buf = &mut self.tabs[i].buf;
        if buf.saving {
            // Never stop in the middle of writing a file; the save calls this again.
            return;
        }
        buf.abandon = false;
        match buf.after.take() {
            Some(After::Quit) => self.quit = true,
            Some(After::New) => self.new_file(tab),
            Some(After::Open(p)) => {
                let keep = buf.path.as_ref() == Some(&p);
                self.open(tab, p, keep)
            }
            None => {}
        }
    }
}

#[cfg(test)]
mod tests;
