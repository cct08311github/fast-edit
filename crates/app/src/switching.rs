//! Which tab is on screen, and the order of the tabs.
use crate::app::App;
use crate::background;
use crate::watch;
use fastedit_core::tabs::{moved, neighbour, Shift};
use std::sync::atomic::Ordering;

impl App {
    /// Shows a tab because the person asked for it.
    pub fn activate(&mut self, tab: u64) {
        let Some(i) = self.at(tab) else { return };
        self.recent.used(tab);
        self.bring(i);
    }

    fn bring(&mut self, i: usize) {
        if i == self.active {
            return;
        }
        self.put_away();
        self.active = i;
        self.shown();
    }

    /// What a tab gives up when it goes behind. Position, selection and undo stay.
    pub fn put_away(&mut self) {
        let view = &mut self.tabs[self.active].view;
        view.find_cancel.store(true, Ordering::Relaxed);
        // A search that was cut short has no result to name.
        if view.find_note.ends_with('…') {
            view.find_note.clear();
        }
        view.comp = None;
        view.rows.clear();
        view.drop_layouts();
    }

    /// Settles in the tab that has just come to the screen.
    pub fn shown(&mut self) {
        self.blink = true;
        self.selecting = None;
        watch::focus(self.id());
        background::first(self.id());
        self.pump();
    }

    /// One step of Ctrl+Tab.
    pub fn cycle(&mut self, back: bool) {
        if let Some(i) = self.recent.step(back).and_then(|t| self.at(t)) {
            self.bring(i);
        }
    }

    pub fn step(&mut self, back: bool) {
        let i = neighbour(self.active, self.tabs.len(), back);
        self.activate(self.tabs[i].id);
    }

    /// The tab at a place in the row, if there is one.
    pub fn activate_at(&mut self, i: usize) {
        if let Some(t) = self.tabs.get(i) {
            self.activate(t.id);
        }
    }

    pub fn activate_end(&mut self, last: bool) {
        self.activate_at(if last { self.tabs.len() - 1 } else { 0 });
    }

    pub fn move_tab(&mut self, shift: Shift) {
        let to = moved(self.active, self.tabs.len(), shift);
        let tab = self.tabs.remove(self.active);
        self.tabs.insert(to, tab);
        self.active = to;
    }

    pub fn new_tab(&mut self) {
        let tab = self.add_tab();
        self.activate(tab);
    }
}

#[cfg(test)]
mod tests {
    use crate::app::App;
    use windows::Win32::Foundation::HWND;

    #[test]
    fn ctrl_tab_follows_use_and_keeps_its_order_while_held() {
        let mut a = App::new(HWND::default(), 96.0).unwrap();
        let first = a.id();
        a.new_tab();
        let second = a.id();
        a.new_tab();
        let third = a.id();
        a.cycle(false);
        a.cycle(false);
        assert_eq!(a.id(), first);
        a.recent.release();
        a.cycle(false);
        assert_eq!(a.id(), third);
        a.recent.release();
        a.cycle(false);
        assert_eq!(a.id(), first);
        a.recent.release();
        a.close(fastedit_core::tabs::Which::One);
        assert!(a.at(first).is_none());
        a.activate(second);
        a.cycle(false);
        assert_eq!(a.id(), third);
    }

    #[test]
    fn a_tab_behind_gives_up_its_layouts_and_keeps_its_place() {
        let mut a = App::new(HWND::default(), 96.0).unwrap();
        let first = a.id();
        a.here().push(crate::edit::Cmd::Insert("abc\n".into(), fastedit_core::EditKind::Single));
        assert!(a.here().row(0).is_some());
        a.new_tab();
        a.activate(first);
        assert_eq!(a.tab().view.selection(), (5, 5));
        a.new_tab();
        assert!(a.tabs[0].view.rows.is_empty() && a.tabs[0].buf.doc.dirty());
    }
}
