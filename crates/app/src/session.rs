//! Each main window serialises checkpoints through a single writer. The UI
//! copies paths and positions, without opening the files they name.
use crate::app::{App, Ask};
use crate::background;
use crate::files::store::{Loaded, Store};
use crate::files::Stamp;
use crate::memory::Parked;
use crate::tab::{State, Tab};
use crate::window::post;
use fastedit_core::filelist::path_key;
use fastedit_core::session::{Entry, FileState, Session};
use fastedit_core::settings::Settings;
use fastedit_core::{Document, Enc, Snapshot, Source};
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

mod restore;
#[cfg(test)]
mod crash;
#[cfg(test)]
mod tests;

impl From<Stamp> for FileState {
    fn from(s: Stamp) -> Self {
        Self { len: s.len, modified: s.modified, id: s.id, encrypted: s.encrypted }
    }
}
impl From<FileState> for Stamp {
    fn from(s: FileState) -> Self {
        Self { len: s.len, modified: s.modified, id: s.id, encrypted: s.encrypted }
    }
}

#[derive(Default)]
pub struct Journal {
    /// None in a separate window, during startup and outside a normal run.
    store: Option<Arc<Mutex<Store>>>,
    loading: Option<u64>,
    initial: Vec<PathBuf>,
    before_load: Settings,
    recent_changed: bool,
    purge_recent: bool,
    pub(crate) allow_failed_exit: bool,
    writing: bool,
    /// Last durable state. Only a successful write advances it.
    last: Option<Session>,
    settings: Option<Settings>,
    checked: Option<Instant>,
    failed: bool,
    backup_off: bool,
}

fn spelling(path: &Path) -> io::Result<String> {
    path.to_str().map(String::from).ok_or_else(|| io::Error::other("檔名無法無損轉成文字，未更新工作階段"))
}

impl Tab {
    fn session_entry(&self) -> io::Result<Option<Entry>> {
        let b = &self.buf;
        let Some(path) = self.file() else { return Ok(None) };
        let enc = match b.parked {
            Some(Parked::Session(enc)) => enc,
            Some(Parked::Verified(_)) => Some(b.doc.snapshot().enc),
            Some(Parked::First(_)) => None,
            None if b.path.is_none() || b.guessing => None,
            None => Some(b.doc.snapshot().enc),
        };
        // Without a durable draft these positions refer to the original file.
        let limit = b.stamp.map_or(0, |s| s.len);
        Ok(Some(Entry {
            path: Some(spelling(path)?),
            stamp: b.stamp.map(Into::into),
            enc,
            top: self.view.top.min(limit),
            caret: self.view.caret.min(limit),
            anchor: self.view.anchor.min(limit),
            x: self.view.x,
            crlf: b.crlf,
            mark: self.mark,
            untitled: b.untitled,
            backup: None,
            digest: b.digest,
        }))
    }

    /// A tab label and saved position only. Even its file attributes wait
    /// until the tab is selected.
    fn dormant(e: &Entry) -> Self {
        let mut t = Self::new();
        let enc = e.enc.unwrap_or(Enc::Utf8);
        if enc != Enc::Utf8 {
            t.buf.source = Source::from_bytes(Vec::new(), enc);
            t.buf.doc = Document::new(Snapshot::from_source(t.buf.source.clone(), enc));
        }
        t.mark = e.mark;
        t.buf.path = e.path.as_ref().map(PathBuf::from);
        t.buf.stamp = e.stamp.map(Into::into);
        t.buf.digest = e.digest;
        t.buf.state = State::Loading;
        t.buf.parked = Some(Parked::Session(e.enc));
        t.buf.crlf = e.crlf;
        t.buf.untitled = e.untitled.max(1);
        (t.view.top, t.view.caret, t.view.anchor, t.view.x) = (e.top, e.caret, e.anchor, e.x);
        t
    }
}

impl App {
    pub fn start_session(&mut self, files: Vec<PathBuf>) {
        self.journal.initial = files;
        self.begin_session(None);
    }

    pub fn begin_session(&mut self, base: Option<PathBuf>) {
        if self.journal.loading.is_some() || self.journal.store.is_some() {
            return;
        }
        let token = self.id();
        self.journal.before_load = self.settings();
        self.journal.loading = Some(token);
        let started = background::spawn(move || {
            let r = base.map_or_else(Store::acquire, Store::at).map(|mut store| {
                let contents = store.load();
                (store, contents)
            });
            post(move |a| {
                if a.journal.loading == Some(token) {
                    a.got_session(r);
                }
            });
        });
        if let Err(e) = started {
            self.got_session(Err(e));
        }
    }

