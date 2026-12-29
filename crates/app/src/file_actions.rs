//! File commands initiated by the user. No filesystem access on the window thread.
use crate::app::{deliver, App, Ask};
use crate::background;
use crate::files::{self, operations, Stamp};
use crate::memory::Parked;
use crate::tab::{State, Tab, Version};
use crate::watch;
use std::collections::VecDeque;
#[cfg(test)]
use std::io;
use std::path::PathBuf;

/// The exact operation sent to disk, also used when its reply arrives.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Change {
    Rename(PathBuf),
    ReadOnly(bool),
}

struct Item {
    tab: u64,
    version: Version,
    path: Option<PathBuf>,
    draft: Option<[u8; 16]>,
    requested: bool,
}

impl Item {
    // Undo may have restored the saved bytes. A different document,
    // a changed path or pending input still needs attention.
    fn no_longer_dirty(&self, t: &Tab) -> bool {
        matches!(self.version, Version::Revision(token, _) if token == t.buf.token)
            && self.path == t.buf.path && !t.buf.doc.dirty() && !t.view.pending_edits()
    }
}

/// One save at a time, so a folder full of changed tabs neither exhausts
/// handles nor creates competing Save As dialogs.
pub(crate) struct Saves {
    todo: VecDeque<Item>,
    current: Option<Item>,
    saved: usize,
    remaining: usize,
    names: Vec<String>,
}

impl Saves {
    pub(crate) fn is_current(&self, tab: u64) -> bool {
        self.current.as_ref().is_some_and(|item| item.tab == tab)
    }

    fn missed(&mut self, t: Option<&Tab>) {
        self.remaining += 1;
        if self.names.len() < 10 {
            self.names.push(t.map(Tab::name).unwrap_or_else(|| "已關閉的頁籤".into()));
        }
    }
}

impl App {
    pub(crate) fn save_answer_is_current(&self, tab: u64) -> bool {
        let Some(item) = self.saves.as_ref().and_then(|batch| batch.current.as_ref()).filter(|i| i.tab == tab) else {
            return true;
        };
        self.at(tab).is_some_and(|i| {
            let t = &self.tabs[i];
            t.is(item.version) && t.buf.path == item.path && !t.view.pending_edits()
        })
    }

    pub fn can_save_all(&self) -> bool {
        self.saves.is_none()
            && !self.quit
            && self.round.is_none()
            && self.tabs.iter().any(|t| t.buf.doc.dirty() || t.view.pending_edits())
    }

    pub fn save_all(&mut self) {
        if !self.can_save_all() {
            return;
        }
        let mut todo = VecDeque::new();
        for t in &self.tabs {
            let b = &t.buf;
            if b.doc.dirty() || t.view.pending_edits() {
                let draft = if let Some(Parked::Draft(id)) = b.parked { Some(id) } else { None };
                todo.push_back(Item {
                    tab: t.id,
                    version: Version::Revision(b.token, b.doc.revision()),
                    path: b.path.clone(),
                    draft,
                    requested: false,
                });
            }
        }
        self.saves = Some(Saves { todo, current: None, saved: 0, remaining: 0, names: Vec::new() });
        self.continue_saves();
    }

