//! What belongs to the window: its drawing, the tabs, the questions waiting to be
//! asked and the way background results find their tab. A command that
//! needs a missing page stays queued until it arrives. A stale reply
//! always has a background owner to dispose of it.
use crate::background;
use crate::card;
use crate::closing::Round;
use fastedit_core::tabs::Closing;
use fastedit_core::timing::{self, Waiting};
use crate::edit::{Cmd, Input};
use crate::gfx::Gfx;
use crate::tabs::{self, Strip};
use crate::view::STATUS_H;
use crate::tab::{After, State, Tab, Version};
use crate::view::{Pane, FIND_H};
use crate::window::post;
use crate::shelving::Gone;
use fastedit_core::shelf::{RecentFiles, Shelf};
use fastedit_core::tabs::Recent;
use fastedit_core::tabstrip;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;

use crate::window::trace::mark;

/// A question or notice for one tab. Dialogs run after the borrow of `App` ends,
/// because they pump messages, so the answer finds the tab again by its number.
pub struct Modal {
    pub tab: u64,
    pub ask: Ask,
    /// It comes from a background result, and waits for a pause in typing.
    pub background: bool,
}
/// The tab number of the list of files that could not be opened; no tab ever has it.
const GATHERED: u64 = 0;
/// Failures listed by name; the rest are counted.
const LISTED: usize = 10;
pub enum Ask {
    Error(String),
    SessionError(String),
    Copy,
    Conversion(Box<crate::conversion::Warning>),
    Dirty(After),
    SaveChanged(Box<crate::tab::Replacement>),
    Replace(Box<crate::tab::Replacement>),
    /// Saving makes someone else's file the current user's.
    Owner(Box<crate::tab::Replacement>),
    SaveAs,
    /// So many files at once are worth a second thought.
    ManyFiles(Vec<PathBuf>),
    Requested(crate::instance::Batch, String),
    Import(Box<crate::session::Import>, String),
    /// A dormant tab's draft cannot be read. `disabling` is backup being
    /// switched off, which goes on once the tab is gone.
    Unrestorable { why: String, disabling: bool },
}
impl Ask {
    /// Keep the detailed message for the user only. Diagnostics receive
    /// the operation, source location and optional numeric error.
    #[track_caller]
    pub fn error(stage: crate::diagnostics::Stage, code: Option<i32>, message: String) -> Self {
        crate::diagnostics::failure(stage, code);
        Self::Error(message)
    }
    /// Nothing to answer, only to read.
    pub fn is_notice(&self) -> bool {
        matches!(self, Ask::Error(_))
    }
    /// Part of deciding what happens to a tab's unsaved changes.
    pub fn about_changes(&self) -> bool {
        matches!(self, Ask::Dirty(_) | Ask::SaveChanged(_) | Ask::Replace(_) | Ask::Owner(_) | Ask::SaveAs | Ask::Unrestorable { .. })
    }
}
fn list(failed: &[(String, String)], total: usize) -> String {
    if let [(file, why)] = failed {
        return format!("無法開啟 {file}\n\n{why}");
    }
    let mut t = format!("有 {total} 個檔案無法開啟：\n");
    for (file, why) in failed {
        t += &format!("\n{file}\n　{why}\n");
    }
    if total > failed.len() {
        t += &format!("\n另有 {} 個沒有列出。", total - failed.len());
    }
    t
}

pub fn repaint_later() -> Arc<dyn Fn() + Send + Sync> {
    Arc::new(|| post(|_| {}))
}
/// For worker results without share handles. The worker must hold no
/// locks needed by the window: it may have to take its own result back.
pub fn deliver(tab: u64, of: Version, f: impl FnOnce(&mut App, usize) + Send + 'static) {
    deliver_sources(tab, of, background::Sources::default(), f);
}

/// A worker returning a file or snapshot must guard the sources it
/// actually returns, even if the tab has since moved or been replaced.
pub fn deliver_sources(tab: u64, of: Version, sources: background::Sources, f: impl FnOnce(&mut App, usize) + Send + 'static) {
    background::offer(sources, f, move |reply| post(move |a| a.receive_reply(tab, of, reply)));
}