    fn got_session(&mut self, result: io::Result<(Store, Loaded)>) {
        self.journal.loading = None;
        let pristine = self.pristine();
        self.install_session(result);
        let files = std::mem::take(&mut self.journal.initial);
        if !pristine && files.len() <= fastedit_core::tabs::ASK_ABOVE {
            // A late command line must not end composition or steal the
            // cursor from someone who has already started typing.
            for p in files {
                let path = std::path::absolute(&p).unwrap_or(p);
                if self.holder(&path.to_string_lossy()).is_none() {
                    let id = self.add_tab();
                    self.load(id, path, false, crate::opening::Load::Asked { made: true });
                }
            }
        } else {
            self.open_files(files);
        }
        if self.tab().buf.parked.is_some() && self.tab().buf.wanted.is_none() {
            self.shown();
        }
    }

    fn install_session(&mut self, result: io::Result<(Store, Loaded)>) {
        let (store, loaded) = match result {
            Ok(pair) => pair,
            Err(e) => {
                self.kept = Some(if e.kind() == io::ErrorKind::WouldBlock {
                    "這是獨立視窗，不讀寫工作階段或備份".into()
                } else {
                    format!("無法讀取工作階段，本視窗不寫入設定或備份（{e}）")
                });
                return;
            }
        };
        let Loaded { session, settings, warning } = loaded;
        if !warning.is_empty() {
            self.kept = Some(warning);
        }
        if session.tabs.iter().any(|t| t.backup.is_some()) {
            // Do not overwrite a session containing drafts we could not read.
            self.kept = Some("工作階段含有無法還原的備份，已保留原檔並停止更新".into());
            return;
        }
        let missing = store.needs_settings();
        if !cfg!(feature = "bench") || cfg!(test) {
            self.journal.store = Some(Arc::new(Mutex::new(store)));
        }
        self.journal.backup_off = !settings.backup;
        self.apply_session(&session, settings);
        self.journal.last = Some(session);
        self.journal.settings = (!missing).then_some(settings);
    }

    pub fn clear_recent(&mut self) {
        self.recent_files.files.clear();
        self.journal.purge_recent = true;
        self.journal.checked = None;
    }

    pub fn toggle_recent(&mut self) {
        self.recent_shown.clear();
        self.journal.recent_changed = true;
        self.recent_files.set_on(!self.recent_files.on);
        if !self.recent_files.on {
            self.clear_recent();
        }
    }

    fn pristine(&self) -> bool {
        self.tabs.len() == 1
            && self.tab().buf.is_blank()
            && self.tab().view.comp.is_none()
            && self.tab().view.queue.is_empty()
            && self.tab().mark == Default::default()
    }

    fn apply_session(&mut self, s: &Session, settings: Settings) {
        let before = self.journal.before_load;
        if self.strip.single == before.single_row && self.strip.single != settings.single_row {
            self.strip.set_single(settings.single_row);
        }
        if self.gfx.font_size == before.font_size as f32 && self.gfx.font_size != settings.font_size as f32 {
            self.zoom(settings.font_size as f32 - self.gfx.font_size);
        }
        if !self.journal.recent_changed {
            self.recent_files.set_on(settings.recent);
        }
        if !self.recent_files.on && !s.recent.is_empty() {
            self.clear_recent();
        }
        if self.recent_files.on && !self.journal.purge_recent {
            let newer = std::mem::take(&mut self.recent_files.files);
            for p in s.recent.iter().rev() {
                self.recent_files.add(Path::new(p));
            }
            for p in newer.iter().rev() {
                self.recent_files.add(p);
            }
        }
        if s.tabs.is_empty() {
            return;
        }
        // A command line file, an IME composition, or text typed while waiting
        // keeps both its tab and the focus. Do not revive duplicate paths.
        let pristine = self.pristine();
        let current = self.id();
        let mut known: HashSet<_> = self.tabs.iter().filter_map(Tab::file).map(|p| path_key(&p.to_string_lossy())).collect();
        let mut added = Vec::with_capacity(s.tabs.len());
        let mut front = None;
        for (i, e) in s.tabs.iter().enumerate() {
            let Some(path) = e.path.as_ref() else { continue };
            if !known.insert(path_key(path)) {
                continue;
            }
            let tab = Tab::dormant(e);
            if i == s.active {
                front = Some(tab.id);
            }
            added.push(tab);
        }
        if added.is_empty() {
            return;
        }
        if pristine {
            self.recent.remove(current);
            self.tabs.clear();
        }
        for t in &added {
            self.recent.add(t.id);
        }
        self.tabs.extend(added);
        self.tabs.sort_by_key(|t| !t.mark.pinned);
        self.active = self.at(if pristine { front.unwrap_or(self.tabs[0].id) } else { current }).unwrap_or(0);
        if pristine {
            self.recent.used(self.id());
        }
    }

