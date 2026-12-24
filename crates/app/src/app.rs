//! Everything the window shows and does. Runs on the UI thread and never waits
//! for a disk: a command that needs a missing page stays queued until it arrives.
use crate::card;
use crate::files::{self, Opened, SaveError, Scan, Stamp};
use crate::gfx::{self, rgb, Gfx};
use crate::window::{post, watch};
use fastedit_core::encoding::Decoded;
use fastedit_core::{search::Query, Access, Document, EditKind, Enc, Snapshot, Source, SMALL_FILE};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_RANGE;

use crate::window::trace::mark;

const UI: Access = Access::Cached;
const PAGE: u64 = fastedit_core::source::PAGE as u64;
pub const STATUS_H: f32 = 26.0;
pub const FIND_H: f32 = 38.0;
const PAD: f32 = 8.0;
/// Clipboard limit; more would need several times this much memory.
const COPY_MAX: u64 = 100 * 1024 * 1024;
/// Rows kept laid out, in number and in UTF-16 units.
const TEXT_ROWS: usize = 1500;
const TEXT_UNITS: usize = 400_000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Move {
    Left,
    Right,
    WordLeft,
    WordRight,
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    DocHome,
    DocEnd,
}

pub enum Cmd {
    Move(Move, bool),
    Insert(String, EditKind),
    Backspace,
    Delete,
    Undo,
    Redo,
    Select(u64, u64),
    SelectAll,
    GotoLine(u64),
    Click { row: u64, x: f32, extend: bool },
    Word { row: u64, x: f32 },
    Scroll(i64),
    ScrollTo(f64),
    Copy { cut: bool },
}

/// Dialogs run after the borrow of `App` ends, because they pump messages.
pub enum Modal {
    Error(String),
    AskCopy,
    AskDirty(After),
    SaveChanged(PathBuf),
    SaveInPlace { path: PathBuf, force: bool, why: String },
    SaveAs,
}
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

struct Text {
    dec: Decoded,
    line: gfx::Line,
}
#[derive(Clone)]
struct Row {
    start: u64,
    /// Content without a byte order mark and without the line ending.
    from: u64,
    to: u64,
    next: Option<u64>,
    text: Rc<Text>,
}
impl Row {
    fn x(&self, off: u64) -> f32 {
        self.text.line.x_of(self.unit(off))
    }
    fn unit(&self, off: u64) -> usize {
        self.text.dec.unit_at(off.clamp(self.from, self.to) as usize - self.from as usize)
    }
    fn offset(&self, unit: usize) -> u64 {
        self.from + self.text.dec.offsets[unit.min(self.text.dec.text.len())] as u64
    }
    fn at_x(&self, x: f32) -> u64 {
        let o = self.offset(self.text.line.unit_at(x));
        // The end of a cut row is drawn on the next row, so stay before it.
        if self.next == Some(o) && o > self.from { self.offset(self.text.dec.text.len() - 1) } else { o }
    }
}

#[derive(Default)]
pub struct Stats {
    /// Set by a measurement: when a complete frame first satisfies `want`, `shown` is its time.
    pub want: Option<fn(&App) -> bool>,
    pub shown: Option<Instant>,
    pub complete: bool,
    pub key_at: Option<Instant>,
    pub latencies: Vec<f32>,
    pub stall: f32,
    #[cfg(feature = "bench")]
    pub stall_at: String,
    pub external_at: Option<Instant>,
}

pub struct App {
    pub hwnd: HWND,
    pub gfx: Gfx,
    pub dpi: f32,
    pub size: (u32, u32),
    pub doc: Document,
    pub source: Arc<Source>,
    pub path: Option<PathBuf>,
    pub stamp: Option<Stamp>,
    pub state: State,
    pub token: u64,
    /// The latest request to open a file; the current one stays usable until it succeeds.
    opening: u64,
    cancel: Arc<AtomicBool>,
    progress: Arc<AtomicU64>,
    start: u64,
    crlf: bool,
    top: u64,
    x: f32,
    pub caret: u64,
    anchor: u64,
    goal_x: Option<f32>,
    reveal: bool,
    queue: VecDeque<Cmd>,
    /// Laid out rows by their exact bytes, with the frame that last used them.
    texts: HashMap<Vec<u8>, (u64, Rc<Text>)>,
    /// UTF-16 units of all rows in `texts`.
    units: usize,
    frame: u64,
    rows: Vec<(u64, f32)>,
    gutter: f32,
    pub blink: bool,
    pub focused: bool,
    pub comp: Option<(Vec<u16>, usize)>,
    pub external: Option<&'static str>,
    pub message: String,
    /// Where content that could not be saved was kept. Shown whenever there is no
    /// message, so that opening a file cannot clear it away unread.
    pub kept: Option<String>,
    pub find_open: Option<bool>,
    pub match_case: bool,
    find_cancel: Arc<AtomicBool>,
    find_note: String,
    saving: bool,
    /// The person chose to drop unsaved changes.
    pub abandon: bool,
    pub after: Option<After>,
    pub modals: VecDeque<Modal>,
    pub quit: bool,
    /// For the scroll bar: position, page and range.
    pub scroll: (u64, u64, u64),
    pub stats: Stats,
    born: Instant,
}

fn empty() -> (Document, Arc<Source>) {
    let s = Source::from_bytes(vec![], Enc::Utf8);
    (Document::new(Snapshot::from_source(s.clone(), Enc::Utf8)), s)
}
pub fn repaint_later() -> Arc<dyn Fn() + Send + Sync> {
    Arc::new(|| post(|_| {}))
}

impl App {
    pub fn new(hwnd: HWND, dpi: f32) -> windows::core::Result<App> {
        let (doc, source) = empty();
        Ok(App {
            hwnd,
            gfx: Gfx::new(hwnd, 15.0)?,
            dpi,
            size: (1, 1),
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
            top: 0,
            x: 0.0,
            caret: 0,
            anchor: 0,
            goal_x: None,
            reveal: false,
            queue: VecDeque::new(),
            texts: HashMap::new(),
            units: 0,
            frame: 0,
            rows: vec![],
            gutter: 50.0,
            blink: true,
            focused: true,
            comp: None,
            external: None,
            message: String::new(),
            kept: None,
            find_open: None,
            match_case: false,
            find_cancel: Default::default(),
            find_note: String::new(),
            saving: false,
            abandon: false,
            after: None,
            modals: VecDeque::new(),
            quit: false,
            scroll: (0, 1, 1),
            stats: Stats::default(),
            born: Instant::now(),
        })
    }