#[test]
fn a_background_question_keeps_its_origin_when_an_older_one_leaves() {
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    let id = a.id();
    a.ask(id, Ask::Error("first".into()));
    a.in_background(|a| {
        assert!(a.next_question(None).is_ok());
        a.in_background(|a| a.ask(id, Ask::Error("nested".into())));
        a.ask(id, Ask::Error("later".into()));
    });
    assert!(a.modals.iter().all(|m| m.background));
    a.ask(id, Ask::Error("now".into()));
    let typed = Some(Duration::ZERO);
    a.tab_mut().view.comp = Some((vec![0x4e2d], 1));
    assert!(matches!(a.next_question(typed), Err(Some(timing::LOOK_AGAIN))));
    a.quit = true;
    assert!(a.next_question(typed).is_err());
    a.tab_mut().view.comp = None;
    a.quit = false;
    let now = a.next_question(typed).ok().unwrap();
    assert!(matches!(now.ask, Ask::Error(s) if s == "now"));
    assert!(matches!(a.next_question(typed), Err(Some(timing::QUIET))));
    a.quit = true;
    for expected in ["nested", "later"] {
        assert!(matches!(a.next_question(typed), Ok(Modal { ask: Ask::Error(s), .. }) if s == expected));
    }
    assert!(matches!(a.next_question(None), Err(None)));
}

#[test]
fn many_failed_opens_list_ten_names_and_start_again_after_the_notice() {
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    assert_eq!(LISTED, 10);
    a.in_background(|a| {
        for i in 0..13 {
            a.open_failed(format!("sample-{i}.txt"), "test".into(), None);
        }
    });
    assert_eq!(a.modals.len(), 1);
    assert_eq!(a.failed.len(), LISTED);
    let m = a.next_question(None).ok().unwrap();
    assert!(a.failed.is_empty());
    assert!(m.background);
    let Ask::Error(why) = m.ask else { panic!() };
    assert!(why.contains("另有 3 個沒有列出"));
    for i in 0..13 {
        assert_eq!(why.contains(&format!("sample-{i}.txt")), i < LISTED);
    }
    a.open_failed("later.txt".into(), "test".into(), None);
    assert!(matches!(a.next_question(None), Ok(Modal { ask: Ask::Error(s), .. }) if s.contains("later.txt") && !s.contains("sample-")));
}

#[test]
fn a_manual_failure_in_either_order_takes_priority_but_waits_for_composition() {
    for manual_first in [false, true] {
        let mut a = App::new(HWND::default(), 96.0).unwrap();
        let manual = |a: &mut App| a.open_failed("one".into(), "test".into(), None);
        if manual_first { manual(&mut a) }
        a.in_background(|a| a.open_failed("two".into(), "test".into(), None));
        if !manual_first { manual(&mut a) }
        let just = Some(Duration::ZERO);
        a.tab_mut().view.comp = Some((vec![0x4e2d], 1));
        assert!(matches!(a.next_question(just), Err(Some(timing::LOOK_AGAIN))));
        a.tab_mut().view.comp = None;
        let Ok(Modal { ask: Ask::Error(s), background: false, .. }) = a.next_question(just) else { panic!() };
        assert!(s.contains("one") && s.contains("two"));
        assert!(a.modals.is_empty());
    }
}

#[test]
fn another_modal_cannot_overwrite_an_open_save_question() {
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    let id = a.id();
    a.ask(id, Ask::SaveAs);
    assert!(a.next_question(None).is_ok());
    a.ask(id, Ask::Error("later".into()));
    assert!(matches!(a.next_question(None), Err(None)));
    assert!(a.being_asked(id));
    a.answer(|_| {});
    assert!(!a.being_asked(id));
    assert!(matches!(a.next_question(None), Ok(Modal { ask: Ask::Error(s), .. }) if s == "later"));
}