    pub(crate) fn continue_saves(&mut self) {
        let Some(mut batch) = self.saves.take() else { return };
        // A close owns questions about its targets only. Closing a tab that
        // has already finished saving must not lose the rest of the batch.
        if self.quit || self.round.as_ref().is_some_and(|round| {
            round.plan.is_quit() || batch.current.iter().chain(&batch.todo).any(|item| round.plan.covers(item.tab))
        }) {
            return;
        }
        if let Some(wait) = batch.current.take() {
            let t = self.at(wait.tab).map(|i| &self.tabs[i]);
            if self.being_asked(wait.tab) || t.is_some_and(|t| t.buf.writing()) {
                batch.current = Some(wait);
                self.saves = Some(batch);
                return;
            }
            if t.is_some_and(|t| t.is(wait.version) && !t.buf.doc.dirty() && !t.view.pending_edits()) {
                batch.saved += 1;
            } else if !t.is_some_and(|t| wait.no_longer_dirty(t)) {
                batch.missed(t);
            }
        }
        // Scan each queued item at most once per callback. A slow read can
        // wait behind other documents, but only one write is ever in flight.
        let mut requested_draft = false;
        for _ in 0..batch.todo.len() {
            let Some(mut item) = batch.todo.pop_front() else { break };
            let Some(i) = self.at(item.tab) else {
                batch.missed(None);
                continue;
            };
            let t = &self.tabs[i];
            let b = &t.buf;
            if let Some(id) = item.draft {
                // Never save the empty placeholder. Wait for this exact receipt.
                if matches!(b.parked, Some(Parked::Draft(was)) if was == id) {
                    if !b.restoring && !item.requested {
                        // Start at most one new read per pass. An existing
                        // restore does not hold up a different draft.
                        if requested_draft {
                            batch.todo.push_back(item);
                            continue;
                        }
                        item.requested = true;
                        // Loading a draft for Save All must never move the focus.
                        self.resume_draft_at(i, id);
                        requested_draft = self.tabs[i].buf.restoring;
                    }
                    if self.tabs[i].buf.restoring {
                        batch.todo.push_back(item);
                        continue;
                    }
                    batch.missed(Some(&self.tabs[i]));
                    continue;
                }
                if !b.protected() || !b.receipt.is_some_and(|r| r.saved.id == id) {
                    batch.missed(Some(t));
                    continue;
                }
                item.version = Version::Revision(b.token, b.doc.revision());
                item.draft = None;
            }
            if item.no_longer_dirty(t) {
                continue;
            }
            if b.checking_original && t.is(item.version) && item.path == b.path {
                batch.todo.push_back(item);
                continue;
            }
            if !t.is(item.version)
                || item.path != b.path
                || !b.can_save()
                || b.read_only
                || b.locked
                || b.changing.is_some()
                || b.wanted.is_some()
                || b.state != State::Ready
                || b.after.is_some()
                || t.view.pending_edits()
                || self.being_asked(t.id)
            {
                batch.missed(Some(t));
                continue;
            }
            let tab = t.id;
            self.save(tab, None, false);
            if self.tabs[i].buf.writing() || self.being_asked(tab) {
                batch.current = Some(item);
                self.saves = Some(batch);
                return;
            }
            batch.missed(Some(&self.tabs[i]));
        }
        if !batch.todo.is_empty() {
            self.saves = Some(batch);
            return;
        }
        let message = format!("已儲存 {} 份，仍需處理 {} 份", batch.saved, batch.remaining);
        self.tab_mut().buf.message.clone_from(&message);
        if batch.remaining != 0 {
            let extra = batch.remaining - batch.names.len();
            let more = if extra == 0 { String::new() } else { format!("\n另有 {extra} 份") };
            self.ask(
                self.id(),
                Ask::error(crate::diagnostics::Stage::Save, None, format!("{message}\n\n{}{more}\n\n請檢查未存入或已變更的頁籤。", batch.names.join("\n"))),
            );
        }
    }

    pub fn set_read_only(&mut self, all: bool, value: bool) {
        let current = self.id();
        let mut blocked = 0;
        for t in &mut self.tabs {
            if (!all && t.id != current) || t.buf.fixed.is_some() || t.buf.read_only == value {
                continue;
            }
            if t.view.pending_edits() || t.buf.writing() || t.buf.changing.is_some() || t.buf.wanted.is_some()
            {
                blocked += 1;
                continue;
            }
            t.buf.read_only = value;
            t.buf.doc.break_group();
            t.buf.message.clear();
        }
        if blocked != 0 {
            self.tab_mut().buf.message = format!("{blocked} 份文件尚有工作進行中，未切換唯讀");
        }
    }

    pub fn can_manage_file(&self) -> bool {
        let t = self.tab();
        let b = &t.buf;
        b.fixed.is_none()
            && b.path.is_some()
            && b.stamp.is_some()
            && b.wanted.is_none()
            && b.parked.is_none()
            && b.changing.is_none()
            && b.after.is_none()
            // Save As can clear the warning before the old check returns.
            && !b.checking_original
            && !b.confirm_original
            && b.external.is_none()
            && !b.comparing
            && !b.writing()
            && !b.temporary
            && !b.restoring
            && !b.copy_asked
            && b.source.index().is_some()
            && matches!(b.state, State::Ready | State::ReadOnly)
            && !t.view.pending_edits()
            && self.saves.is_none()
            && self.round.is_none()
            && !self.quit
            && !self.being_asked(t.id)
    }

