//! Closing tabs and leaving the program: one round of questions, one tab at a time and
//! each shown while it is asked about, then everything closes at once. Cancelling any
//! of them closes nothing.
use crate::app::{App, Ask};
use crate::shelving;
use crate::tab::{After, Tab, UnderWay};
use crate::watch;
use fastedit_core::tabs::{chosen, spare_pinned, survivor, Closing, Facts, Step, Which};

/// Snapshot taken just before a native dialog starts pumping messages.
#[derive(PartialEq, Eq)]
pub(crate) struct DocumentQuestion {
    tab: u64,
    token: u64,
    locked: bool,
    revision: u64,
    opening: u64,
    path: Option<std::path::PathBuf>,
    stamp: Option<crate::files::Stamp>,
    after: Option<After>,
    closing: bool,
    batch: bool,
    pending: bool,
}

pub struct Round {
    pub plan: Closing,
    /// Where the person was when it began.
    home: u64,
}

impl Tab {
    pub fn facts(&self) -> Facts {
        let buf = &self.buf;
        Facts { dirty: buf.doc.dirty(), saving: self.keeps_open().contains(UnderWay::WRITING), content: (buf.token, buf.doc.revision()) }
    }
}

impl App {
    /// The close commands, seen from the tab on screen.
    pub fn close(&mut self, which: Which) {
        let ids: Vec<u64> = self.tabs.iter().map(|t| t.id).collect();
        let tabs = &self.tabs;
        let mut gone = chosen(which, &ids, self.active, |t| tabs.iter().any(|x| x.id == t && !x.buf.doc.dirty()));
        let chosen = gone.len();
        spare_pinned(which, &mut gone, |t| tabs.iter().any(|x| x.id == t && x.mark.pinned));
        if gone.is_empty() && chosen > 0 {
            self.tab_mut().buf.message = "這些頁籤都已釘選，沒有關閉任何頁籤".into();
        }
        self.close_these(gone);
    }

    pub fn close_tab(&mut self, tab: u64) {
        self.close_these(vec![tab]);
    }

    fn is_pinned(&self, tab: u64) -> bool {
        self.at(tab).is_some_and(|i| self.tabs[i].mark.pinned)
    }
    /// The button at a tab's end: the cross closes, the pin of a pinned tab lets go of it.
    pub fn press_close(&mut self, tab: u64) {
        if self.is_pinned(tab) {
            self.toggle_pin(tab);
        } else {
            self.close_tab(tab);
        }
    }
    /// The middle button passes a pinned tab by.
    pub fn middle_close(&mut self, tab: u64) {
        if !self.is_pinned(tab) {
            self.close_tab(tab);
        }
    }

    fn close_these(&mut self, mut ids: Vec<u64>) {
        // A tab is never closed while its file is being written.
        let mut skipped = false;
        ids.retain(|&t| {
            let Some(i) = self.at(t) else { return false };
            if self.tabs[i].keeps_open().contains(UnderWay::WRITING) {
                skipped = true;
                return false;
            }
            true
        });
        if skipped {
            let order: Vec<_> = self.tabs.iter().map(|t| t.id).collect();
            let visible = survivor(&order, self.id(), &ids).and_then(|t| self.at(t)).unwrap_or(self.active);
            self.tabs[visible].buf.message = "正在存檔的頁籤沒有關閉，存完後請再關一次".into();
        }
        if ids.is_empty() {
            return;
        }
        self.round = Some(Round { plan: Closing::of(ids), home: self.id() });
        self.advance();
    }

    /// The window is to close.
    pub fn quit_asked(&mut self) {
        #[cfg(feature = "bench")]
        if crate::bench::defer_close() {
            return;
        }
        // Closing does not wait for a session that another process holds.
        self.journal.stop_waiting();
        if !self.round.as_ref().is_some_and(|r| r.plan.is_quit()) {
            self.journal.allow_failed_exit = false;
            self.journal.tried_exit = false;
            self.round = Some(Round { plan: Closing::quit(), home: self.id() });
        }
        self.advance();
    }