pub struct App {
    pub hwnd: HWND,
    pub gfx: Gfx,
    pub dpi: f32,
    pub size: (u32, u32),
    /// Never empty.
    pub tabs: Vec<Tab>,
    /// Tab and content token for commands still waiting on a page after a successful cut.
    pub(crate) after_cut: Vec<(u64, u64)>,
    /// The tab on screen, which commands act on.
    pub active: usize,
    pub strip: Strip,
    /// For Ctrl+Tab.
    pub recent: Recent,
    /// Closed tabs that can be brought back.
    pub closed: Shelf<Gone>,
    pub recent_files: RecentFiles,
    pub journal: crate::session::Journal,
    pub window_request: Option<crate::separate::Request>,
    pub saves: Option<crate::file_actions::Saves>,
    /// The recent list as its menu last showed it.
    pub recent_shown: Vec<PathBuf>,
    /// Tabs being closed, or the program being left.
    pub round: Option<Round>,
    /// The tab in which text is being selected with the mouse.
    pub selecting: Option<u64>,
    pub blink: bool,
    pub focused: bool,
    /// A lasting notice. Shown whenever there is no message, so that opening a
    /// file cannot clear it away unread.
    pub kept: Option<String>,
    pub find_open: Option<bool>,
    pub match_case: bool,
    pub modals: VecDeque<Modal>,
    background: bool,
    pub requests: VecDeque<crate::instance::Batch>,
    pub front_requested: bool,
    /// The tab whose changes are being asked about in a dialog open now.
    asking: Option<u64>,
    /// What the list of failures waiting to be shown is made of, and since when.
    failed: Vec<(String, String)>,
    failed_total: usize,
    failed_since: Instant,
    pub quit: bool,
    /// The round that decided to quit, to be checked again right before doing so.
    pub leaving: Option<Closing>,
    pub frame_complete: bool,
    /// Frames in a row that could not be drawn.
    pub draw_failures: u32,
    pub(crate) painted: Option<crate::draw::Painted>,
    #[cfg(any(test, feature = "bench"))]
    pub body_reuses: u64,
    #[cfg(any(test, feature = "bench"))]
    pub strip_reuses: u64,
    #[cfg(any(test, feature = "bench"))]
    pub row_repaints: u64,
    #[cfg(any(test, feature = "bench"))]
    pub unchanged_refreshes: u64,
    #[cfg(feature = "bench")]
    pub stats: crate::bench::Stats,
    born: Instant,
}

// Test windows can go away without closing every tab. Their workers
// share a process with later tests and must not keep probing old paths.
#[cfg(test)]
impl Drop for App {
    fn drop(&mut self) {
        for tab in &self.tabs {
            crate::watch::unwatch(tab.id);
        }
    }
}

impl App {
    pub fn new(hwnd: HWND, dpi: f32) -> windows::core::Result<App> {
        let tab = Tab::new();
        let mut recent = Recent::default();
        recent.used(tab.id);
        crate::watch::focus(tab.id);
        Ok(App {
            hwnd,
            gfx: Gfx::new(hwnd, 15.0)?,
            dpi,
            size: (1, 1),
            tabs: vec![tab],
            after_cut: Vec::new(),
            active: 0,
            strip: Strip::default(),
            recent,
            closed: Default::default(),
            recent_files: Default::default(),
            journal: Default::default(),
            recent_shown: vec![],
            round: None,
            window_request: None,
            saves: None,
            selecting: None,
            blink: true,
            focused: true,
            kept: None,
            find_open: None,
            match_case: false,
            modals: VecDeque::new(),
            background: false,
            requests: VecDeque::new(),
            front_requested: false,
            asking: None,
            failed: vec![],
            failed_total: 0,
            failed_since: Instant::now(),
            quit: false,
            leaving: None,
            frame_complete: false,
            draw_failures: 0,
            painted: None,
            #[cfg(any(test, feature = "bench"))]
            body_reuses: 0,
            #[cfg(any(test, feature = "bench"))]
            strip_reuses: 0,
            #[cfg(any(test, feature = "bench"))]
            row_repaints: 0,
            #[cfg(any(test, feature = "bench"))]
            unchanged_refreshes: 0,
            #[cfg(feature = "bench")]
            stats: Default::default(),
            born: Instant::now(),
        })
    }

