//! Each main window serialises checkpoints through a single writer. The UI
//! copies paths and positions, without opening the files they name.
use crate::app::{App, Ask};
use crate::background;
use crate::files::store::{Loaded, Store};
use crate::files::Stamp;
use crate::memory::Parked;
use crate::tab::{Act, State, Tab};
use crate::watch;
use crate::window::post;
use fastedit_core::filelist::path_key;
use fastedit_core::session::{clamp_x, fits, Entry, FileState, Session};
use fastedit_core::settings::Settings;
use fastedit_core::timing::Retry;
use fastedit_core::{Document, Enc, Snapshot, Source};
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

mod checkpoint;
mod draft;
mod manual;
mod restore;
pub(crate) use checkpoint::Receipt;
pub(crate) use manual::{Import, Room};
pub(crate) use restore::position;
#[cfg(test)]
mod crash;
#[cfg(test)]
pub(crate) mod tests;

impl From<Stamp> for FileState {
    fn from(s: Stamp) -> Self {
        Self { len: s.len, modified: s.modified, id: s.id, identity: s.identity, encrypted: s.encrypted }
    }
}
impl From<FileState> for Stamp {
    fn from(s: FileState) -> Self {
        Self { len: s.len, modified: s.modified, id: s.id, identity: s.identity, encrypted: s.encrypted }
    }
}

/// A draft without an original may require EFS, but no file identity,
/// length or modification time can be carried over to a future Save As.
pub(crate) fn detached_stamp(stamp: Option<Stamp>) -> Option<Stamp> {
    stamp.filter(|s| s.encrypted).map(|_| FileState { encrypted: true, ..Default::default() }.into())
}

/// Keep both consequences together at the start of the single-line warning.
pub(crate) const DELAYED_CLEAR: &str = "備份仍保留，清除最近檔案會延後。";

#[derive(Default)]
pub struct Journal {
    /// None in a separate window, during startup and outside a normal run.
    store: Option<Arc<Mutex<Store>>>,
    /// With unreadable preferences we still hold the lease to read old
    /// drafts. No checkpoint or settings writer is given this handle.
    recovery: Option<Arc<Mutex<Store>>>,
    /// History stays disabled even if no readable draft warrants a lease.
    settings_unavailable: bool,
    loading: Option<u64>,
    initial: Vec<PathBuf>,
    /// Files of the command line that were opened before the session was read.
    early: Vec<PathBuf>,
    /// Ends the wait for the session, which is then done without.
    give_up: Arc<AtomicBool>,
    before_load: Settings,
    recent_changed: bool,
    purge_recent: bool,
    pub(crate) allow_failed_exit: bool,
    writing: bool,
    manual: manual::Transfer,
    /// Last durable state. Only a successful write advances it.
    last: Option<Session>,
    settings: Option<Settings>,
    /// A rename may have reached disk without its acknowledgement. Retain
    /// the previous entries for fallback, but never skip the next write.
    rewrite_session: bool,
    rewrite_settings: bool,
    checked: Option<Instant>,
    failed: bool,
    /// Another process still has the session. Nothing of it is touched meanwhile.
    waiting: bool,
    /// This run could not get the session: nothing typed is backed up.
    unprotected: bool,
    /// The session and the preferences are held back separately: a broken
    /// preferences file must not slow down the backups.
    retry: Retry,
    prefs_retry: Retry,
    /// Tabs already said to be missing from the record.
    unrecorded: HashSet<(u64, &'static str)>,
    /// Windows is waiting to sign out for a write to end.
    ending: Option<checkpoint::Ending>,
    backup_off: bool,
    purge_backups: bool,
    pub(crate) tried_exit: bool,
    schedule: checkpoint::Schedule,
}

impl Journal {
    pub(crate) fn starting(&self) -> bool {
        self.loading.is_some()
    }

    pub(crate) fn stop_waiting(&self) {
        self.give_up.store(true, Ordering::Relaxed);
    }

    /// Stays on the status line whatever else is said.
    pub(crate) fn notice(&self) -> Option<&'static str> {
        if self.waiting {
            Some("正在等候工作階段")
        } else {
            self.unprotected.then_some("⚠ 這次執行沒有備份")
        }
    }
}

