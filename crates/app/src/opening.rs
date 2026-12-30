//! Opening files into tabs: which tab a file goes to, and that no file is open twice.
//! The disk is only touched on other threads.
use crate::app::{deliver, deliver_sources, repaint_later, App, Ask};
use crate::background;
use crate::files::{self, Opened, Probe, Scan};
use crate::instance::Destination;
use crate::session::Room;
use crate::shelving::Back;
use crate::tab::{State, Tab, Version};
use crate::text::plain;
use crate::view::UI;
use crate::watch;
use fastedit_core::tabs::ASK_ABOVE;
use fastedit_core::{Document, Enc, Snapshot, Source, SMALL_FILE};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

const OPENING: &str = "正在開啟…";

/// Remove just the transient first notice. Other work may have appended a
/// warning (or replaced the whole message) while a handle was being opened.
fn finish_opening(message: &mut String) {
    if message == OPENING {
        message.clear();
    } else if message.strip_prefix(OPENING).is_some_and(|rest| rest.starts_with('；')) {
        message.drain(..OPENING.len() + '；'.len_utf8());
    }
}

impl crate::tab::Buffer {
    pub(crate) fn open_notice(&mut self, notice: &str) {
        append_notice(&mut self.message, notice);
        append_notice(&mut self.resume_notice, notice);
    }
}

