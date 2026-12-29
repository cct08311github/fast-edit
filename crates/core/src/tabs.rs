//! The order of tabs and what closing, switching and moving do to it. A tab is only a
//! number here, so all of it can be tested without a window.
use std::ops::Range;

/// Which tabs a close command is for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Which {
    One,
    All,
    Others,
    /// Every one that is not pinned.
    Unpinned,
    Left,
    Right,
    /// Those with nothing to save.
    Unchanged,
}

/// The tabs a close command names, seen from the tab at `at`.
pub fn chosen(which: Which, tabs: &[u64], at: usize, unchanged: impl Fn(u64) -> bool) -> Vec<u64> {
    let pick = |i: usize, t: u64| match which {
        Which::One => i == at,
        Which::All | Which::Unpinned => true,
        Which::Others => i != at,
        Which::Left => i < at,
        Which::Right => i > at,
        Which::Unchanged => unchanged(t),
    };
    tabs.iter().enumerate().filter(|&(i, &t)| pick(i, t)).map(|(_, &t)| t).collect()
}

/// Pinned tabs close only when asked for one by one.
pub fn spare_pinned(which: Which, gone: &mut Vec<u64>, pinned: impl Fn(u64) -> bool) {
    if which != Which::One {
        gone.retain(|&t| !pinned(t));
    }
}

/// How many colours a tab can be marked with.
pub const COLORS: u8 = 5;

/// What the person has put on a tab.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Mark {
    /// Kept before all the others.
    pub pinned: bool,
    /// 1 to `COLORS`; 0 is none.
    pub color: u8,
}

/// The places a tab may take among `len` tabs of which the first `pinned` are pinned:
/// pinned and other tabs never pass one another.
pub fn zone(is_pinned: bool, pinned: usize, len: usize) -> Range<usize> {
    if is_pinned { 0..pinned } else { pinned..len }
}

/// The tab to show once `gone` are removed, for someone who was on `home`: `home`
/// itself, else the first to its right that stays, else the first to its left.
pub fn survivor(tabs: &[u64], home: u64, gone: &[u64]) -> Option<u64> {
    let at = tabs.iter().position(|&t| t == home)?;
    let stays = |t: &&u64| !gone.contains(t);
    tabs[at..].iter().find(stays).or_else(|| tabs[..at].iter().rev().find(stays)).copied()
}

/// The next or previous place, going round at the ends.
pub fn neighbour(at: usize, len: usize, back: bool) -> usize {
    let len = len.max(1);
    (at + if back { len - 1 } else { 1 }) % len
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Shift {
    First,
    Last,
    Next,
    Prev,
}
/// Where a moved tab ends up. Moving stops at the ends.
pub fn moved(at: usize, len: usize, shift: Shift) -> usize {
    let last = len.saturating_sub(1);
    match shift {
        Shift::First => 0,
        Shift::Last => last,
        Shift::Next => (at + 1).min(last),
        Shift::Prev => at.saturating_sub(1),
    }
}

/// Tabs by how recently they were used, for switching with Ctrl+Tab. While Ctrl stays
/// down the order is left alone, so that each step goes one further back.
#[derive(Default)]
pub struct Recent {
    order: Vec<u64>,
    /// Place in `order` while switching.
    cycle: Option<usize>,
}

impl Recent {
    /// A tab that exists but has not been looked at yet.
    pub fn add(&mut self, tab: u64) {
        if !self.order.contains(&tab) {
            self.order.push(tab);
        }
    }
    /// The person went to this tab by other means than Ctrl+Tab.
    pub fn used(&mut self, tab: u64) {
        self.release();
        self.order.retain(|&t| t != tab);
        self.order.insert(0, tab);
    }
    pub fn remove(&mut self, tab: u64) {
        let Some(i) = self.order.iter().position(|&t| t == tab) else { return };
        self.order.remove(i);
        if let Some(c) = self.cycle {
            // The selected tab disappeared. The tab shifted into its slot
            // has not been seen, so release must not promote it.
            self.cycle = if i == c { None } else { Some(c - usize::from(i < c)) };
        }
    }
    /// One step of Ctrl+Tab; the tab to show.
    pub fn step(&mut self, back: bool) -> Option<u64> {
        if self.order.is_empty() {
            return None;
        }
        let at = neighbour(self.cycle.unwrap_or(0), self.order.len(), back);
        self.cycle = Some(at);
        Some(self.order[at])
    }
    /// Ctrl was let go: where the switching ended is now the latest.
    pub fn release(&mut self) {
        if let Some(c) = self.cycle.take().filter(|&c| c < self.order.len()) {
            let t = self.order.remove(c);
            self.order.insert(0, t);
        }
    }
    /// Release cold tabs in this order without changing the Ctrl+Tab cycle.
    pub fn oldest_first(&self) -> impl Iterator<Item = u64> + '_ {
        self.order.iter().rev().copied()
    }
    /// The most recently used tab other than `not`.
    pub fn previous(&self, not: u64) -> Option<u64> {
        self.order.iter().copied().find(|&t| t != not)
    }
}

/// What closing needs to know of a tab.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Facts {
    pub dirty: bool,
    pub saving: bool,
    /// Which content this is; an answer to drop changes holds for that content only.
    pub content: (u64, u64),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    /// Ask what to do with this tab's changes.
    Ask(u64),
    /// This tab is being saved; go on when that has ended.
    Wait(u64),
    /// Nothing can be lost any more.
    Done,
}

/// Closing some tabs, or leaving the program, as one round of questions. Nothing is
/// closed until every tab concerned is settled, so that cancelling leaves all of them.
#[derive(Default)]
pub struct Closing {
    /// `None` = every tab, those that appear meanwhile included: leaving the program.
    pub only: Option<Vec<u64>>,
    dropped: Vec<(u64, (u64, u64))>,
}

impl Closing {
    pub fn of(tabs: Vec<u64>) -> Closing {
        Closing { only: Some(tabs), dropped: vec![] }
    }
    pub fn quit() -> Closing {
        Closing::default()
    }
    pub fn is_quit(&self) -> bool {
        self.only.is_none()
    }
    pub fn covers(&self, tab: u64) -> bool {
        self.only.as_ref().is_none_or(|v| v.contains(&tab))
    }
    /// The answer was not to save.
    pub fn drop_changes(&mut self, tab: u64, content: (u64, u64)) {
        self.dropped.retain(|d| d.0 != tab);
        self.dropped.push((tab, content));
    }
    fn settled(&self, tab: u64, f: Facts) -> bool {
        !f.saving && (!f.dirty || self.dropped.contains(&(tab, f.content)))
    }
    /// Whether a question about this tab's changes is still open.
    pub fn asks(&self, tab: u64, f: Facts) -> bool {
        self.covers(tab) && !f.saving && !self.settled(tab, f)
    }
    /// What comes next, going through the tabs in their order.
    pub fn step(&self, tabs: impl IntoIterator<Item = (u64, Facts)>) -> Step {
        let open = tabs.into_iter().find(|&(t, f)| self.covers(t) && !self.settled(t, f));
        match open {
            Some((t, f)) if f.saving => Step::Wait(t),
            Some((t, _)) => Step::Ask(t),
            None => Step::Done,
        }
    }
}

/// Opening more files than this at once is asked about first.
pub const ASK_ABOVE: usize = 100;