    fn settings(&self) -> Settings {
        Settings {
            recent: self.recent_files.on,
            single_row: self.strip.single,
            backup: !self.journal.backup_off,
            font_size: self.gfx.font_size as u32,
        }
    }

    fn session(&self) -> io::Result<Session> {
        let mut record = Session::default();
        for (i, tab) in self.tabs.iter().enumerate() {
            if let Some(entry) = tab.session_entry()? {
                if i == self.active {
                    record.active = record.tabs.len();
                }
                record.tabs.push(entry);
            }
        }
        if self.recent_files.on {
            record.recent = self.recent_files.files.iter().map(|p| spelling(p)).collect::<io::Result<_>>()?;
        }
        Ok(record)
    }

    /// A normal close waits for its final generation. A changed tab, cancellation
    /// or late load causes another comparison before the window can disappear.
    pub fn checkpoint(&mut self, exiting: bool) -> bool {
        if self.journal.loading.is_some() || self.journal.writing {
            return false;
        }
        let Some(store) = self.journal.store.clone() else { return true };
        if !exiting && self.quit {
            return false;
        }
        if exiting && self.journal.allow_failed_exit {
            return true;
        }
        let interval = if self.journal.failed { 15 } else { 2 };
        if !exiting && self.journal.checked.is_some_and(|t| t.elapsed() < Duration::from_secs(interval)) {
            return false;
        }
        self.journal.checked = Some(Instant::now());
        let session = match self.session() {
            Ok(s) => s,
            Err(e) => {
                self.session_error(e);
                return false;
            }
        };
        let settings = self.settings();
        let write_settings = self.journal.settings != Some(settings);
        let purge = self.journal.purge_recent;
        let write_session = purge || self.journal.last.as_ref() != Some(&session);
        if !write_session && !write_settings {
            self.journal.failed = false;
            return true;
        }
        self.journal.writing = true;
        self.journal.purge_recent = false;
        let started = background::spawn(move || {
            let mut recorded = !write_session;
            let mut configured = !write_settings;
            let result = (|| {
                let mut s = store.lock().map_err(|_| io::Error::other("工作階段寫入中斷"))?;
                let tabs = if write_session { s.write_session(&session) } else { Ok(()) };
                let tabs = tabs.and_then(|_| if purge { s.forget_old_recent() } else { Ok(()) });
                recorded = tabs.is_ok();
                let prefs = if write_settings { s.write_settings(&settings) } else { Ok(()) };
                configured = prefs.is_ok();
                tabs.and(prefs)
            })();
            post(move |a| {
                if !a.journal.store.as_ref().is_some_and(|active| Arc::ptr_eq(active, &store)) {
                    return;
                }
                a.journal.writing = false;
                if recorded {
                    a.journal.last = Some(session);
                } else {
                    a.journal.purge_recent |= purge;
                }
                if configured {
                    a.journal.settings = Some(settings);
                }
                match result {
                    Ok(()) => a.journal.failed = false,
                    Err(e) => a.session_error(e),
                }
            });
        });
        if let Err(e) = started {
            self.journal.writing = false;
            self.journal.purge_recent |= purge;
            self.session_error(e);
        }
        false
    }

    pub fn allow_failed_exit(&mut self) {
        self.journal.allow_failed_exit = self.quit && self.journal.failed;
    }

    fn session_error(&mut self, e: io::Error) {
        let why = format!("無法更新工作階段或設定。請檢查可用空間與寫入權限（{e}）");
        if self.quit {
            self.ask(self.id(), Ask::SessionError(why.clone()));
        }
        self.journal.checked = Some(Instant::now());
        self.journal.failed = true;
        self.kept = Some(why);
    }

    #[cfg(feature = "bench")]
    pub fn end_session_measurement(&mut self) {
        self.journal = Journal::default();
    }
}