pub(crate) fn append_notice(message: &mut String, notice: &str) {
    if notice.is_empty() || message.contains(notice) {
        return;
    }
    if !message.is_empty() {
        message.push('；');
    }
    message.push_str(notice);
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Load {
    /// Into this very tab, as reloading does.
    Here,
    /// The person asked for the file; `made` says the tab was added for it.
    Asked { made: bool },
    /// Into the tab made to bring a closed one back.
    Back(Back),
}

impl Load {
    /// Whether the tab is there only for this file.
    fn made(self) -> bool {
        matches!(self, Load::Asked { made: true } | Load::Back(_))
    }
}

/// A file that has been opened and waits for its tab.
struct Arrival {
    o: Opened,
    /// As it was asked for.
    path: PathBuf,
    at: (u64, u64),
    how: Load,
    /// Tabs already compared with it, by the path each had then, and what came of it.
    checked: Vec<(u64, Probe, Option<bool>)>,
    /// Those being compared now.
    asked: Vec<(u64, Probe)>,
}

enum Reload {
    None,
    At { top: u64, caret: u64 },
    Unreadable,
}

#[cfg(test)]
thread_local! {
    static RELEASED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

fn discard(o: Opened) {
    #[cfg(test)]
    RELEASED.set(RELEASED.get() + 1);
    background::release_file((!o.source.in_memory()).then_some(o.path.as_path()), o.source);
}

impl App {
    /// What was asked for from outside: the dialog, a drop, the command line.
    pub fn open_files(&mut self, paths: Vec<PathBuf>) {
        if paths.len() > ASK_ABOVE {
            let tab = self.id();
            self.ask(tab, Ask::ManyFiles(paths));
        } else {
            self.open_now(paths);
        }
    }

    pub fn open_now(&mut self, paths: Vec<PathBuf>) {
        // Only valid for this synchronous batch. Normalize each name once,
        // including pending saves. The first tab in display order wins.
        let mut batch = (paths.len() > 1).then(|| {
            let mut held = HashMap::new();
            for (key, tab) in self.held_names() {
                held.entry(key).or_insert(tab);
            }
            held
        });
        let mut room = self.room();
        for path in paths {
            self.request_file(path, Destination::default(), batch.as_mut(), &mut room);
        }
    }

    fn held_names(&self) -> impl Iterator<Item = (OsString, u64)> + '_ {
        self.tabs.iter().flat_map(|t| t.buf.held_paths().map(move |p| (files::name_key(p), t.id)))
    }

    /// The tab that has, awaits or is writing this path. Only the text is compared.
    pub fn holder_path(&self, name: &Path) -> Option<u64> {
        self.holder_by_key(&files::name_key(name))
    }

    #[cfg(test)]
    pub fn holder(&self, name: &str) -> Option<u64> {
        self.holder_path(Path::new(name))
    }

    fn holder_by_key(&self, key: &OsStr) -> Option<u64> {
        self.held_names().find_map(|(other, id)| (key == other).then_some(id))
    }

    /// Goes to the tab that has the file, or opens it in a new one. An empty, unnamed tab
    /// on screen is used as it is.
    pub fn open_file(&mut self, path: PathBuf) {
        self.open_requested(path, Destination::default());
    }

    pub(crate) fn open_requested(&mut self, path: PathBuf, destination: Destination) {
        let mut room = self.room();
        self.request_file(path, destination, None, &mut room);
    }

    fn request_file(&mut self, path: PathBuf, destination: Destination, batch: Option<&mut HashMap<OsString, u64>>, room: &mut Room) {
        // Text only; the disk is not asked.
        let path = std::path::absolute(&path).unwrap_or(path);
        let key = files::name_key(&path);
        let found = match &batch {
            Some(held) => held.get(&key).copied(),
            None => self.holder_by_key(&key),
        };
        if let Some(tab) = found {
            self.check_spelling(tab, &path, destination.local_only);
            // Selecting a dormant tab can initiate a read. Do not use a
            // less restricted session entry to service a local-only request.
            if let Some(i) = self.at(tab).filter(|&i| destination.local_only && self.needs_local_check(i)) {
                return self.check_before_selecting(i, destination);
            }
            self.activate(tab);
            if let Some(i) = self.at(tab) {
                // A second open never turns an existing document into a
                // temporary one, or revokes its backups.
                self.request_position(i, destination.at);
            }
            return;
        }
        let made = !self.tab().is_unused();
        if !room.take(made || self.pristine(), &path) {
            return self.refuse_full();
        }
        let tab = if made { self.add_tab() } else { self.id() };
        self.activate(tab);
        self.tab_mut().buf.destination = destination;
        self.load(tab, path, false, Load::Asked { made });
        // Resource exhaustion can synchronously remove the new tab. Never
        // let such a request hide a later retry in the same batch.
        if let Some(held) = batch.filter(|_| self.id() == tab && self.tab().buf.wanted().is_some()) {
            held.insert(key, tab);
        }
    }

    /// Tabs are told apart by spelling without regard to case. A folder set to
    /// regard it can hold two files of one such name: say so, rather than show
    /// the other one in silence. Only one of them can be open.
    pub(crate) fn check_spelling(&mut self, tab: u64, path: &Path, local_only: bool) {
        let Some(i) = self.at(tab) else { return };
        let b = &self.tabs[i].buf;
        let key = files::name_key(path);
        let Some(held) = b.held_paths().find(|p| files::name_key(p) == key) else { return };
        if held.as_os_str() == path.as_os_str() {
            return;
        }
        let held = Probe::new(held, b.parked.is_some() || b.local_only_for(held));
        self.tell_if_another(tab, held, path.to_owned(), local_only);
    }

    fn tell_if_another(&mut self, tab: u64, held: Probe, path: PathBuf, local_only: bool) {
        let started = background::open_job(&path.clone(), tab, move || {
            if Probe::new(&path, local_only).certainly_another(&held) {
                deliver(tab, Version::Any, move |a, _| {
                    let why = "無法同時開啟只有大小寫不同的檔案；請先關閉已開啟的那一個";
                    a.open_failed(plain(&path.to_string_lossy()), why.into(), None);
                });
            }
        });
        if let Err(e) = started {
            crate::diagnostics::failure(crate::diagnostics::Stage::Open, e.raw_os_error());
        }
    }

    fn needs_local_check(&self, i: usize) -> bool {
        let b = &self.tabs[i].buf;
        b.parked.is_some() && !b.local_only && b.wanted().is_none() && !b.restoring()
    }

    /// Check the original spelling before switching to a dormant document.
    /// A rejected request leaves the user's own path and permissions alone.
    fn check_before_selecting(&mut self, i: usize, destination: Destination) {
        let front = (self.id(), self.tab().facts());
        let t = &mut self.tabs[i];
        let Some(path) = t.buf.path.clone() else { return };
        let (tab, of) = (t.id, Version::Content(t.buf.token));
        t.buf.location_ticket += 1;
        t.buf.location_pending = None;
        let ticket = t.buf.location_ticket;
        let started = background::open_job(&path.clone(), tab, move || {
            let checked = files::Stamp::probe(&path, true);
            deliver(tab, of, move |a, i| {
                let b = &a.tabs[i].buf;
                if b.location_ticket != ticket || b.path.as_ref() != Some(&path) || !a.needs_local_check(i) {
                    return;
                }
                if let Err(e) = checked {
                    return a.open_failed(plain(&path.to_string_lossy()), "無法確認本機位置，請直接切換到原頁籤".into(), e.raw_os_error());
                }
                if (a.id(), a.tab().facts()) == front && !a.requests_busy() {
                    // The actual open repeats the check on every component.
                    a.tabs[i].buf.local_only = true;
                    a.activate(tab);
                    a.request_position(i, destination.at);
                }
            });
        });
        if let Err(e) = started {
            self.open_failed(self.tabs[i].name(), e.to_string(), e.raw_os_error());
        }
    }

    /// Shows a text that comes with the program in a read-only tab, the one that already
    /// has it if there is one. Nothing is read from disk.
    pub fn show_builtin(&mut self, name: &'static str, text: &str) {
        if let Some(tab) = self.tabs.iter().find(|t| t.buf.fixed == Some(name)).map(|t| t.id) {
            return self.activate(tab);
        }
        let tab = if self.tab().is_unused() { self.id() } else { self.add_tab() };
        self.activate(tab);
        let Some(i) = self.at(tab) else { return };
        let source = Source::from_bytes(text.as_bytes().to_vec(), Enc::Utf8);
        let t = &mut self.tabs[i];
        t.reset(Document::new(Snapshot::from_source(source.clone(), Enc::Utf8)), source);
        (t.buf.fixed, t.buf.locked, t.buf.crlf) = (Some(name), true, false);
    }

    /// Puts the file in this tab. `keep` restores the caret, for reloading.
    pub fn open(&mut self, tab: u64, path: PathBuf, keep: bool) {
        self.load(tab, path, keep, Load::Here);
    }

    pub(crate) fn load(&mut self, tab: u64, path: PathBuf, keep: bool, how: Load) {
        let Some(i) = self.at(tab) else { return };
        let buf = &mut self.tabs[i].buf;
        let seen = buf.doc.revision();
        buf.pending_back = if let Load::Back(back) = how { Some(back) } else { None };
        buf.opening += 1;
        let of = Version::Opening(buf.opening);
        buf.set_opening(path.clone(), how == Load::Here);
        buf.message = OPENING.into();
        let (cancel, asked) = (buf.cancel.clone(), path.clone());
        let local_only = match how {
            Load::Here => buf.local_only,
            Load::Back(back) => back.local_only,
            Load::Asked { .. } => buf.destination.local_only,
        };
        // A checkpoint or closing this tab can precede the first reply.
        // Keep the pending path's policy even when reopening a closed tab.
        buf.destination.local_only = local_only;
        let queued = background::open_job(&asked, tab, move || {
            // Closed while it was waiting its turn.
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let r = files::open_scoped(&path, repaint_later(), local_only).map_err(|e| {
                if matches!(how, Load::Back(_)) { watch::check_absence(&path, local_only, e) } else { e }
            });
            let how = match (how, &r) {
                (Load::Back(back), Ok(o)) => Load::Back(back.aligned(o)),
                _ => how,
            };
            let sources = background::Sources::one(r.as_ref().ok().map(|o| &o.source));
            deliver_sources(tab, of, sources, move |a, i| {
                // F5 may still be opening the handle when the user navigates.
                let v = &a.tabs[i].view;
                let at = if keep { (v.top, v.caret) } else { (0, 0) };
                let r = background::accept_file(r, |o| Some(&o.source));
                a.open_ended(i, r, path, seen, at, how);
            });
        });
        match queued {
            Err(e) => self.open_ended(i, Err(e), asked, seen, (0, 0), how),
            Ok(()) if tab == self.id() => background::first(tab),
            Ok(()) => {}
        }
    }

    pub(crate) fn open_ended(&mut self, i: usize, r: io::Result<Opened>, path: PathBuf, seen: u64, at: (u64, u64), how: Load) {
        self.tabs[i].buf.end_opening();
        let tab = self.tabs[i].id;
        let o = match r {
            Ok(o) => o,
            Err(e) => {
                self.tabs[i].buf.destination = Destination::default();
                self.tabs[i].buf.pending_back = None;
                if let Load::Back(back) = how {
                    self.not_brought_back(i, &path, back, &e);
                }
                let shown = self.active == i;
                // A background result never takes the screen from someone who is composing.
                let composing = self.tab().view.comp.is_some();
                let unused = how.made() && self.tabs[i].is_unused();
                if self.tabs[i].buf.parked.is_some() {
                    self.tabs[i].buf.message = "檔案無法重讀，請按 F5 再試一次".into();
                    self.rescue_typing(i);
                } else {
                    finish_opening(&mut self.tabs[i].buf.message);
                }
                if unused && !(shown && composing) {
                    let back = if shown { self.recent.previous(tab).unwrap_or(tab) } else { self.id() };
                    self.remove_tabs(&[tab], back);
                }
                #[cfg(feature = "bench")]
                if matches!(how, Load::Asked { .. }) && crate::boot::open_failed(&path) && !self.unsaved() {
                    self.quit = true;
                    return;
                }
                self.open_failed(plain(&path.to_string_lossy()), e.to_string(), watch::error_code(&e));
                return;
            }
        };
        if how == Load::Here {
            let Tab { buf, view, .. } = &mut self.tabs[i];
            let appended = buf.message.strip_prefix(OPENING).and_then(|rest| rest.strip_prefix('；'))
                .unwrap_or_default().to_owned();
            // Whatever was done since it was asked for wins over the file, without a
            // question: it can be asked for again.
            if buf.doc.revision() != seen || view.pending_edits() {
                buf.message = "重新載入期間有新的修改，沒有重新載入".into();
                discard(o);
                if buf.parked.is_some() {
                    self.rescue_typing(i);
                }
            } else if buf.writing() {
                buf.message = "正在存檔，沒有重新載入".into();
                discard(o);
            } else {
                self.opened(i, o, at);
            }
            if !appended.is_empty() {
                self.tabs[i].buf.open_notice(&appended);
            }
            return;
        }
        self.place(i, Arrival { o, path, at, how, checked: vec![], asked: vec![] });
    }

    /// Gives an opened file its tab, unless a tab already has it under another name: a
    /// mapped drive, another spelling, a hard link.
    fn place(&mut self, i: usize, a: Arrival) {
        let tab = self.tabs[i].id;
        // A matching identity is only a hint: FAT reuses them, and ReFS does not promise
        // that 64 bits of one are unique. Some file systems give none.
        let like = |t: &&Tab| t.id != tab && t.buf.stamp.is_some_and(|s| s.identity_hint(&a.o.stamp));
        let hinted = self.tabs.iter().filter(like).filter_map(|t| {
            let path = t.buf.path.as_ref()?;
            // Neither an unrequested dormant tab nor a local open should
            // initiate a network connection while checking another name.
            let local = a.o.local_only || t.buf.local_only || t.buf.parked.is_some();
            Some((t.id, Probe::new(path, local)))
        });
        let mut unasked = vec![];
        let (mut found, mut unsure) = (None, None);
        for (other, path) in hinted {
            match a.checked.iter().find(|c| c.0 == other && c.1 == path) {
                Some(&(_, _, Some(true))) => found = Some(other),
                Some(&(_, _, None)) => unsure = Some(other),
                Some(_) => {}
                None => unasked.push((other, path)),
            }
        }
        if found.is_none() && !unasked.is_empty() {
            return self.identify(i, a, unasked);
        }
        let Arrival { o, at, how, .. } = a;
        self.tabs[i].buf.pending_back = None;
        let shown = self.active == i;
        // A background result never takes the screen from someone who is composing.
        let composing = self.tab().view.comp.is_some();
        let unused = how.made() && self.tabs[i].is_unused();
        let destination = std::mem::take(&mut self.tabs[i].buf.destination);
        finish_opening(&mut self.tabs[i].buf.message);
        if let Some(other) = found {
            // A confirmed alias was compared under the local-only rule
            // as well. Keep that rule during the actual activation.
            if o.local_only {
                if let Some(n) = self.at(other).filter(|&n| self.needs_local_check(n)) {
                    self.tabs[n].buf.local_only = true;
                }
            }
            // Its handles may take a while to close.
            discard(o);
            if unused && !(shown && composing) {
                self.remove_tabs(&[tab], if shown { other } else { self.id() });
            } else if shown && !composing {
                self.activate(other);
            }
            if let Some(n) = self.at(other) {
                self.request_position(n, destination.at);
                let name = self.tabs[n].name();
                append_notice(&mut self.tabs[n].buf.message, &format!("要開啟的就是「{name}」這個檔案，沒有另開頁籤"));
            }
            return;
        }
        let note = unsure.and_then(|t| self.at(t)).map(|n| format!("無法確認是否與「{}」是同一個檔案，已另開頁籤", self.tabs[n].name()));
        let buf = &self.tabs[i].buf;
        let taken = !self.tabs[i].is_unused();
        // If the empty tab was typed into meanwhile, what was typed stays where it is.
        let omitted = buf.omit_open == Some(buf.opening);
        // The request reserved the empty tab. Input or a composition
        // can now occupy that slot, even after an identity check.
        if taken && !self.room().take(true, &o.path) {
            if let Load::Back(back) = how {
                self.not_brought_back(i, &o.path, back, &io::ErrorKind::WouldBlock.into());
            }
            #[cfg(feature = "bench")]
            if matches!(how, Load::Asked { .. }) {
                crate::boot::open_failed(&o.path);
            }
            discard(o);
            return self.refuse_full();
        }
        let to = if taken { self.add_tab() } else { tab };
        let Some(n) = self.at(to) else { return };
        if taken && omitted {
            self.tabs[n].buf.omit_open = Some(self.tabs[n].buf.opening);
        }
        self.tabs[n].buf.temporary = destination.temporary;
        self.tabs[n].buf.destination.at = destination.at;
        // Only a background file may be parked before the first scan.
        // Make the new foreground tab visible before deciding whether to defer.
        if taken && shown && !composing {
            self.activate(to);
        }
        self.opened(n, o, at);
        if let Some(note) = note {
            self.tabs[n].buf.open_notice(&note);
        }
        if let Load::Back(back) = how {
            self.restored(n, back);
        }
    }

    /// Asks the disk, on another thread, whether the arrived file is one of `suspects`.
    fn identify(&mut self, i: usize, mut a: Arrival, suspects: Vec<(u64, Probe)>) {
        let tab = self.tabs[i].id;
        let of = Version::Opening(self.tabs[i].buf.opening);
        // Still on its way, as far as anyone else is concerned.
        self.tabs[i].buf.set_opening(a.path.clone(), false);
        let paths: Vec<Probe> = suspects.iter().map(|s| s.1.clone()).collect();
        a.asked = suspects;
        // Only synthetic in-memory fixtures have no files to compare.
        #[cfg(test)]
        if a.o.source.in_memory() {
            let found = vec![tests::VERDICT.get(); a.asked.len()];
            return self.identified(i, a, found);
        }
        let (path, count) = (Probe::new(&a.o.path, a.o.local_only), paths.len());
        // Shared, so that it is still here if no thread can be had.
        let sources = background::Sources::one(Some(&a.o.source));
        let held = Arc::new(Mutex::new(Some(a)));
        let there = held.clone();
        let started = background::spawn(move || {
            let found = files::which_are(path, paths);
            deliver_sources(tab, of, sources, move |app, i| {
                let arrival = there.lock().unwrap().take();
                if let Some(a) = arrival {
                    app.identified(i, a, found);
                }
            });
        });
        if started.is_err() {
            let a = held.lock().unwrap().take();
            if let Some(a) = a {
                self.identified(i, a, vec![None; count]);
            }
        }
    }

    fn identified(&mut self, i: usize, mut a: Arrival, found: Vec<Option<bool>>) {
        self.tabs[i].buf.end_opening();
        let asked = std::mem::take(&mut a.asked);
        a.checked.extend(asked.into_iter().zip(found).map(|((t, p), same)| (t, p, same)));
        self.place(i, a);
    }

    fn opened(&mut self, i: usize, o: Opened, at: (u64, u64)) {
        let t = &mut self.tabs[i];
        // Reading the same file again keeps the read-only asked for; another document does not.
        let same = |p: &PathBuf| files::name_key(p) == files::name_key(&o.path);
        let read_only = t.buf.read_only && t.buf.path.as_ref().is_some_and(same);
        t.reset(Document::new(Snapshot::from_source(o.source.clone(), o.enc)), o.source.clone());
        let Tab { buf, view, .. } = t;
        buf.read_only = read_only;
        buf.path = Some(o.path.clone());
        buf.local_only = o.local_only;
        if !buf.temporary && buf.omit_open != Some(buf.opening) {
            self.recent_files.add(&o.path);
        }
        buf.stamp = Some(o.stamp);
        buf.locked = o.readonly;
        buf.state = State::Loading;
        (buf.start, buf.crlf) = files::header(buf.doc.snapshot(), UI).unwrap_or((0, true));
        (view.caret, view.anchor) = (buf.start, buf.start);
        // A reload with a position must finish its scan to restore it.
        view.reload_position = at != (0, 0);
        if !view.reload_position && self.defer_scan(i, o.head_hash) {
            discard(o);
            return;
        }
        self.scan_from(i, o, at);
    }

    pub(crate) fn start_scan(&mut self, i: usize, o: Opened) {
        self.scan_from(i, o, (0, 0));
    }

    fn scan_from(&mut self, i: usize, o: Opened, at: (u64, u64)) {
        self.trim_files();
        let tab = self.tabs[i].id;
        let buf = &mut self.tabs[i].buf;
        buf.guessing = o.guess;
        let of = Version::Content(buf.token);
        if !watch::watch(tab, buf.token, o.path.clone(), o.stamp, buf.local_only) {
            append_notice(&mut buf.message, "系統資源不足，暫時無法監看這個檔案的外部變更");
        }
        let start = buf.start;
        let (cancel, progress) = (buf.cancel.clone(), buf.progress.clone());
        let (path, large) = (o.path.clone(), o.stamp.len > SMALL_FILE);
        // Submit to the nonblocking screen reader before queuing the
        // full scan. A previous file may still hold the volume's scan slot.
        o.warm_tail(i == self.active);
        let queued = background::scan_job(&path, tab, large, move || {
            // The tab may have been closed while this waited its turn.
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let r = files::scan(&o, &cancel, &|n| {
                progress.fetch_max(n, Ordering::Relaxed);
            });
            #[cfg(feature = "bench")]
            if !large && matches!(r, Scan::Done { .. }) {
                crate::window::trace::scanned(o.source.len());
            }
            let digest = crate::memory::fingerprint(&o.source);
            // The final decoder and character map are only known now.
            // Reading the surrounding rows may block, so do it here.
            let position = match &r {
                Scan::Done { enc, .. } if at != (0, 0) => {
                    let snap = Snapshot::from_source(o.source.clone(), *enc);
                    match crate::session::position(&snap, start, (at.0, at.1, at.1)) {
                        Some((top, caret, _)) => Reload::At { top, caret },
                        None => Reload::Unreadable,
                    }
                }
                _ => Reload::None,
            };
            deliver(tab, of, move |a, i| a.finish_scan(i, r, digest, position));
        });
        match queued {
            Err(e) => self.scan_failed(i, format!("{e}目前只能檢視，稍後按 F5 重新載入")),
            Ok(()) if tab == self.id() => background::first(tab),
            Ok(()) => {}
        }
    }

    pub(crate) fn scanned(&mut self, i: usize, r: Scan, digest: Option<[u8; 32]>) {
        self.finish_scan(i, r, digest, Reload::None);
    }

    fn finish_scan(&mut self, i: usize, r: Scan, digest: Option<[u8; 32]>, position: Reload) {
        match r {
            Scan::Done { enc, stray } => {
                if enc != self.tabs[i].buf.doc.snapshot().enc {
                    self.tabs[i].set_encoding(enc);
                    append_notice(&mut self.tabs[i].buf.message, &format!("內容不是 UTF-8，已改用 {}", enc.name()));
                } else if stray {
                    append_notice(&mut self.tabs[i].buf.message, "檔案中有無法辨識的位元組，存檔時會原樣保留");
                }
                let Tab { buf, view, .. } = &mut self.tabs[i];
                // Navigation and an IME composition win. Pending typing is
                // applied only after the insertion point is safe.
                if std::mem::take(&mut view.reload_position)
                    && view.comp.is_none()
                    && (view.top, view.caret, view.anchor) == (0, buf.start, buf.start)
                {
                    match position {
                        Reload::None => {}
                        Reload::At { top, caret } => {
                            (view.top, view.caret, view.anchor) = (top, caret, caret);
                            view.reveal = false;
                        }
                        Reload::Unreadable => {
                            return self.scan_failed(i, "無法核對游標位置，目前只能檢視，按 F5 重新載入".into());
                        }
                    }
                }
                if let Some(crlf) = buf.source.index().and_then(|ix| ix.first_crlf) {
                    buf.crlf = crlf;
                }
                buf.digest = digest;
                buf.guessing = false;
                let small = buf.source.len() <= SMALL_FILE;
                buf.state = if small { State::Ready } else { State::ReadOnly };
                self.window_loaded(i);
                self.position_if_ready(i);
                self.trim_files();
            }
            Scan::Failed => self.scan_failed(i, "無法完整讀取及核對檔案，目前只能檢視，按 F5 重新載入".into()),
        }
    }

    fn scan_failed(&mut self, i: usize, message: String) {
        crate::separate::unavailable(&mut self.window_request, self.tabs[i].id);
        crate::diagnostics::failure(crate::diagnostics::Stage::Read, None);
        self.tabs[i].view.reload_position = false;
        let buf = &mut self.tabs[i].buf;
        buf.state = State::Incomplete;
        let previous = std::mem::replace(&mut buf.message, message);
        append_notice(&mut buf.message, &previous);
        buf.destination.at = None;
        self.rescue_typing(i);
    }
}

#[cfg(test)]
mod tests;
