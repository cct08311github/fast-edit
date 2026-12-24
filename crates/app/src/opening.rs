//! Opening files into tabs: which tab a file goes to, and that no file is open twice.
//! The disk is only touched on other threads.
use crate::app::{deliver, repaint_later, App, Ask};
use crate::background;
use crate::edit::Cmd;
use crate::files::{self, Opened, Scan};
use crate::tab::{After, State, Tab, Version};
use crate::text::plain;
use crate::view::UI;
use crate::watch;
use fastedit_core::filelist::same_path;
use fastedit_core::tabs::ASK_ABOVE;
use fastedit_core::{Document, Snapshot, SMALL_FILE};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::Ordering;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Load {
    /// Into this very tab, as reloading does.
    Here,
    /// The person asked for the file; `made` says the tab was added for it.
    Asked { made: bool },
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
        for p in paths {
            self.open_file(p);
        }
    }

    /// Goes to the tab that has the file, or opens it in a new one. An empty, unnamed tab
    /// on screen is used as it is.
    pub fn open_file(&mut self, path: PathBuf) {
        // Text only; the disk is not asked.
        let path = std::path::absolute(&path).unwrap_or(path);
        let name = path.to_string_lossy();
        let has = |t: &&Tab| [&t.buf.path, &t.buf.wanted, &t.buf.saving_to].into_iter().flatten().any(|p| same_path(&p.to_string_lossy(), &name));
        if let Some(tab) = self.tabs.iter().find(has).map(|t| t.id) {
            self.activate(tab);
            return;
        }
        let made = !self.tab().buf.is_blank();
        let tab = if made { self.add_tab() } else { self.id() };
        self.activate(tab);
        self.load(tab, path, false, Load::Asked { made });
    }

    /// Puts the file in this tab. `keep` restores the caret, for reloading.
    pub fn open(&mut self, tab: u64, path: PathBuf, keep: bool) {
        self.load(tab, path, keep, Load::Here);
    }

    fn load(&mut self, tab: u64, path: PathBuf, keep: bool, how: Load) {
        let Some(i) = self.at(tab) else { return };
        let Tab { buf, view, .. } = &mut self.tabs[i];
        let seen = buf.doc.revision();
        let at = if keep { (view.top, view.caret) } else { (0, 0) };
        buf.opening += 1;
        let of = Version::Opening(buf.opening);
        buf.wanted = Some(path.clone());
        buf.message = "正在開啟…".into();
        let (cancel, asked) = (buf.cancel.clone(), path.clone());
        let queued = background::open_job(&asked, tab, move || {
            // Closed while it was waiting its turn.
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let r = files::open(&path, repaint_later());
            deliver(tab, of, move |a, i| a.open_ended(i, r, path, seen, at, how));
        });
        match queued {
            Err(e) => self.open_ended(i, Err(e), asked, seen, at, how),
            Ok(()) if tab == self.id() => background::first(tab),
            Ok(()) => {}
        }
    }

    pub(crate) fn open_ended(&mut self, i: usize, r: io::Result<Opened>, path: PathBuf, seen: u64, at: (u64, u64), how: Load) {
        self.tabs[i].buf.wanted = None;
        let tab = self.tabs[i].id;
        let shown = self.active == i;
        // A background result never takes the screen from someone who is composing.
        let composing = self.tab().view.comp.is_some();
        let unused = how == Load::Asked { made: true } && self.tabs[i].buf.is_blank() && self.tabs[i].view.comp.is_none();
        let o = match r {
            Ok(o) => o,
            Err(e) => {
                self.tabs[i].buf.message.clear();
                if unused && !(shown && composing) {
                    let back = if shown { self.recent.previous(tab).unwrap_or(tab) } else { self.id() };
                    self.remove_tabs(&[tab], back);
                }
                self.ask(tab, Ask::Error(format!("無法開啟 {}\n\n{e}", plain(&path.to_string_lossy()))));
                return;
            }
        };
        if how == Load::Here {
            let doc = &self.tabs[i].buf.doc;
            // Something was typed while the file was being opened: ask again.
            if doc.dirty() && doc.revision() != seen {
                self.leave(tab, After::Open(path));
            } else {
                self.opened(i, o, at);
            }
            return;
        }
        // The same file under another name: a mapped drive, another spelling, a hard link.
        // Some file systems give no identity, which then says nothing.
        let same = |t: &&Tab| t.id != tab && o.stamp.id.1 != 0 && t.buf.stamp.is_some_and(|s| s.id == o.stamp.id);
        if let Some(other) = self.tabs.iter().find(same).map(|t| t.id) {
            self.tabs[i].buf.message.clear();
            if unused && !(shown && composing) {
                self.remove_tabs(&[tab], if shown { other } else { self.id() });
            } else if shown && !composing {
                self.activate(other);
            }
            return;
        }
        let buf = &self.tabs[i].buf;
        let taken = buf.doc.dirty() || buf.path.is_some() || buf.saving || self.tabs[i].view.comp.is_some();
        if !taken {
            self.opened(i, o, at);
            return;
        }
        // The empty tab was typed into meanwhile; what was typed stays where it is.
        let new = self.add_tab();
        if let Some(n) = self.at(new) {
            self.opened(n, o, at);
        }
        if shown && !composing {
            self.activate(new);
        }
    }

    fn opened(&mut self, i: usize, o: Opened, at: (u64, u64)) {
        let t = &mut self.tabs[i];
        t.reset(Document::new(Snapshot::from_source(o.source.clone(), o.enc)), o.source.clone());
        let Tab { id: tab, buf, view } = t;
        let tab = *tab;
        buf.path = Some(o.path.clone());
        buf.stamp = Some(o.stamp);
        buf.locked = o.readonly;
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
        if !watch::watch(tab, buf.token, o.path.clone(), o.stamp) {
            buf.message = "系統資源不足，暫時無法監看這個檔案的外部變更".into();
        }
        let (cancel, progress) = (buf.cancel.clone(), buf.progress.clone());
        let (path, large) = (o.path.clone(), o.stamp.len > SMALL_FILE);
        let queued = background::scan_job(&path, tab, large, move || {
            // The tab may have been closed while this waited its turn.
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let r = files::scan(&o, &cancel, &|n| {
                progress.fetch_max(n, Ordering::Relaxed);
            });
            deliver(tab, of, move |a, i| a.scanned(i, r));
        });
        match queued {
            Err(e) => {
                let buf = &mut self.tabs[i].buf;
                buf.state = State::ReadOnly;
                buf.message = format!("{e}目前只能檢視，稍後按 F5 重新載入");
            }
            Ok(()) if tab == self.id() => background::first(tab),
            Ok(()) => {}
        }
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
}

#[cfg(test)]
mod tests;
