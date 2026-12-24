//! Closing tabs and leaving the program: one round of questions, one tab at a time and
//! each shown while it is asked about, then everything closes at once. Cancelling any
//! of them closes nothing.
use crate::app::{App, Ask};
use crate::background;
use crate::tab::{After, Tab};
use crate::watch;
use fastedit_core::tabs::{chosen, survivor, Closing, Facts, Step, Which};

pub struct Round {
    pub plan: Closing,
    /// Where the person was when it began.
    home: u64,
}

impl Tab {
    pub fn facts(&self) -> Facts {
        let buf = &self.buf;
        Facts { dirty: buf.doc.dirty(), saving: buf.saving, content: (buf.token, buf.doc.revision()) }
    }
}

impl App {
    /// The close commands, seen from the tab on screen.
    pub fn close(&mut self, which: Which) {
        let ids: Vec<u64> = self.tabs.iter().map(|t| t.id).collect();
        let tabs = &self.tabs;
        let gone = chosen(which, &ids, self.active, |t| tabs.iter().any(|x| x.id == t && !x.buf.doc.dirty()));
        self.close_these(gone);
    }

    pub fn close_tab(&mut self, tab: u64) {
        self.close_these(vec![tab]);
    }

    fn close_these(&mut self, mut ids: Vec<u64>) {
        ids.retain(|&t| self.at(t).is_some());
        // A tab is never closed while its file is being written.
        let all = ids.len();
        ids.retain(|&t| self.at(t).is_some_and(|i| !self.tabs[i].buf.saving));
        if ids.len() < all {
            self.tab_mut().buf.message = "正在存檔的頁籤沒有關閉，存完後請再關一次".into();
        }
        if ids.is_empty() {
            return;
        }
        self.round = Some(Round { plan: Closing::of(ids), home: self.id() });
        self.advance();
    }

    /// The window is to close.
    pub fn quit_asked(&mut self) {
        if !self.round.as_ref().is_some_and(|r| r.plan.is_quit()) {
            self.round = Some(Round { plan: Closing::quit(), home: self.id() });
        }
        self.advance();
    }

    /// Asks the next question of the round, or ends it.
    pub fn advance(&mut self) {
        let Some(round) = &self.round else { return };
        match round.plan.step(self.tabs.iter().map(|t| (t.id, t.facts()))) {
            Step::Ask(tab) => {
                let waiting = |m: &crate::app::Modal| m.tab == tab && matches!(m.ask, Ask::Dirty(After::Close));
                if !self.modals.iter().any(waiting) {
                    self.ask(tab, Ask::Dirty(After::Close));
                }
            }
            Step::Wait(_) => {}
            Step::Done => {
                let Some(Round { plan, home }) = self.round.take() else { return };
                match plan.only {
                    Some(ids) => self.remove_tabs(&ids, home),
                    None => self.quit = true,
                }
            }
        }
    }

    /// Ends the round, leaving every tab open.
    pub fn call_off(&mut self) {
        self.round = None;
    }

    /// Before a question is put: shows the tab it is about. False if it no longer stands.
    pub fn present(&mut self, tab: u64, ask: &Ask) -> bool {
        match ask {
            // Worth reading even when its tab is gone, and no reason to move.
            Ask::Error(_) => return true,
            // About no tab at all.
            Ask::ManyFiles(_) => return true,
            Ask::Dirty(After::Close) => {
                let facts = self.at(tab).map(|i| self.tabs[i].facts());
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
        let mut bin = vec![];
        let mut kept = vec![];
        for t in std::mem::take(&mut self.tabs) {
            if gone.contains(&t.id) {
                watch::unwatch(t.id);
                self.recent.remove(t.id);
                t.view.find_cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                bin.push(t.buf.close());
            } else {
                kept.push(t);
            }
        }
        // Freeing large documents takes a while, which the screen must not notice.
        // Without a thread, they are freed here and now.
        let _ = background::spawn(move || drop(bin));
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