    pub fn title(&self) -> String {
        let name = self.path.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned());
        format!("{}{} - FastEdit", if self.doc.dirty() { "*" } else { "" }, plain(&name.unwrap_or("未命名".into())))
    }
    pub fn full_name(&self) -> String {
        self.path.as_ref().map_or("未命名".into(), |p| plain(&p.to_string_lossy()))
    }
    pub fn busy_saving(&self) -> bool {
        self.saving
    }
    fn snap(&self) -> &Snapshot {
        self.doc.snapshot()
    }
    fn enc(&self) -> Enc {
        self.snap().enc
    }

    /// Gets a target on the graphics card ready after the first frame, and moves to it
    /// once the person pauses. Returns (moved, something still under way).
    pub fn card_tick(&mut self, quiet: Duration, dragging: bool) -> (bool, bool) {
        // Not while the first file is still being opened, unless that takes long.
        let shown = self.stats.complete && (self.opening == 0 || self.path.is_some());
        if !self.quit && (shown || self.born.elapsed() > Duration::from_secs(5)) {
            self.gfx.prepare_card(self.size, self.dpi, Instant::now());
        }
        self.gfx.card.poll();
        let pause = card::idle(quiet, self.comp.is_some(), !self.queue.is_empty(), dragging);
        let moved = pause && self.gfx.card.ready() && {
            mark("換卡");
            self.gfx.switch(self.size)
        };
        (moved, self.gfx.card.waiting())
    }

    pub fn zoom(&mut self, d: f32) {
        let size = (self.gfx.font_size + d).clamp(8.0, 40.0);
        if self.gfx.set_font_size(size).is_ok() {
            self.clear_texts();
        }
    }

    // ---- Opening -------------------------------------------------------------------

    fn reset(&mut self, doc: Document, source: Arc<Source>) {
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Default::default();
        self.progress = Default::default();
        self.find_cancel.store(true, Ordering::Relaxed);
        self.token += 1;
        self.doc = doc;
        self.source = source;
        // Layouts are keyed by bytes alone, and the encoding may differ now.
        self.forget_texts();
        (self.top, self.x, self.caret, self.anchor, self.start) = (0, 0.0, 0, 0, 0);
        self.queue.clear();
        self.goal_x = None;
        self.reveal = false;
        self.external = None;
        self.comp = None;
        self.message.clear();
        self.find_note.clear();
    }
    pub fn new_file(&mut self) {
        let (doc, source) = empty();
        self.reset(doc, source);
        (self.path, self.stamp, self.state, self.crlf) = (None, None, State::Ready, true);
        watch(None);
    }

    /// `keep` restores the caret, for reloading.
    pub fn open(&mut self, path: PathBuf, keep: bool) {
        let seen = self.doc.revision();
        let at = if keep { (self.top, self.caret) } else { (0, 0) };
        self.opening += 1;
        let opening = self.opening;
        self.message = "正在開啟…".into();
        std::thread::spawn(move || {
            let r = files::open(&path, repaint_later());
            post(move |a| {
                if a.opening != opening {
                    return;
                }
                match r {
                    // Something was typed while the file was being opened: ask again.
                    Ok(_) if a.doc.dirty() && a.doc.revision() != seen => a.leave(After::Open(path)),
                    Ok(o) => a.opened(o, at),
                    Err(e) => {
                        a.message.clear();
                        a.modals.push_back(Modal::Error(format!("無法開啟 {}\n\n{e}", plain(&path.to_string_lossy()))));
                    }
                }
            });
        });
    }

    fn opened(&mut self, o: Opened, at: (u64, u64)) {
        self.reset(Document::new(Snapshot::from_source(o.source.clone(), o.enc)), o.source.clone());
        self.path = Some(o.path.clone());
        self.stamp = Some(o.stamp);
        self.state = State::Loading;
        let head = self.snap().read(0, self.snap().len().min(65536), UI).unwrap_or_default();
        self.start = o.enc.bom(&head) as u64;
        let u = o.enc.unit();
        self.crlf = match o.enc.after_nth_newline(&head, 1) {
            Some(i) if i >= 2 * u => o.enc.decode(&head[i - 2 * u..i]).text.first() == Some(&13),
            Some(_) => false,
            None => true,
        };
        (self.caret, self.anchor) = (self.start, self.start);
        if at != (0, 0) {
            // Offsets may have moved; row_start snaps them to something valid.
            self.queue.push_back(Cmd::ScrollTo(at.0 as f64 / self.snap().len().max(1) as f64));
        }
        watch(Some((self.token, o.path.clone(), o.stamp)));
        let (token, cancel, progress) = (self.token, self.cancel.clone(), self.progress.clone());
        std::thread::spawn(move || {
            let r = files::scan(&o, &cancel, &|n| {
                progress.fetch_max(n, Ordering::Relaxed);
            });
            post(move |a| {
                if a.token == token {
                    a.scanned(r);
                }
            });
        });
    }

    fn scanned(&mut self, r: Scan) {
        match r {
            Scan::Done { enc, stray } => {
                if enc != self.enc() {
                    self.set_encoding(enc);
                    self.message = format!("內容不是 UTF-8，已改用 {}", enc.name());
                } else if stray {
                    self.message = "檔案中有無法辨識的位元組，存檔時會原樣保留".into();
                }
                self.doc.index_ready();
                let small = self.source.len() <= SMALL_FILE;
                self.state = if small { State::Ready } else { State::ReadOnly };
            }
            Scan::Failed => {
                self.state = State::ReadOnly;
                self.message = "檔案讀取不完整，目前只能檢視；按 F5 重新載入".into();
            }
        }
    }

    /// Reads the same bytes with another encoding. Only for an unedited document.
    pub fn set_encoding(&mut self, enc: Enc) {
        if self.doc.dirty() {
            self.message = "請先存檔，再切換編碼".into();
            return;
        }
        if enc.unit() != self.enc().unit() {
            self.message = "此檔案不能在 UTF-16 與其他編碼之間切換".into();
            return;
        }
        self.doc = Document::new(Snapshot::from_source(self.source.clone(), enc));
        self.forget_texts();
        self.queue.push_back(Cmd::Select(self.caret, self.caret));
    }

    pub fn make_copy(&mut self) {
        if self.state != State::ReadOnly {
            return;
        }
        self.state = State::Copying;
        self.progress = Default::default();
        let (token, cancel, progress) = (self.token, self.cancel.clone(), self.progress.clone());
        let (src, path, stamp, enc) = (self.source.clone(), self.path.clone(), self.stamp, self.enc());
        std::thread::spawn(move || {
            let r = files::must_encrypt(stamp, path.as_deref()).and_then(|encrypted| {
                files::local_copy(&src, enc, &cancel, &|n| progress.store(n, Ordering::Relaxed), repaint_later(), encrypted)
            });
            let same = path.and_then(|p| Stamp::of_path(&p).ok()) == stamp;
            post(move |a| {
                if a.token != token {
                    return;
                }
                match r {
                    Ok(copy) => {
                        a.doc = Document::new(Snapshot::from_source(copy.clone(), a.enc()));
                        a.source = copy;
                        a.doc.index_ready();
                        a.caret = a.caret.min(a.snap().len());
                        a.anchor = a.anchor.min(a.snap().len());
                        a.shrunk();
                        a.state = State::Ready;
                        a.message = if same {
                            "已建立本機副本，可以編輯".into()
                        } else {
                            "已建立本機副本；原檔在複製期間有變動，存檔前請留意".into()
                        };
                    }
                    Err(e) => {
                        a.state = State::ReadOnly;
                        a.modals.push_back(Modal::Error(format!("無法建立本機副本\n\n{e}")));
                    }
                }
            });
        });
    }

    // ---- Saving --------------------------------------------------------------------

    pub fn save(&mut self, to: Option<PathBuf>, force: bool, in_place: bool) {
        if self.saving {
            return;
        }
        let Some(path) = to.clone().or(self.path.clone()) else {
            self.modals.push_back(Modal::SaveAs);
            return;
        };
        let same = self.path.as_ref() == Some(&path);
        if same && !self.doc.dirty() && !force {
            self.finish();
            return;
        }
        self.saving = true;
        self.message = "正在存檔…".into();
        let expect = if same && !force { self.stamp } else { None };
        let (opened, own) = (self.stamp, self.path.clone());
        let (snap, id, token) = (self.snap().clone(), self.doc.revision(), self.token);
        std::thread::spawn(move || {
            // Encryption follows the content, under whatever name it is saved. If the original
            // cannot be reached (a dropped share), saving elsewhere must still work, so what
            // was seen when it was opened has to do.
            let keep_encrypted = files::must_encrypt(opened, own.as_deref()).unwrap_or_else(|_| opened.is_some_and(|s| s.encrypted));
            let r = files::save(&snap, &path, expect, in_place, keep_encrypted);
            post(move |a| {
                a.saving = false;
                a.message.clear();
                if a.abandon {
                    return a.finish();
                }
                if a.token != token {
                    return;
                }
                match r {
                    Ok(stamp) => {
                        a.doc.saved(id);
                        a.path = Some(path.clone());
                        a.stamp = Some(stamp);
                        a.external = None;
                        a.message = "已存檔".into();
                        watch(Some((a.token, path, stamp)));
                        // Typing during the save leaves changes that are not on disk.
                        if let Some(next) = a.after.take() {
                            a.leave(next);
                        }
                    }
                    Err(SaveError::Changed) => a.modals.push_back(Modal::SaveChanged(path)),
                    Err(SaveError::NoTemp(e)) => a.modals.push_back(Modal::SaveInPlace { path, force, why: e.to_string() }),
                    Err(SaveError::Io(e)) => {
                        a.after = None;
                        a.modals.push_back(Modal::Error(format!("存檔失敗，您的內容仍在編輯器中\n\n{e}")));
                    }
                }
            });
        });
    }
    /// Runs `after`, asking first if there are unsaved changes.
    pub fn leave(&mut self, after: After) {
        self.after = Some(after.clone());
        if self.doc.dirty() {
            self.modals.push_back(Modal::AskDirty(after));
        } else {
            self.finish();
        }
    }
    pub fn finish(&mut self) {
        if self.saving {
            // Never stop in the middle of writing a file; the save calls this again.
            return;
        }
        self.abandon = false;
        match self.after.take() {
            Some(After::Quit) => self.quit = true,
            Some(After::New) => self.new_file(),
            Some(After::Open(p)) => {
                let keep = self.path.as_ref() == Some(&p);
                self.open(p, keep)
            }
            None => {}
        }
    }

    // ---- Search --------------------------------------------------------------------

    pub fn find(&mut self, text: String, back: bool) {
        self.find_cancel.store(true, Ordering::Relaxed);
        self.find_cancel = Default::default();
        if text.is_empty() {
            self.find_note.clear();
            return;
        }
        let q = match Query::new(&text, self.enc(), self.match_case) {
            Ok(q) => Arc::new(q),
            Err(c) => {
                self.find_note = format!("{} 沒有「{c}」這個字", self.enc().name());
                return;
            }
        };
        self.find_note = "搜尋中…".into();
        let (a, b) = self.selection();
        let (snap, cancel, id, token) =
            (self.snap().clone(), self.find_cancel.clone(), self.doc.revision(), self.token);
        std::thread::spawn(move || {
            let hit = if back {
                q.prev(&snap, a, &cancel).and_then(|h| match h {
                    None => q.prev(&snap, snap.len(), &cancel),
                    h => Ok(h),
                })
            } else {
                q.next(&snap, b, &cancel).and_then(|h| match h {
                    None => q.next(&snap, 0, &cancel),
                    h => Ok(h),
                })
            };
            let n = q.len();
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let failed = hit.is_err();
            let hit = hit.ok().flatten();
            let c = cancel.clone();
            post(move |a| {
                if c.load(Ordering::Relaxed) || a.doc.revision() != id || a.token != token {
                    return;
                }
                a.find_note = match hit {
                    Some(at) => {
                        a.push(Cmd::Select(at, at + n));
                        "計算筆數…".into()
                    }
                    None if failed => "讀取失敗".into(),
                    None => "找不到".into(),
                };
            });
            if hit.is_none() {
                return;
            }
            let t = Instant::now();
            if let Ok(Some(total)) = q.count(&snap, files::threads(), &cancel) {
                let secs = t.elapsed().as_secs_f32();
                post(move |a| {
                    if !cancel.load(Ordering::Relaxed) {
                        a.find_note = format!("共 {} 筆（{secs:.2} 秒）", commas(total));
                    }
                });
            }
        });
    }

    // ---- Commands ------------------------------------------------------------------

    pub fn push(&mut self, c: Cmd) {
        // Only the latest drag position matters; wheel steps add up.
        match (self.queue.back_mut(), &c) {
            (Some(Cmd::ScrollTo(old)), Cmd::ScrollTo(new)) => return *old = *new,
            (Some(Cmd::Scroll(old)), Cmd::Scroll(new)) => return *old += new,
            _ => {}
        }
        if self.queue.len() >= 64 && !matches!(self.state, State::Ready) {
            // The part of the file these wait for may never come back.
            self.queue.clear();
        }
        self.queue.push_back(c);
        self.pump();
    }
    /// Runs queued commands until one needs a page that is still being read.
    pub fn pump(&mut self) {
        while let Some(c) = self.queue.pop_front() {
            if self.run(&c).is_none() {
                self.queue.push_front(c);
                return;
            }
            self.blink = true;
        }
    }
    fn forget_texts(&mut self) {
        self.texts.clear();
        self.units = 0;
    }
    pub fn clear_texts(&mut self) {
        self.forget_texts();
        self.reveal = true;
    }
    #[cfg(feature = "bench")]
    pub fn pending(&self) -> usize {
        self.queue.len()
    }
    /// Cached layouts: rows, and their UTF-16 units.
    #[cfg(feature = "bench")]
    pub fn layouts(&self) -> (usize, usize) {
        (self.texts.len(), self.units)
    }
    #[cfg(feature = "bench")]
    pub fn drop_layouts(&mut self) {
        self.texts = HashMap::new();
        self.units = 0;
    }

    pub fn selection(&self) -> (u64, u64) {
        (self.caret.min(self.anchor), self.caret.max(self.anchor))
    }
    fn go(&mut self, to: u64, extend: bool) {
        self.caret = to.clamp(self.start.min(self.snap().len()), self.snap().len());
        if !extend {
            self.anchor = self.caret;
        }
        self.reveal = true;
        self.doc.break_group();
    }

    /// Whether the content may be changed now. `None` = still loading, try again.
    fn may_edit(&mut self) -> Option<bool> {
        match self.state {
            State::Ready => Some(true),
            State::Loading | State::Copying => None,
            State::ReadOnly => {
                self.queue.clear();
                self.modals.push_back(Modal::AskCopy);
                Some(false)
            }
        }
    }
    fn edit(&mut self, a: u64, b: u64, text: &[u8], kind: EditKind) {
        self.doc.edit(a, b, text, self.caret, kind);
        self.caret = a + text.len() as u64;
        self.anchor = self.caret;
        self.goal_x = None;
        self.reveal = true;
        self.message.clear();
        self.shrunk();
    }
    /// Positions on screen may lie past the end after an edit.
    fn shrunk(&mut self) {
        self.top = self.top.min(self.snap().len());
        self.rows.clear();
    }

    fn run(&mut self, c: &Cmd) -> Option<()> {
        if !matches!(c, Cmd::Move(Move::Up | Move::Down | Move::PageUp | Move::PageDown, _) | Cmd::Scroll(_) | Cmd::ScrollTo(_)) {
            self.goal_x = None;
        }
        let (a, b) = self.selection();
        match c {
            Cmd::Move(m, extend) => self.travel(*m, *extend)?,
            Cmd::Insert(s, kind) => {
                if !self.may_edit()? {
                    return Some(());
                }
                let eol = if self.crlf { "\r\n" } else { "\n" };
                let s = if s.contains(['\r', '\n']) {
                    s.replace("\r\n", "\n").replace('\r', "\n").replace('\n', eol)
                } else {
                    s.clone()
                };
                match self.enc().encode(&s) {
                    Ok(t) => self.edit(a, b, &t, if a == b { *kind } else { EditKind::Single }),
                    Err(ch) => self.message = format!("{} 沒有「{ch}」這個字，未輸入", self.enc().name()),
                }
            }
            Cmd::Backspace | Cmd::Delete => {
                if !self.may_edit()? {
                    return Some(());
                }
                if a != b {
                    self.edit(a, b, b"", EditKind::Single);
                } else if matches!(c, Cmd::Backspace) {
                    let p = self.left(a)?.max(self.start);
                    if p < a {
                        self.edit(p, a, b"", EditKind::Deleting);
                    }
                } else {
                    let n = self.right(a)?;
                    if n > a {
                        self.edit(a, n, b"", EditKind::Deleting);
                    }
                }
            }
            Cmd::Undo | Cmd::Redo => {
                let undo = matches!(c, Cmd::Undo);
                let to = if undo { self.doc.undo(self.caret) } else { self.doc.redo(self.caret) };
                self.shrunk();
                match to {
                    Some(to) => self.go(to, false),
                    None => self.message = if undo { "沒有可復原的步驟" } else { "沒有可重做的步驟" }.into(),
                }
            }
            Cmd::Select(a, b) => {
                self.go(*a, false);
                self.go(*b, true);
            }
            Cmd::SelectAll => {
                let all = self.snap().len();
                (self.anchor, self.caret) = (self.start.min(all), all);
                self.doc.break_group();
            }
            Cmd::GotoLine(n) => {
                let Some(total) = self.snap().newlines() else {
                    self.message = "行號計算中…".into();
                    return if self.state == State::Loading { None } else { Some(()) };
                };
                let to = self.snap().line_start((n.max(&1) - 1).min(total), UI)?;
                self.go(to, false);
            }
            Cmd::Click { row, x, extend } => {
                let to = self.row(*row)?.at_x(*x);
                self.go(to, *extend);
                self.reveal = false;
            }
            Cmd::Word { row, x } => {
                let r = self.row(*row)?;
                let t = &r.text.dec.text;
                if !t.is_empty() {
                    let u = r.unit(r.at_x(*x)).min(t.len() - 1);
                    let k = class(t[u]);
                    let from = t[..u].iter().rposition(|&c| class(c) != k).map_or(0, |i| i + 1);
                    let to = t[u..].iter().position(|&c| class(c) != k).map_or(t.len(), |i| u + i);
                    (self.anchor, self.caret) = (r.offset(from), r.offset(to));
                }
            }
            Cmd::Scroll(n) => {
                for _ in 0..n.unsigned_abs().min(10_000) {
                    let next = if *n < 0 { self.snap().prev_row(self.top, UI)? } else { self.snap().next_row(self.top, UI)? };
                    match next {
                        Some(t) if *n < 0 || !self.shows_end()? => self.top = t,
                        _ => break,
                    }
                }
                self.reveal = false;
            }
            Cmd::ScrollTo(f) => {
                let u = self.enc().unit() as u64;
                let p = (self.snap().len() as f64 * f) as u64 / u * u;
                self.top = self.snap().row_start(p.min(self.snap().len()), UI)?;
                self.reveal = false;
            }
            Cmd::Copy { cut } => {
                if a == b {
                    return Some(());
                }
                if b - a > COPY_MAX {
                    self.message = "選取範圍超過 100 MB，無法複製到剪貼簿".into();
                    return Some(());
                }
                if *cut && !self.may_edit()? {
                    return Some(());
                }
                let (snap, enc) = (self.snap().clone(), self.enc());
                let put = move |bytes: Vec<u8>| enc.decode(&bytes).text;
                if b - a < 1 << 20 {
                    let t = put(snap.read(a, b, UI)?);
                    self.copied(&t, a, b, *cut);
                } else {
                    let (cut, id, token) = (*cut, self.doc.revision(), self.token);
                    std::thread::spawn(move || {
                        let mut v = vec![];
                        let t = snap.read_into(a, b, &mut v).is_ok().then(|| put(v));
                        post(move |app| match t {
                            // Only cut what is still there.
                            Some(t) => app.copied(&t, a, b, cut && (app.doc.revision(), app.token) == (id, token)),
                            None => app.message = "讀取失敗，沒有複製".into(),
                        });
                    });
                }
            }
        }
        Some(())
    }

    /// Puts text on the clipboard; what is cut goes away only after that worked.
    fn copied(&mut self, t: &[u16], a: u64, b: u64, cut: bool) {
        if !crate::window::set_clipboard(self.hwnd, t) {
            self.message = "剪貼簿正被其他程式使用，沒有複製".into();
        } else if cut {
            self.edit(a, b, b"", EditKind::Single);
        }
    }
    fn left(&mut self, p: u64) -> Option<u64> {
        let r = self.row(self.snap().row_start(p, UI)?)?;
        if p > r.from {
            let u = r.unit(p);
            return Some(r.offset(r.text.line.cluster(u.saturating_sub(1)).0).min(p));
        }
        let Some(prev) = self.snap().prev_row(r.start, UI)? else { return Some(p) };
        let r2 = self.row(prev)?;
        if r2.to < r.start || r2.to == r2.from {
            return Some(r2.to);
        }
        Some(r2.offset(r2.text.line.cluster(r2.text.dec.text.len() - 1).0))
    }
    fn right(&mut self, p: u64) -> Option<u64> {
        let r = self.row(self.snap().row_start(p, UI)?)?;
        if p < r.to {
            let (s, n) = r.text.line.cluster(r.unit(p));
            return Some(r.offset(s + n));
        }
        Some(r.next.unwrap_or(p))
    }

    fn travel(&mut self, m: Move, extend: bool) -> Option<()> {
        let (a, b) = self.selection();
        let to = match m {
            Move::Left if a != b && !extend => a,
            Move::Right if a != b && !extend => b,
            Move::Left => self.left(self.caret)?,
            Move::Right => self.right(self.caret)?,
            Move::WordLeft | Move::WordRight => {
                let r = self.row(self.snap().row_start(self.caret, UI)?)?;
                let (t, u) = (&r.text.dec.text, r.unit(self.caret));
                let blank = |c: &u16| class(*c) == 0;
                if m == Move::WordLeft {
                    let end = t[..u].iter().rposition(|c| !blank(c)).map(|i| i + 1);
                    match end {
                        None if u > 0 => r.from,
                        None => self.left(self.caret)?,
                        Some(e) => {
                            let k = class(t[e - 1]);
                            r.offset(t[..e].iter().rposition(|&c| class(c) != k).map_or(0, |i| i + 1))
                        }
                    }
                } else if u >= t.len() {
                    self.right(self.caret)?
                } else {
                    let k = class(t[u]);
                    let e = t[u..].iter().position(|&c| class(c) != k).map_or(t.len(), |i| u + i);
                    r.offset(t[e..].iter().position(|c| !blank(c)).map_or(t.len(), |i| e + i))
                }
            }
            Move::Home => {
                let r = self.row(self.snap().row_start(self.caret, UI)?)?;
                let indent = r.text.dec.text.iter().position(|&c| class(c) != 0).unwrap_or(0);
                let first = r.offset(indent);
                if self.caret == first { r.from } else { first }
            }
            Move::End => {
                let r = self.row(self.snap().row_start(self.caret, UI)?)?;
                if r.next == Some(r.to) && r.to > r.from { r.offset(r.text.dec.text.len() - 1) } else { r.to }
            }
            Move::DocHome => self.start,
            Move::DocEnd => self.snap().len(),
            Move::Up | Move::Down | Move::PageUp | Move::PageDown => {
                let up = matches!(m, Move::Up | Move::PageUp);
                let page = matches!(m, Move::PageUp | Move::PageDown);
                let n = if page { self.visible().saturating_sub(1).max(1) } else { 1 };
                let mut row = self.snap().row_start(self.caret, UI)?;
                let r = self.row(row)?;
                let x = self.goal_x.unwrap_or_else(|| r.x(self.caret));
                let mut top = self.top;
                for _ in 0..n {
                    let step = |at| if up { self.snap().prev_row(at, UI) } else { self.snap().next_row(at, UI) };
                    match step(row)? {
                        Some(t) => row = t,
                        None => break,
                    }
                    if page {
                        top = step(top)?.unwrap_or(top);
                    }
                }
                let to = self.row(row)?.at_x(x);
                self.top = top;
                self.go(to, extend);
                self.goal_x = Some(x);
                return Some(());
            }
        };
        self.go(to, extend);
        Some(())
    }

    // ---- Layout --------------------------------------------------------------------

    fn dip(&self, px: u32) -> f32 {
        px as f32 * 96.0 / self.dpi
    }
    fn head(&self) -> f32 {
        if self.find_open.is_some() { FIND_H } else { 0.0 }
    }
    fn body(&self) -> f32 {
        (self.dip(self.size.1) - self.head() - STATUS_H).max(0.0)
    }
    fn visible(&self) -> usize {
        (self.body() / self.gfx.line_height) as usize
    }

    fn row(&mut self, start: u64) -> Option<Row> {
        let s = self.doc.snapshot();
        let next = s.next_row(start, UI)?;
        let end = next.unwrap_or(s.len());
        let from = start.max(self.start.min(end));
        let mut b = s.read(from, end, UI)?;
        let e = s.enc;
        if next.is_some() && e.after_last_newline(&b) == Some(b.len()) {
            b.truncate(b.len() - e.unit());
            if b.len() >= e.unit() && e.decode(&b[b.len() - e.unit()..]).text == [13] {
                b.truncate(b.len() - e.unit());
            }
        }
        let to = from + b.len() as u64;
        if let Some((used, t)) = self.texts.get_mut(&b) {
            *used = self.frame;
            return Some(Row { start, from, to, next, text: t.clone() });
        }
        let dec = e.decode(&b);
        // Control characters get visible stand-ins of the same length.
        let shown: Vec<u16> = dec.text.iter().map(|&c| stand_in(c)).collect();
        let text = Rc::new(Text { line: self.gfx.line(shown)?, dec });
        let n = text.dec.text.len();
        if self.texts.len() > TEXT_ROWS || self.units + n > TEXT_UNITS {
            let (old, units) = (self.frame.saturating_sub(2), &mut self.units);
            self.texts.retain(|_, v| {
                let keep = v.0 >= old;
                if !keep {
                    *units -= v.1.dec.text.len();
                }
                keep
            });
        }
        self.units += n;
        self.texts.insert(b, (self.frame, text.clone()));
        Some(Row { start, from, to, next, text })
    }

    /// Whether the last row already fits on screen.
    fn shows_end(&self) -> Option<bool> {
        let mut at = self.top;
        for _ in 0..self.visible() {
            match self.snap().next_row(at, UI)? {
                Some(n) => at = n,
                None => return Some(true),
            }
        }
        Some(false)
    }

    /// Scrolls so the caret can be seen. `None` while its page is being read.
    fn show_caret(&mut self) -> Option<()> {
        let row = self.snap().row_start(self.caret, UI)?;
        let n = self.visible().max(1);
        if row < self.top {
            let near = (0..3).try_fold(row, |at, _| self.snap().next_row(at, UI)?.or(Some(at)))? >= self.top;
            self.top = self.up(row, if near { 0 } else { n / 2 })?;
        } else {
            let (mut at, mut i) = (self.top, 0);
            while at < row && i < n + 3 {
                match self.snap().next_row(at, UI)? {
                    Some(t) => at = t,
                    None => break,
                }
                i += 1;
            }
            if at != row {
                self.top = self.up(row, n / 2)?;
                while self.top > 0 && self.shows_end()? {
                    // Near the end, fill the screen instead of centering.
                    let last = self.snap().row_start(self.snap().len(), UI)?;
                    self.top = self.up(last, n - 1)?;
                    break;
                }
            } else if i >= n {
                self.top = self.up(row, n - 1)?;
            }
        }
        let x = self.row(row)?.x(self.caret);
        let w = self.dip(self.size.0) - self.gutter - 2.0 * PAD;
        let margin = (self.gfx.char_width * 4.0).min(w / 4.0);
        if x - self.x < 0.0 {
            self.x = (x - margin).max(0.0);
        } else if x - self.x > w - margin {
            self.x = x - w + margin;
        }
        self.reveal = false;
        Some(())
    }
    fn up(&self, mut row: u64, n: usize) -> Option<u64> {
        for _ in 0..n {
            match self.snap().prev_row(row, UI)? {
                Some(p) => row = p,
                None => break,
            }
        }
        Some(row)
    }

    /// The row under a point given in pixels, and the x position inside it.
    pub fn hit(&self, px: i32, py: i32) -> Option<(u64, f32)> {
        let (x, y) = (px as f32 * 96.0 / self.dpi, py as f32 * 96.0 / self.dpi);
        let i = self.rows.partition_point(|r| r.1 <= y).max(1) - 1;
        Some((self.rows.get(i)?.0, x - self.gutter - PAD + self.x))
    }
    /// -1 above the text, 1 below it.
    pub fn beyond(&self, py: i32) -> i64 {
        let y = py as f32 * 96.0 / self.dpi;
        (y > self.head() + self.body()) as i64 - (y < self.head()) as i64
    }
    pub fn pan(&mut self, d: f32) {
        self.x = (self.x + d).max(0.0);
    }

    // ---- Drawing -------------------------------------------------------------------

    /// Returns the caret rectangle in pixels, for the input method window.
    pub fn paint(&mut self) -> Option<(i32, i32, i32)> {
        mark("開始");
        self.pump();
        mark("指令");
        self.frame += 1;
        let mut complete = self.queue.is_empty();
        if self.reveal && self.show_caret().is_none() {
            complete = false;
        }
        let (w, h) = (self.dip(self.size.0), self.dip(self.size.1));
        let (y0, body, lh) = (self.head(), self.body(), self.gfx.line_height);
        let lines = self.snap().newlines().unwrap_or(self.snap().len() / 40);
        let digits = (lines + 1).max(999).to_string().len();
        self.gutter = digits as f32 * self.gfx.char_width + 2.0 * PAD;

        struct Line {
            y: f32,
            number: Option<u64>,
            row: Row,
        }
        let mut out: Vec<Line> = vec![];
        let (mut at, mut y) = (Some(self.top), y0);
        let mut waiting = None;
        while y < y0 + body {
            let Some(p) = at else { break };
            let Some(row) = self.row(p) else {
                waiting = Some(y);
                complete = false;
                break;
            };
            let u = self.enc().unit() as u64;
            let first = p == 0 || self.snap().read(p - u, p, UI).is_some_and(|b| self.enc().count_newlines(&b) == 1);
            let number = if first { self.snap().line_of(p, UI).map(|n| n + 1) } else { None };
            at = row.next;
            out.push(Line { y, number, row });
            y += lh;
        }
        self.rows = out.iter().map(|l| (l.row.start, l.y)).collect();
        let len = self.snap().len();
        let bottom = at.unwrap_or(len);
        self.scroll = (self.top, bottom.saturating_sub(self.top).max(1), len.max(1));

        let (a, b) = self.selection();
        let tx = self.gutter + PAD - self.x;
        let mut caret = None;
        // Text being composed is drawn in place, inside a copy of its row.
        let mut composing = None;
        if let Some((comp, cur)) = &self.comp {
            if let Some(l) = out.iter().find(|l| l.row.start <= a && a <= l.row.to && l.row.next.is_none_or(|n| a < n)) {
                let u = l.row.unit(a);
                let t = composed(&l.row.text.dec.text, u, comp);
                if let Ok(layout) = self.gfx.layout(&t) {
                    let r = DWRITE_TEXT_RANGE { startPosition: u as u32, length: comp.len() as u32 };
                    let _ = unsafe { layout.SetUnderline(true, r) };
                    caret = Some((tx + gfx::x_of(&layout, u + cur), l.y));
                    composing = Some((l.row.start, layout));
                }
            }
        }
        if caret.is_none() {
            caret = out
                .iter()
                .find(|l| l.row.start <= self.caret && l.row.next.map_or(self.caret <= len, |n| self.caret < n))
                .map(|l| (tx + l.row.x(self.caret), l.y));
        }
        let (left, right) = self.status();
        let wait_text = if self.source.read_failures() > 0 { "目前讀不到這一段，連線恢復後會自動顯示" } else { "載入中…" };
        let show_caret = self.focused && self.blink;
        let find = self.find_open.map(|goto| {
            if goto {
                "輸入行號後按 Enter".to_string()
            } else {
                let case = if self.match_case { "區分大小寫" } else { "不分大小寫" };
                format!("{}　Enter 下一筆，Shift+Enter 上一筆，Alt+C {case}", self.find_note)
            }
        });
        let ui = self.gfx.ui.clone();
        let (gutter, dpi) = (self.gutter, self.dpi);
        let ink = rgb(0x1F2328);
        mark("排版");
        let ok = self.gfx.frame(self.size, dpi, |c| {
            c.clear(rgb(0xFFFFFF));
            c.rect(0.0, y0, gutter, body, rgb(0xF6F8FA));
            for l in &out {
                if let Some(n) = l.number {
                    c.text(&n.to_string(), &ui, PAD, l.y, gutter - PAD, lh, rgb(0x8C959F));
                }
            }
            c.clip(gutter, y0, w - gutter, body, || {
                for l in &out {
                    let r = &l.row;
                    if a < b && a <= r.to && b > r.start && composing.is_none() {
                        let (x1, x2) = (r.x(a.max(r.from)), r.x(b.min(r.to)));
                        let eol = if r.next.is_some_and(|n| b >= n && n > r.to) { lh * 0.35 } else { 0.0 };
                        c.rect(tx + x1, l.y, x2 - x1 + eol, lh, rgb(0xB6D7FF));
                    }
                    match &composing {
                        Some((s, layout)) if *s == r.start => c.layout(tx, l.y, layout, ink),
                        _ => c.line(tx, l.y, &r.text.line, ink, (gutter, w)),
                    }
                }
                if let Some(y) = waiting {
                    c.text(wait_text, &ui, gutter + PAD, y, w, lh, rgb(0x8C959F));
                }
                if let (Some((x, y)), true) = (caret, show_caret) {
                    c.rect(x.max(gutter), y, 1.5, lh, ink);
                }
            });
            if let Some(t) = &find {
                c.rect(0.0, 0.0, w, FIND_H, rgb(0xEAEEF2));
                c.text(t, &ui, 330.0, 0.0, w - 330.0, FIND_H, ink);
            }
            c.rect(0.0, h - STATUS_H, w, STATUS_H, rgb(0xEAEEF2));
            c.text(&left, &ui, PAD, h - STATUS_H, w - 380.0, STATUS_H, ink);
            c.text(&right, &ui, (w - 370.0).max(PAD), h - STATUS_H, 370.0, STATUS_H, ink);
        });
        let now = Instant::now();
        mark("顯示");
        self.stats.complete = complete && ok;
        if self.stats.complete {
            #[cfg(feature = "bench")]
            if crate::boot::frame(self.path.is_some(), self.queue.len()) {
                self.quit = true;
            }
            // Not while the first file is still being opened.
            if self.opening == 0 || self.path.is_some() {
                crate::window::tidy_once();
            }
            if self.stats.want.is_some_and(|f| f(self)) {
                self.stats.want = None;
                self.stats.shown = Some(now);
            }
            if let Some(t) = self.stats.key_at.take() {
                self.stats.latencies.push((now - t).as_secs_f32() * 1e3);
            }
            // Fetch the neighbouring pages now, so scrolling or typing into them
            // does not wait for a busy disk.
            for p in [self.top.checked_sub(PAGE), Some(bottom + PAGE), Some(bottom + 2 * PAGE)].into_iter().flatten() {
                if p < len {
                    let _ = self.snap().read(p, p + 1, UI);
                }
            }
        }
        let px = |v: f32| (v * dpi / 96.0) as i32;
        caret.map(|(x, y)| (px(x), px(y), px(lh)))
    }

    fn status(&self) -> (String, String) {
        let pct = || self.progress.load(Ordering::Relaxed) * 100 / self.source.len().max(1);
        let mut left: Vec<String> = vec![];
        if let Some(e) = self.external {
            left.push(format!("⚠ {e}，按 F5 重新載入"));
        }
        match self.state {
            State::Loading if self.source.len() > 1 << 20 => left.push(format!("背景載入 {}%", pct())),
            State::Copying => left.push(format!("正在建立本機副本 {}%", pct())),
            State::ReadOnly => left.push("大型檔案，唯讀檢視".into()),
            _ => {}
        }
        if !self.message.is_empty() {
            left.push(self.message.clone());
        } else if let Some(k) = &self.kept {
            left.push(k.clone());
        }
        let line = self.snap().line_of(self.caret, UI);
        let col = line.and_then(|n| self.snap().line_start(n, UI)).map(|s| self.caret.saturating_sub(s) / self.enc().unit() as u64);
        let col = match (line, col) {
            // Columns count characters; far into a huge line only the byte position is cheap.
            (Some(n), Some(c)) if c < 1 << 16 => {
                let b = self.snap().read(self.caret - c * self.enc().unit() as u64, self.caret, UI).unwrap_or_default();
                format!("第 {} 行，第 {} 字", commas(n + 1), commas(self.enc().decode(&b).text.len() as u64 + 1))
            }
            (Some(n), _) => format!("第 {} 行", commas(n + 1)),
            _ => format!("位置 {}", commas(self.caret)),
        };
        let (a, b) = self.selection();
        let sel = if a < b { format!("（選取 {}）", size(b - a)) } else { String::new() };
        let eol = if self.crlf { "CRLF" } else { "LF" };
        (left.join("　"), format!("{col}{sel}　{}　{}　{eol}", size(self.snap().len()), self.enc().name()))
    }
}