    /// A new name changes only the directory entry. A missing name toggles
    /// the Windows read-only attribute, separately from the editor lock.
    pub fn change_file(&mut self, new: Option<PathBuf>) {
        if !self.can_manage_file() {
            self.tab_mut().buf.message = "文件版本尚未確認或仍有工作進行中，未變更檔案".into();
            return;
        }
        let tab = self.id();
        if new.as_ref().is_some_and(|p| self.held_elsewhere(tab, p)) {
            self.ask(tab, Ask::error(crate::diagnostics::Stage::FileAction, None, "目標已在其他頁籤開啟或正在儲存，未改名".into()));
            return;
        }
        let b = &mut self.tab_mut().buf;
        let (Some(from), Some(stamp)) = (b.path.clone(), b.stamp) else { return };
        let token = b.token;
        b.saving = true;
        b.saving_to = new.clone();
        b.omit_save = false;
        b.message = if new.is_some() { "正在重新命名…" } else { "正在變更 Windows 唯讀屬性…" }.into();
        let change = new.map_or(Change::ReadOnly(!b.locked), Change::Rename);
        b.file_action = Some(change.clone());
        let started = background::spawn(move || {
            let result = match &change {
                Change::Rename(to) => operations::rename(&from, to, stamp).map_err(operations::ChangeError::Rejected),
                Change::ReadOnly(target) => operations::attribute(&from, stamp, *target),
            };
            deliver(tab, Version::Any, move |a, i| a.change_finished(i, token, from, change, result));
        });
        if let Err(e) = started {
            b.end_file_action();
            b.message.clear();
            self.ask(tab, Ask::error(crate::diagnostics::Stage::FileAction, e.raw_os_error(), format!("無法啟動檔案操作，未變更檔案。\n\n{e}")));
        }
    }

    fn change_finished(&mut self, i: usize, token: u64, from: PathBuf, change: Change, result: Result<Stamp, operations::ChangeError>) {
        use operations::ChangeError::{Rejected, Unconfirmed};
        if result.is_ok() && matches!(change, Change::Rename(_)) {
            let old = files::name_key(&from);
            self.recent_files.files.retain(|p| files::name_key(p) != old);
            // Do not shift the indices of an already displayed menu.
            if self.recent_shown.iter().any(|p| files::name_key(p) == old) {
                self.recent_shown.clear();
            }
        }
        let t = &mut self.tabs[i];
        let tab = t.id;
        let b = &mut t.buf;
        // A reply still merits a notice, but the in-flight save and its
        // reserved name may now belong to a different document.
        if b.token != token || b.path.as_ref() != Some(&from) || b.file_action.as_ref() != Some(&change) {
            let (code, why) = match result {
                Ok(_) => (None, match change {
                    Change::Rename(to) => format!("檔案已從「{}」重新命名為「{}」。頁籤在操作期間已更換，請確認目前的檔案。",
                        crate::text::plain(&from.to_string_lossy()), crate::text::plain(&to.to_string_lossy())),
                    Change::ReadOnly(_) => "磁碟操作已完成，但頁籤在操作期間已更換，請確認目前的檔案。".into(),
                }),
                Err(Rejected(e)) => (e.raw_os_error(), format!("先前文件的檔案操作失敗。\n\n{e}")),
                Err(Unconfirmed(e)) => (e.raw_os_error(), format!("先前文件的唯讀屬性未確認，請檢查檔案。\n\n{e}")),
            };
            self.ask(tab, Ask::error(crate::diagnostics::Stage::FileAction, code, why));
            return;
        }
        b.end_file_action();
        b.message.clear();
        let stamp = match result {
            Err(Unconfirmed(e)) => {
                // Do not permit edits based on an obsolete read-only flag.
                // Reloading or saving as a new document obtains the actual state.
                b.locked = true;
                b.confirm_original = true;
                b.message = "Windows 唯讀屬性未確認，暫停編輯。請另存修改或重新載入原檔".into();
                let why = format!("{}。\n\n{e}", b.message);
                self.ask(tab, Ask::error(crate::diagnostics::Stage::FileAction, e.raw_os_error(), why));
                return;
            }
            Err(Rejected(e)) => {
                let why = if matches!(change, Change::Rename(_)) {
                    "無法重新命名。請在本機原資料夾指定未使用的名稱。"
                } else {
                    "無法確認 Windows 唯讀屬性已變更。請檢查本機檔案的屬性和權限。"
                };
                self.ask(tab, Ask::error(crate::diagnostics::Stage::FileAction, e.raw_os_error(), format!("{why}\n\n{e}")));
                return;
            }
            Ok(stamp) => stamp,
        };
        let path = match change {
            Change::Rename(to) => {
                if !b.omit_save {
                    self.recent_files.add(&to);
                }
                b.path = Some(to.clone());
                b.message = "已重新命名，編輯內容不變".into();
                to
            }
            Change::ReadOnly(target) => {
                b.locked = target;
                b.message = "已變更 Windows 唯讀屬性".into();
                from
            }
        };
        b.local_only = true;
        b.stamp = Some(stamp);
        b.external = None;
        if !watch::watch(tab, token, path, stamp, true) {
            b.message += "。目前無法監看外部變更";
        }
    }
}

#[cfg(test)]
mod tests;