/// Another process may hold the session for a moment, as a move notice
/// that found no window does.
const LOCK_WAIT: Duration = Duration::from_secs(15);
const LOCK_RETRY: Duration = Duration::from_millis(50);

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_LOCK_WAIT: std::cell::Cell<Duration> = const { std::cell::Cell::new(LOCK_WAIT) };
}

/// Nothing of the person's in how this tab shows its file: position, encoding
/// and mark are as opening left them, so `saved` may take its place. A changed
/// file stays, as the saved entry could not be restored from it.
fn as_opened(t: &Tab, saved: &Entry) -> bool {
    let (b, v) = (&t.buf, &t.view);
    v.caret == b.start
        && v.anchor == b.start
        && v.top <= b.start
        && v.queue.is_empty()
        // Every other reading of the bytes, so also one in a chosen encoding,
        // replaces the document after the first.
        && b.token <= 1
        && t.mark == Default::default()
        && !b.temporary_file()
        && !b.local_only
        && !b.destination.local_only
        && b.destination.at.is_none()
        && b.stamp.zip(saved.stamp).is_none_or(|(now, then)| now == then.into())
}

fn has_unreadable_draft(session: &Session) -> bool {
    session.tabs.iter().any(|t| t.backup.is_some() && t.enc.is_none())
}

fn spelling(path: &Path) -> io::Result<String> {
    path.to_str().map(String::from).ok_or_else(|| io::Error::other("檔名無法無損轉成文字，未更新工作階段"))
}

impl Tab {
    /// A tab reserves the longest of its current and pending names.
    fn path_bytes(&self) -> usize {
        self.buf.held_paths().map(|p| p.to_string_lossy().len()).max().unwrap_or(0)
    }

    pub(crate) fn session_entry(&self) -> io::Result<Option<Entry>> {
        let b = &self.buf;
        if b.temporary_file() {
            return Ok(None);
        }
        let Some(path) = self.file() else { return Ok(None) };
        let enc = match b.parked {
            Some(Parked::Session(enc)) => enc,
            Some(Parked::Verified(_) | Parked::Draft(_)) => Some(b.doc.snapshot().enc),
            Some(Parked::First(_)) => None,
            None if b.path.is_none() || b.guessing || b.state == State::Incomplete => None,
            // Without a draft the bytes on disk may predate a conversion.
            None if b.doc.dirty() => b.doc.saved_snapshot().map(|s| s.enc),
            None => Some(b.doc.snapshot().enc),
        };
        // Without a durable draft these positions refer to the original file.
        // A separate pending open must not acquire the draft's EFS
        // requirement, identity or proof of the previously saved bytes.
        let stamp = b.path.as_ref().and(b.stamp);
        let limit = stamp.map_or(0, |s| s.len);
        Ok(Some(Entry {
            path: Some(spelling(path)?),
            stamp: stamp.map(Into::into),
            enc,
            top: self.view.top.min(limit),
            caret: self.view.caret.min(limit),
            anchor: self.view.anchor.min(limit),
            x: clamp_x(self.view.x),
            crlf: b.crlf,
            mark: self.mark,
            untitled: b.untitled,
            backup: None,
            previous_backup: None,
            encrypt_next: false,
            digest: b.path.as_ref().and(b.digest),
            confirm_original: b.path.is_some() && b.confirm_original,
            local_only: b.local_only_for(path),
        }))
    }