/// Characters that are invisible, or that make text read differently from what it is,
/// are shown as a visible mark.
pub fn stand_in(c: u16) -> u16 {
    match c {
        9 => 9,
        0..=31 => 0x2400 + c,
        127 => 0x2421,
        0x2028 | 0x2029 | 0x85 => 0x2424,
        0x80..=0x9F => 0x2426,
        0x202A..=0x202E | 0x2066..=0x2069 | 0x200E | 0x200F | 0x061C => 0x21C4,
        0x200B..=0x200D | 0x2060..=0x2065 | 0xFEFF | 0xAD | 0x034F | 0x115F | 0x1160 | 0x180E | 0x3164 | 0xFFA0 => 0x237D,
        // Half of an invisible tag character.
        0xDB40 => 0x237D,
        c => c,
    }
}
/// A row's text while composing at `at`: stand-ins around the composed text.
fn composed(text: &[u16], at: usize, comp: &[u16]) -> Vec<u16> {
    let mut t: Vec<u16> = text.iter().map(|&c| stand_in(c)).collect();
    t.splice(at..at, comp.iter().copied());
    t
}
/// For file names in titles and questions.
pub fn plain(s: &str) -> String {
    let t: Vec<u16> = s.encode_utf16().map(|c| if c == 9 { 0x2409 } else { stand_in(c) }).collect();
    String::from_utf16_lossy(&t)
}