    /// Asks the next question of the round, or ends it.
    pub fn advance(&mut self) {
        self.continue_saves();
        let Some(round) = &self.round else { return };
        // Even a round closing other tabs can bring a draft forward or
        // return to its starting tab after a background save.
        if let Some(t) = self.tabs.iter().find(|t| t.view.comp.is_some() || (round.plan.covers(t.id) && t.keeps_open().contains(UnderWay::TYPING))) {
            let name = t.name();
            self.call_off();
            self.tab_mut().buf.message = format!("「{name}」仍有輸入尚未完成，沒有關閉。請等輸入完成後再試");
            return;
        }
        let quitting = round.plan.is_quit();
        if quitting && self.awaiting_backup() {
            return;
        }
        let Some(round) = &self.round else { return };
        match round.plan.step(self.tabs.iter().map(|t| (t.id, self.close_facts(t, quitting)))) {
            // Not again while it is asked, or while the answer "save" is still being
            // carried out: "save as", overwriting, and so on.
            Step::Ask(tab) => {
                if self.at(tab).is_some_and(|i| self.tabs[i].buf.dormant_draft()) {
                    // Switching tabs already asks for the draft in shown().
                    // A rejected start cancels this round synchronously.
                    let already_active = self.id() == tab;
                    self.activate(tab);
                    if already_active && !self.tab().buf.restoring() {
                        self.resume_file();
                    }
                    if !self.tab().buf.restoring() {
                        self.call_off();
                    }
                    return;
                }
                if !self.being_asked(tab) {
                    self.ask(tab, Ask::Dirty(After::Close));
                }
            }
            Step::Wait(_) => {}
            Step::Done => {
                let Some(Round { plan, home }) = self.round.take() else { return };
                match &plan.only {
                    Some(ids) => self.remove_tabs(ids, home),
                    None => {
                        self.quit = true;
                        self.leaving = Some(plan);
                    }
                }
            }
        }
    }

    fn close_facts(&self, t: &Tab, quitting: bool) -> Facts {
        let mut facts = t.facts();
        if quitting && (t.buf.dormant_draft() || (self.backup_enabled() && t.buf.protected())) {
            facts.dirty = false;
        }
        facts
    }

    /// Asked right before the window is destroyed: questions still queued have been put
    /// since the round ended, and their answers may have started a save or left changes.
    /// If anything could be lost, leaving is called off.
    pub fn may_quit(&mut self) -> bool {
        if !self.quit || self.journal.manual_writing() {
            return false;
        }
        let tabs = self.tabs.iter().map(|t| (t.id, self.close_facts(t, true)));
        let settled = match &self.leaving {
            Some(plan) => plan.step(tabs) == Step::Done,
            // An automatic exit has no permission to discard changes.
            None => !self.unsaved(),
        };
        if settled && !self.tabs.iter().any(|t| t.keeps_open().contains(UnderWay::TYPING)) && self.modals.iter().all(|m| m.ask.is_notice()) {
            return self.checkpoint(true);
        }
        (self.quit, self.leaving) = (false, None);
        self.tab_mut().buf.message = "還有尚未處理完的項目，沒有結束程式".into();
        false
    }

    /// Whether leaving waits for nothing but a save to end.
    pub fn closing_after_save(&self) -> bool {
        let tabs = self.tabs.iter().map(|t| (t.id, self.close_facts(t, true)));
        self.round.as_ref().is_some_and(|r| r.plan.is_quit() && matches!(r.plan.step(tabs), Step::Wait(_)))
    }

    /// The person went on working: the window must not close under their hands later.
    pub fn carry_on(&mut self) {
        self.gfx.card.continue_working();
        if self.round.as_ref().is_some_and(|r| r.plan.is_quit()) {
            self.call_off();
        }
        self.journal.allow_failed_exit = false;
        self.leaving = None;
        self.quit = false;
    }

    /// Windows wants to end the session and was told to wait. The person, if they stay,
    /// finds the questions when they come back.
    pub fn session_ending(&mut self) {
        // Windows can cancel logoff before this callback is dispatched.
        // A background backup never confers permission to close the window.
        if self.backup_enabled() {
            self.checkpoint_for_sign_out();
        } else if self.tabs.iter().any(|t| t.buf.doc.dirty() || t.view.pending_edits()) {
            self.in_background(|a| a.quit_asked());
        }
    }

    /// Ends the round, leaving every tab open.
    pub fn call_off(&mut self) {
        self.round = None;
    }