    /// A tab label and saved position only. Even its file attributes wait
    /// until the tab is selected.
    pub(crate) fn dormant(e: &Entry) -> Self {
        let mut t = Self::new();
        let enc = e.enc.unwrap_or(Enc::Utf8);
        if enc != Enc::Utf8 {
            t.buf.source = Source::from_bytes(Vec::new(), enc);
            t.buf.doc = Document::new(Snapshot::from_source(t.buf.source.clone(), enc));
        }
        t.mark = e.mark;
        t.buf.path = e.path.as_ref().map(PathBuf::from);
        t.buf.stamp = e.stamp.map(Into::into);
        if e.encrypt_next {
            t.buf.protection.require();
        }
        t.buf.digest = e.digest;
        t.buf.confirm_original = e.confirm_original;
        t.buf.local_only = e.local_only;
        t.buf.state = State::Loading;
        t.buf.parked = Some(if let Some(id) = e.backup {
            // Never treat this placeholder as an empty saved document.
            t.buf.doc.unsaved();
            Parked::Draft(id)
        } else {
            Parked::Session(e.enc)
        });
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
        if self.journal.loading.is_some() || self.journal.store.is_some() || self.journal.recovery.is_some() {
            return;
        }
        let token = self.id();
        self.journal.before_load = self.settings();
        self.journal.loading = Some(token);
        self.journal.give_up = Default::default();
        let give_up = self.journal.give_up.clone();
        #[cfg(not(test))]
        let wait = LOCK_WAIT;
        #[cfg(test)]
        let wait = TEST_LOCK_WAIT.get();
        let started = background::spawn(move || {
            let until = Instant::now() + wait;
            let mut refused = 0;
            let leased = loop {
                match base.clone().map_or_else(Store::acquire, Store::at) {
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < until && !give_up.load(Ordering::Relaxed) => {
                        refused += 1;
                        if refused == 1 {
                            post(move |a| a.journal.waiting = a.journal.loading == Some(token));
                        } else if refused == 2 {
                            // Held for more than a moment: the files asked for
                            // need not wait for it.
                            post(move |a| {
                                if a.journal.loading == Some(token) {
                                    a.open_early();
                                }
                            });
                        }
                        std::thread::sleep(LOCK_RETRY);
                    }
                    other => break other,
                }
            };
            let r = leased.map(|mut store| {
                let mut contents = store.load();
                if contents.warning.is_empty() && !has_unreadable_draft(&contents.session) && !cfg!(feature = "bench") {
                    // An open base can only be retired after the last
                    // editor using it has closed. Retry on the next start.
                    if let Err(e) = store.clean_backups() {
                        contents.warning = format!("已保留舊備份，暫停清理（{e}）");
                    }
                }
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
        self.journal.waiting = false;
        let pristine = self.pristine();
        self.install_session(result);
        self.journal.unprotected = !cfg!(feature = "bench") && self.journal.store.is_none();
        let files = std::mem::take(&mut self.journal.initial);
        self.open_launch_files(files, pristine);
        if self.tab().buf.parked.is_some() && self.tab().buf.wanted().is_none() {
            self.shown();
        }
        self.advance();
        // The isolated race test must not poll the lock or enable a
        // paused protocol action to observe acquisition. No user data.
        #[cfg(all(feature = "test-hooks", not(test)))]
        if self.journal.store.is_some()
            && std::env::var_os("FASTEDIT_TEST_APPDATA").is_some()
            && std::env::var("FASTEDIT_TEST_LEASE").as_deref() == Ok("1")
        {
            use std::io::Write;
            let _ = io::stderr().write_all(b"LEASED");
        }
    }

    fn open_early(&mut self) {
        let files = std::mem::take(&mut self.journal.initial);
        self.journal.early = files.iter().map(|p| std::path::absolute(p).unwrap_or_else(|_| p.clone())).collect();
        let pristine = self.pristine();
        self.open_launch_files(files, pristine);
    }

    fn open_launch_files(&mut self, files: Vec<PathBuf>, pristine: bool) {
        if !pristine && files.len() <= fastedit_core::tabs::ASK_ABOVE {
            // A late command line must not end composition or steal the
            // cursor from someone who has already started typing.
            let mut room = self.room();
            for p in files {
                let path = std::path::absolute(&p).unwrap_or(p);
                if let Some(tab) = self.holder_path(&path) {
                    self.check_spelling(tab, &path, false);
                } else {
                    if !room.take(true, &path) {
                        self.refuse_full();
                        break;
                    }
                    let id = self.add_tab();
                    self.load(id, path, false, crate::opening::Load::Asked { made: true });
                }
            }
        } else {
            self.open_files(files);
        }
    }

    fn install_session(&mut self, result: io::Result<(Store, Loaded)>) {
        let (store, loaded) = match result {
            Ok(pair) => pair,
            Err(e) => {
                self.kept = Some(if e.kind() == io::ErrorKind::WouldBlock {
                    "這是獨立視窗，不讀寫工作階段或備份".into()
                } else {
                    crate::diagnostics::failure(crate::diagnostics::Stage::Session, e.raw_os_error());
                    format!("無法讀取工作階段，本視窗不寫入設定或備份（{e}）")
                });
                return;
            }
        };
        let Loaded { session, mut settings, settings_unavailable, warning, notice } = loaded;
        if !warning.is_empty() {
            crate::diagnostics::failure(crate::diagnostics::Stage::Session, None);
        }
        let unreadable_draft = has_unreadable_draft(&session);
        let mut said = [warning, notice].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
        if unreadable_draft {
            crate::diagnostics::failure(crate::diagnostics::Stage::Restore, None);
            said.insert_str(0, "工作階段含有無法還原的備份，已保留原檔並停止更新。");
        } else if !settings_unavailable && !settings.backup && session.tabs.iter().any(|t| t.backup.is_some()) {
            // A settings rename may have landed without its reply. No
            // durable flag tells us whether a clear was also requested.
            said.insert_str(0, "已停用備份，仍保留上次的草稿。新修改請自行存檔。若先前清除最近檔案未完成，請再次清除。");
        }
        if !said.is_empty() {
            self.kept = Some(said);
        }
        self.journal.settings_unavailable = settings_unavailable;
        if settings_unavailable {
            settings.recent = false;
            settings.backup = false;
            self.recent_shown.clear();
            self.recent_files.set_on(false);
            self.journal.backup_off = true;
            if !unreadable_draft {
                self.journal.recovery = Some(Arc::new(Mutex::new(store)));
            }
        } else if !unreadable_draft {
            if !store.needs_settings() {
                self.journal.settings = Some(settings);
            }
            if !cfg!(feature = "bench") || cfg!(test) {
                self.journal.store = Some(Arc::new(Mutex::new(store)));
            }
        }
        if unreadable_draft {
            // Do not overwrite a session containing drafts we could not read.
            return;
        }
        self.journal.backup_off = !settings.backup;
        self.apply_session(&session, settings);
        self.journal.last = Some(session);
    }

    pub fn clear_recent(&mut self) {
        self.recent_files.clear();
        // Results delivered after a clear belong to the older list.
        for t in &mut self.tabs {
            if t.buf.wanted().is_some() {
                t.buf.omit_open = Some(t.buf.opening);
            }
        }
        if self.journal.settings_unavailable {
            self.kept = Some("設定無法讀取，未清除磁碟上的最近檔案紀錄，也未寫入新備份。".into());
            return;
        }
        self.journal.purge_recent = true;
        self.journal.checked = None;
        self.journal.retry.asked();
    }

    pub fn toggle_recent(&mut self) {
        if self.journal.settings_unavailable {
            self.kept = Some("設定無法讀取，請修復設定後重新啟動，才能變更最近檔案紀錄。".into());
            return;
        }
        self.recent_shown.clear();
        self.journal.recent_changed = true;
        self.recent_files.set_on(!self.recent_files.on);
        if !self.recent_files.on {
            self.clear_recent();
        }
    }

    pub(crate) fn pristine(&self) -> bool {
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
        if !self.recent_files.on && !s.recent.is_empty() && self.journal.recovery.is_none() {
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
        self.merge_tabs(s);
    }

    /// Loaded, still opening or about to be saved. A late restore cannot
    /// claim any of these names, even before the first write completes.
    fn claimed_paths(&self) -> HashSet<String> {
        self.tabs.iter()
            .flat_map(|t| t.buf.held_paths())
            .filter_map(|p| p.to_str().map(path_key))
            .collect()
    }

    /// Only the precise name asked for can give way to a session's draft.
    /// A spelling collision alone must never replace a different tab.
    fn untouched(&self, path: &str) -> Option<usize> {
        self.tabs.iter().position(|t| t.buf.held_paths().any(|p| p.to_str() == Some(path)) && self.holds_nothing(t))
    }

    fn holds_nothing(&self, t: &Tab) -> bool {
        let b = &t.buf;
        !b.doc.dirty()
            && !b.doc.has_history()
            && t.can_start(Act::Discard)
            && b.fixed.is_none()
            && !self.being_asked(t.id)
    }

    /// Takes away a tab that holds nothing of the person's, without a trace on the shelf.
    fn discard_untouched(&mut self, id: u64) {
        let Some(n) = self.at(id) else { return };
        let t = self.tabs.remove(n);
        watch::unwatch(t.id);
        self.recent.remove(t.id);
        t.view.find_cancel.store(true, Ordering::Relaxed);
        t.buf.close();
    }

    /// Files asked for while the session was being read can be more than the record
    /// holds beside it, and then nothing of it could be written. Those not touched are
    /// not opened after all, as if they had been asked for after the session was read.
    /// `asked`: the tabs that were there before the session's.
    fn make_room(&mut self, asked: &[u64]) {
        let (mut tabs, mut bytes) = self.room().used();
        if fits(tabs, bytes) {
            return;
        }
        let current = self.id();
        // The latest first, and the one on screen last.
        let mut spare: Vec<u64> = asked.iter().rev().copied()
            .filter(|&id| self.at(id).is_some_and(|n| {
                let t = &self.tabs[n];
                t.buf.held_paths().next().is_some() && !t.buf.read_only && self.holds_nothing(t)
            }))
            .collect();
        spare.sort_by_key(|&id| id == current);
        let mut turned_away = false;
        for id in spare {
            if self.tabs.len() == 1 || fits(tabs, bytes) {
                break;
            }
            let Some(n) = self.at(id) else { continue };
            tabs -= 1;
            bytes -= self.tabs[n].path_bytes();
            self.discard_untouched(id);
            turned_away = true;
        }
        if turned_away {
            // `discard_untouched` shifts the positions; go back to the same tab, if it is left.
            self.active = self.at(current).unwrap_or(0);
            self.recent.used(self.id());
            self.refuse_full();
        }
    }

    fn merge_tabs(&mut self, s: &Session) {
        if s.tabs.is_empty() {
            return;
        }
        // A command line file, an IME composition, or text typed while waiting
        // keeps both its tab and the focus. Do not revive duplicate paths.
        let pristine = self.pristine();
        let current = self.id();
        let mut known = self.claimed_paths();
        let mut untitled: HashSet<_> = self
            .tabs
            .iter()
            .filter(|t| !pristine && t.buf.path.is_none() && t.buf.fixed.is_none())
            .map(|t| t.buf.untitled)
            .collect();
        let mut free = 1..=u32::MAX;
        let mut added = Vec::with_capacity(s.tabs.len());
        let mut front = None;
        let early: HashSet<_> = std::mem::take(&mut self.journal.early).into_iter().collect();
        // Tabs that only show a file of the command line, and give way to
        // what the session has for it.
        let mut replaced = Vec::new();
        let (mut marked, mut successor) = (false, None);
        for (i, e) in s.tabs.iter().enumerate() {
            let mut duplicate = e.path.as_ref().is_some_and(|p| !known.insert(path_key(p)));
            let untouched = e.path.as_deref().filter(|p| duplicate && early.contains(Path::new(p)));
            let mut in_front = false;
            let mut early_mark = None;
            let mut read_only = false;
            if let Some(n) = untouched.and_then(|path| self.untouched(path)) {
                let id = self.tabs[n].id;
                if (e.backup.is_some() || as_opened(&self.tabs[n], e)) && !replaced.contains(&id) {
                    // The session's entry takes this place, as it would have at startup.
                    replaced.push(id);
                    in_front = id == current;
                    read_only = self.tabs[n].buf.read_only;
                    if self.tabs[n].mark != Default::default() {
                        early_mark = Some(self.tabs[n].mark);
                    }
                    duplicate = false;
                } else if self.tabs[n].mark == Default::default() {
                    self.tabs[n].mark = e.mark;
                    marked = true;
                }
            }
            if duplicate && e.backup.is_none() {
                continue;
            }
            let mut tab = Tab::dormant(e);
            tab.buf.read_only = read_only;
            if let Some(mark) = early_mark {
                tab.mark = mark;
            }
            if duplicate || tab.buf.path.is_none() {
                // Preserve the older draft separately. A newly opened
                // document has first claim on the name, never its edits.
                tab.buf.path = None;
                tab.buf.stamp = detached_stamp(tab.buf.stamp);
                tab.buf.digest = None;
                tab.buf.confirm_original = false;
                tab.buf.local_only = false;
            }
            if tab.buf.path.is_none() && !untitled.insert(tab.buf.untitled) {
                // A session is bounded to far fewer than u32::MAX tabs.
                tab.buf.untitled = free.find(|n| untitled.insert(*n)).unwrap_or(1);
            }
            if i == s.active {
                front = Some(tab.id);
            }
            if in_front {
                successor = Some(tab.id);
            }
            added.push(tab);
        }
        if added.is_empty() && !marked {
            return;
        }
        for id in replaced {
            self.discard_untouched(id);
        }
        let asked: Vec<u64> = if pristine { vec![] } else { self.tabs.iter().map(|t| t.id).collect() };
        if pristine {
            self.recent.remove(current);
            self.tabs.clear();
        }
        for t in &added {
            self.recent.add(t.id);
        }
        self.tabs.extend(added);
        self.tabs.sort_by_key(|t| !t.mark.pinned);
        let keep = successor.unwrap_or(current);
        self.active = self.at(if pristine { front.unwrap_or(self.tabs[0].id) } else { keep }).unwrap_or(0);
        if pristine || successor.is_some() {
            self.recent.used(self.id());
        }
        self.make_room(&asked);
    }

    fn settings(&self) -> Settings {
        Settings {
            recent: self.recent_files.on,
            single_row: self.strip.single,
            backup: !self.journal.backup_off,
            font_size: self.gfx.font_size as u32,
        }
    }

    pub fn allow_failed_exit(&mut self) {
        self.journal.allow_failed_exit = self.quit && self.journal.failed;
    }

    /// Only the preferences: what is backed up stays as it was. `held` is backup
    /// being switched off, which has to wait for them.
    fn settings_error(&mut self, e: io::Error, held: bool) {
        crate::diagnostics::failure(crate::diagnostics::Stage::Session, e.raw_os_error());
        let why = if held {
            format!("{DELAYED_CLEAR}停用備份尚未完成。因無法確認設定是否已儲存，暫不清除磁碟上的紀錄。請在下次啟動時確認備份設定（{e}）")
        } else {
            format!("無法儲存設定，未儲存內容的備份不受影響（{e}）")
        };
        self.journal.prefs_retry.failed(Instant::now());
        if self.quit {
            self.journal.failed = true;
            self.ask(self.id(), Ask::SessionError(why.clone()));
        }
        self.kept = Some(why);
    }

    fn session_error(&mut self, e: io::Error) {
        self.record_error(e, false);
    }

    fn record_error(&mut self, e: io::Error, recorded: bool) {
        crate::diagnostics::failure(crate::diagnostics::Stage::Session, e.raw_os_error());
        let why = if !recorded && e.kind() == io::ErrorKind::Interrupted {
            "工作階段更新已中斷，保留上次的紀錄，將重新核對".to_owned()
        } else if recorded {
            format!("已寫入工作階段，清理舊紀錄未完成，將重試（{e}）")
        } else {
            format!("無法更新工作階段或設定。請檢查可用空間與寫入權限（{e}）")
        };
        if self.quit {
            self.ask(self.id(), Ask::SessionError(why.clone()));
        }
        self.journal.checked = Some(Instant::now());
        self.journal.failed = true;
        self.journal.retry.failed(Instant::now());
        for t in &mut self.tabs {
            if !recorded && t.buf.needs_backup() && !t.buf.dormant_draft() {
                t.buf.backup_warning = Some(why.clone());
            }
        }
        self.kept = Some(why);
    }

    #[cfg(feature = "bench")]
    pub fn end_session_measurement(&mut self) {
        self.journal = Journal::default();
    }
}