/// 0 blank, 1 word, 2 punctuation, 3 other scripts such as Chinese.
fn class(c: u16) -> u8 {
    match c {
        0..=32 | 0x3000 | 0xA0 => 0,
        c if c < 128 && ((c as u8).is_ascii_alphanumeric() || c as u8 == b'_') => 1,
        0x3001..=0x303F | 0xFF01..=0xFF0F | 0xFF1A..=0xFF20 => 2,
        c if c < 128 => 2,
        _ => 3,
    }
}
pub fn commas(n: u64) -> String {
    let s = n.to_string();
    let mut o = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            o.push(',');
        }
        o.push(c);
    }
    o
}
pub fn size(n: u64) -> String {
    match n {
        0..=1023 => format!("{n} 位元組"),
        1024..=1048575 => format!("{:.1} KB", n as f64 / 1024.0),
        1048576..=1073741823 => format!("{:.1} MB", n as f64 / 1048576.0),
        _ => format!("{:.2} GB", n as f64 / 1073741824.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_text_is_limited_by_length() {
        let mut app = App::new(HWND::default(), 96.0).unwrap();
        // 400 different rows of one long line.
        let bytes: Vec<u8> = (0..400).flat_map(|i| format!("{i:08}").repeat(256).into_bytes()).collect();
        let source = Source::from_bytes(bytes, Enc::Utf8);
        app.doc = Document::new(Snapshot::from_source(source.clone(), Enc::Utf8));
        app.source = source;
        let mut at = Some(0);
        while let Some(p) = at.filter(|&p| p < app.snap().len()) {
            app.frame += 1;
            at = app.row(p).unwrap().next;
            assert_eq!(app.units, app.texts.values().map(|t| t.1.dec.text.len()).sum::<usize>());
            assert!(app.units <= TEXT_UNITS);
        }
        app.clear_texts();
        assert_eq!(app.units, 0);
    }

    #[test]
    fn a_new_document_does_not_reuse_layouts() {
        let mut app = App::new(HWND::default(), 96.0).unwrap();
        let bytes = vec![0xA4, 0xA4, 0xA4, 0xE5];
        let mut shown = vec![];
        for enc in [Enc::Gb18030, Enc::Big5] {
            let source = Source::from_bytes(bytes.clone(), enc);
            app.reset(Document::new(Snapshot::from_source(source.clone(), enc)), source);
            let text = app.row(0).unwrap().text.dec.text.clone();
            assert_eq!(text, enc.decode(&bytes).text);
            assert_eq!(app.units, text.len());
            shown.push(text);
        }
        assert_ne!(shown[0], shown[1]);
    }

    #[test]
    fn composing_keeps_marks_for_invisible_characters() {
        let text: Vec<u16> = "a\u{202E}b\u{200B}c".encode_utf16().collect();
        let comp: Vec<u16> = "中\u{200B}".encode_utf16().collect();
        let t = composed(&text, 2, &comp);
        assert_eq!(t.len(), text.len() + comp.len());
        assert_eq!(t[2..4], comp[..]);
        let around = [&t[..2], &t[4..]].concat();
        assert_eq!(around, "a\u{21C4}b\u{237D}c".encode_utf16().collect::<Vec<u16>>());
    }
}