    // ---- Tabs ----------------------------------------------------------------------

    /// The smallest number no other unnamed tab has.
    pub fn free_number(&self, but: u64) -> u32 {
        let taken: std::collections::HashSet<u32> = self.tabs.iter().filter(|t| t.id != but && t.file().is_none() && t.buf.fixed.is_none()).map(|t| t.buf.untitled).collect();
        (1..).find(|n| !taken.contains(n)).unwrap_or(1)
    }
    /// An empty tab at the end of the row, not yet shown.
    pub fn add_tab(&mut self) -> u64 {
        let mut tab = Tab::new();
        tab.buf.untitled = self.free_number(tab.id);
        let id = tab.id;
        self.tabs.push(tab);
        self.recent.add(id);
        id
    }
    pub fn tab(&self) -> &Tab {
        &self.tabs[self.active]
    }
    pub fn tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }
    /// The number of the tab on screen.
    pub fn id(&self) -> u64 {
        self.tab().id
    }
    /// How many tabs are pinned; they are the first ones.
    pub fn pinned(&self) -> usize {
        self.tabs.iter().filter(|t| t.mark.pinned).count()
    }
    /// Where the tab with this number is, if it is still there.
    pub fn at(&self, tab: u64) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == tab)
    }
    #[cfg(test)]
    pub fn receive(&mut self, tab: u64, of: Version, f: impl FnOnce(&mut App, usize) + Send + 'static) {
        background::offer(background::Sources::default(), f, |reply| self.receive_reply(tab, of, reply));
    }
    /// A changed or closed tab discards its result without closing the
    /// last file handle on the screen thread.
    fn receive_reply<F>(&mut self, tab: u64, of: Version, reply: background::Reply<F>)
    where F: FnOnce(&mut App, usize) + Send + 'static {
        self.in_background(|a| {
            match a.at(tab).filter(|&i| a.tabs[i].is(of)) {
                Some(i) => {
                    reply.dispatch(|f| f(a, i));
                    a.trim_undo();
                }
                None => drop(reply),
            }
            a.count_lines();
            // A round may have been waiting for just this.
            a.advance();
        });
    }
    /// Runs `f`, marking what it asks as not asked for by hand.
    pub fn in_background(&mut self, f: impl FnOnce(&mut App)) {
        let before = std::mem::replace(&mut self.background, true);
        f(self);
        self.background = before;
    }
    /// Height of what lies above the text: the tabs, and the find bar when open.
    pub fn head(&self) -> f32 {
        self.strip.height() + if self.find_open.is_some() { FIND_H } else { 0.0 }
    }
    /// Brings the row of tabs up to date; cheap when nothing in it has changed.
    pub fn lay_strip(&mut self) {
        // Minimised: nothing to lay out, and the rows are kept for coming back.
        if self.size.0 == 0 && self.hwnd != Default::default() {
            return;
        }
        let dip = |v: u32| v as f32 * 96.0 / self.dpi;
        let find = if self.find_open.is_some() { FIND_H } else { 0.0 };
        let most = tabstrip::rows_for(dip(self.size.1) - find - STATUS_H, tabs::ROW);
        self.strip.update(&self.tabs, self.active, dip(self.size.0), most, &self.gfx);
        self.strip.follow(&self.tabs, 96.0 / self.dpi);
        self.strip.update_tip(&self.tabs, &self.gfx);
    }
    /// The view of tab `i`, ready to work.
    pub fn pane(&mut self, i: usize) -> Pane<'_> {
        let head = self.head();
        let Tab { id, buf, view, .. } = &mut self.tabs[i];
        let (gfx, blink, modals) = (&self.gfx, &mut self.blink, &mut self.modals);
        Pane {
            buf,
            view,
            tab: *id,
            gfx,
            hwnd: self.hwnd,
            dpi: self.dpi,
            size: self.size,
            head,
            blink,
            modals,
            after_cut: &mut self.after_cut,
            background: self.background,
            clicks: None,
        }
    }
    /// The one on screen.
    pub fn here(&mut self) -> Pane<'_> {
        self.pane(self.active)
    }
    pub fn push(&mut self, c: Cmd) {
        self.push_with_result(c);
    }
    /// The insertion outcome belongs to this command, even if earlier
    /// commands are processed or the pending text is rescued elsewhere.
    pub(crate) fn push_with_result(&mut self, c: Cmd) -> crate::edit::Insertion {
        use crate::edit::Insertion;
        // A touchpad may have accumulated less than one step. No command took place.
        if matches!(c, Cmd::Scroll(0)) {
            return Insertion::Rejected;
        }
        // Manual navigation changes the search origin, even without an edit.
        // A search selecting its own match calls Pane::submit directly.
        if matches!(c, Cmd::Move(..) | Cmd::Click { .. } | Cmd::Word(_) | Cmd::GotoLine(_) | Cmd::Select(..) | Cmd::SelectAll) {
            self.tab_mut().view.invalidate_find();
        }
        let b = &mut self.tab_mut().buf;
        b.location_ticket += 1;
        b.location_origin = None;
        b.location_pending = None;
        if b.path.is_some() {
            b.destination.at = None;
        }
        if b.state == State::Incomplete && matches!(c, Cmd::Insert(..) | Cmd::Paste(_)) {
            self.tab_mut().view.queue.push_back(c);
            self.rescue_typing(self.active);
            return Insertion::Queued;
        }
        let mut result = Insertion::Rejected;
        let input = self.here().submit_tracking(c, &mut result);
        if matches!(input, Input::Rescue)
            || (self.tab().buf.parked.is_some() && self.tab().buf.wanted().is_none() && !self.tab().buf.restoring()) {
            self.rescue_typing(self.active);
        }
        self.trim_undo();
        self.count_lines();
        result
    }
    pub fn pump(&mut self) {
        self.pump_after_cut();
        self.pump_copy();
        if !self.tab().view.queue.is_empty() {
            if matches!(self.here().drain(), Input::Rescue) {
                self.rescue_typing(self.active);
            }
            self.trim_undo();
            self.count_lines();
        }
    }
    pub fn ask(&mut self, tab: u64, ask: Ask) {
        self.modals.push_back(Modal { tab, ask, background: self.background });
    }
    /// Adds to the one list of files that could not be opened, until it has been shown.
    #[track_caller]
    pub fn open_failed(&mut self, file: String, why: String, code: Option<i32>) {
        crate::diagnostics::failure(crate::diagnostics::Stage::Open, code);
        let waiting = self.modals.iter().position(|m| m.tab == GATHERED);
        if waiting.is_none() {
            self.failed.clear();
            self.failed_total = 0;
            self.failed_since = Instant::now();
        }
        self.failed_total = self.failed_total.saturating_add(1);
        if self.failed.len() < LISTED {
            self.failed.push((file, why));
        }
        let ask = Ask::Error(list(&self.failed, self.failed_total));
        match waiting {
            Some(i) => {
                self.modals[i].ask = ask;
                // Only an entirely background batch waits for a pause.
                self.modals[i].background &= self.background;
            }
            None => self.ask(GATHERED, ask),
        }
    }
    /// Whether a question about this tab's changes is waiting or open.
    pub fn being_asked(&self, tab: u64) -> bool {
        self.asking == Some(tab) || self.modals.iter().any(|m| m.tab == tab && m.ask.about_changes())
    }
    /// Takes the first question that may be put now. A decision about
    /// unsaved changes remains outstanding until `answer`.
    /// Otherwise says how soon to look again, if any is waiting.
    pub fn next_question(&mut self, since_key: Option<Duration>) -> Result<Modal, Option<Duration>> {
        self.question_after(since_key, self.failed_since.elapsed())
    }

    pub(crate) fn question_after(&mut self, since_key: Option<Duration>, since_failure: Duration) -> Result<Modal, Option<Duration>> {
        if self.asking.is_some() {
            return Err(None);
        }
        // A prompt can move to another tab or take the IME's focus.
        // Leave it queued until the result or cancellation arrives.
        let composing = self.tab().view.comp.is_some();
        let opening = self.tabs.iter().any(|t| t.buf.wanted().is_some());
        let mut soonest: Option<Duration> = None;
        for i in 0..self.modals.len() {
            let m = &self.modals[i];
            let gathering = (opening && m.tab == GATHERED).then_some(since_failure);
            let waiting = Waiting { background: m.background || composing, since_key, composing, gathering };
            let wait = if self.quit && !composing { Duration::ZERO } else { timing::hold(waiting) };
            if wait.is_zero() {
                let Some(m) = self.modals.remove(i) else { break };
                if m.tab == GATHERED {
                    self.failed.clear();
                    self.failed_total = 0;
                }
                self.asking = m.ask.about_changes().then_some(m.tab);
                return Ok(m);
            }
            soonest = Some(soonest.map_or(wait, |s| s.min(wait)));
        }
        Err(soonest)
    }
    /// The dialog for the question taken last has closed, and `f` is what its answer
    /// does. The round goes on afterwards even if that failed on the spot: it may have
    /// held back a question of its own while this one stood.
    pub fn answer(&mut self, f: impl FnOnce(&mut App)) {
        self.asking = None;
        f(self);
        self.advance();
    }
    /// The tab a menu was opened over is the one its command is for. False if it has gone.
    pub fn aim(&mut self, tab: Option<u64>) -> bool {
        let Some(tab) = tab else { return true };
        let there = self.at(tab).is_some();
        if there {
            self.activate(tab);
        }
        there
    }
    /// Whether leaving now would lose something or cut a save short.
    pub fn unsaved(&self) -> bool {
        self.journal.manual_writing() || self.tabs.iter().any(|t| t.buf.doc.dirty() || !t.keeps_open().is_empty())
    }

    // ---- Window --------------------------------------------------------------------

    pub(crate) fn may_switch_card(&self, quiet: Duration, dragging: bool) -> bool {
        let view = &self.tab().view;
        !self.quit && card::idle(quiet, view.comp.is_some(), !view.queue.is_empty(), dragging)
    }

    /// Gets a target on the graphics card ready after the first frame, and moves to it
    /// once the person pauses. Returns (moved, something still under way).
    pub fn card_tick(&mut self, quiet: Duration, dragging: bool) -> (bool, bool) {
        // Not while the first file is still being opened, unless that takes long.
        let tab = &self.tabs[self.active];
        let shown = self.frame_complete && (tab.buf.opening == 0 || tab.buf.path.is_some());
        if !self.quit && (shown || self.born.elapsed() > Duration::from_secs(5)) {
            // Beside the card's preparation rather than before it, which would put off the
            // move to the card; that warm-up is off the screen's thread however long it takes.
            crate::font_files::start();
            self.gfx.prepare_card(self.size, self.dpi, Instant::now());
        }
        self.gfx.card.poll();
        let moved = self.may_switch_card(quiet, dragging) && self.gfx.card.ready() && {
            mark("換卡");
            self.gfx.switch(self.size)
        };
        (moved, self.gfx.card.waiting())
    }

    pub fn zoom(&mut self, d: f32) {
        let size = (self.gfx.font_size + d).clamp(8.0, 40.0);
        if self.gfx.set_font_size(size).is_ok() {
            for (i, t) in self.tabs.iter_mut().enumerate() {
                // Tabs behind keep their place instead of jumping to the caret.
                if i == self.active {
                    t.view.clear_texts();
                } else {
                    t.view.forget_texts();
                }
            }
        }
    }
}