    pub(crate) fn document_question(&self, tab: u64) -> Option<DocumentQuestion> {
        let t = &self.tabs[self.at(tab)?];
        let b = &t.buf;
        Some(DocumentQuestion {
            tab,
            token: b.token,
            locked: b.locked,
            revision: b.doc.revision(),
            opening: b.opening,
            path: b.path.clone(),
            stamp: b.stamp,
            after: b.after.clone(),
            closing: self.round.as_ref().is_some_and(|r| r.plan.covers(tab)),
            batch: self.saves.as_ref().is_some_and(|batch| batch.is_current(tab)),
            pending: !t.keeps_open().is_empty(),
        })
    }

    pub(crate) fn answer_document(&mut self, tab: u64, shown: Option<DocumentQuestion>, apply: impl FnOnce(&mut Self)) {
        let Some(shown) = shown.filter(|q| q.tab == tab) else { return };
        let Some(current) = self.document_question(tab) else { return };
        if shown == current && !current.pending && self.save_answer_is_current(tab) {
            return apply(self);
        }
        // No older answer can discard a newer edit, or leave its own
        // reload attached to a later save. Preserve unrelated operations.
        if let Some(i) = self.at(tab) {
            let b = &mut self.tabs[i].buf;
            if shown.token == current.token && shown.opening == current.opening && shown.after == current.after {
                b.after = None;
                b.message = "文件或輸入已變更，未套用先前的選擇".into();
            }
        }
        if shown.closing && current.closing {
            self.call_off();
        }
    }

    /// Before a question is put: shows the tab it is about. False if it no longer stands.
    pub fn present(&mut self, tab: u64, ask: &Ask) -> bool {
        match ask {
            // Worth reading even when its tab is gone, and no reason to move.
            Ask::Error(_) => return true,
            Ask::SessionError(_) => return self.quit,
            Ask::Conversion(w) if !self.check_warning(tab, w) => return false,
            Ask::Unrestorable { .. } if !self.at(tab).is_some_and(|i| self.tabs[i].buf.dormant_draft()) => return false,
            Ask::SaveChanged(_) | Ask::Replace(_) | Ask::Owner(_) | Ask::SaveAs if !self.save_answer_is_current(tab) => return false,
            Ask::Copy if !self.at(tab).is_some_and(|i| self.tabs[i].buf.copy_asked) => return false,
            // About no tab at all.
            Ask::ManyFiles(_) | Ask::Requested(_, _) | Ask::Import(_, _) => return true,
            Ask::Dirty(After::Close) => {
                let quit = self.round.as_ref().is_some_and(|r| r.plan.is_quit());
                let facts = self.at(tab).map(|i| self.close_facts(&self.tabs[i], quit));
                if !self.round.as_ref().zip(facts).is_some_and(|(r, f)| r.plan.asks(tab, f)) {
                    return false;
                }
            }
            _ => {}
        }
        if self.at(tab).is_none() {
            return false;
        }
        self.activate(tab);
        true
    }

    /// Takes tabs away without a question: only for tabs with nothing to lose, or whose
    /// changes the person has given up. `home` is where to end up, if it stays.
    pub fn remove_tabs(&mut self, gone: &[u64], home: u64) {
        let order: Vec<u64> = self.tabs.iter().map(|t| t.id).collect();
        let was = self.id();
        let next = survivor(&order, home, gone);
        if next != Some(was) && !gone.contains(&was) {
            self.put_away();
        }
        shelving::shelve(&mut self.closed, &self.tabs, gone);
        for t in self.tabs.iter().rev().filter(|t| !t.buf.temporary && gone.contains(&t.id)) {
            if let Some(p) = &t.buf.path {
                self.recent_files.add(p);
            }
        }
        let mut kept = vec![];
        for t in std::mem::take(&mut self.tabs) {
            if gone.contains(&t.id) {
                crate::separate::unavailable(&mut self.window_request, t.id);
                watch::unwatch(t.id);
                self.recent.remove(t.id);
                t.view.find_cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                t.buf.close();
            } else {
                kept.push(t);
            }
        }
        self.tabs = kept;
        self.active = 0;
        let next = if self.tabs.is_empty() {
            // The last one went; its place is taken by an empty one.
            self.add_tab()
        } else {
            self.active = next.and_then(|t| self.at(t)).or_else(|| self.at(was)).unwrap_or(0);
            self.id()
        };
        if next != was {
            self.recent.used(next);
            self.shown();
        }
    }
}

#[cfg(test)]
mod tests;
