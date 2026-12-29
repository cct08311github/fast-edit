//! Which tab is on screen, and the order of the tabs.
use crate::app::App;
use crate::background;
use crate::tab::Tab;
use crate::watch;
use fastedit_core::tabs::{moved, neighbour, zone, Shift, COLORS};
use fastedit_core::tabstrip::{dropped, menu_text};
use std::sync::atomic::Ordering;

/// Characters of a path in the list of all tabs.
const LISTED_WIDTH: usize = 90;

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
        self.resume_file();
        self.trim_files();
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
        let zone = zone(self.tab().mark.pinned, self.pinned(), self.tabs.len());
        let to = zone.start + moved(self.active - zone.start, zone.len(), shift);
        self.move_to(self.active, to);
    }

    /// Takes the tab at `from` to `to`; the one on screen stays on screen.
    fn move_to(&mut self, from: usize, to: usize) {
        let shown = self.id();
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        self.active = self.at(shown).unwrap_or(0);
    }

    /// Several rows of tabs, or one that scrolls.
    pub fn toggle_rows(&mut self) {
        self.strip.set_single(!self.strip.single);
    }

    /// The list of all tabs: which, what it says, and whether it is the one on screen.
    pub fn tab_list(&self) -> Vec<(u64, String, bool)> {
        let text = |t: &Tab| {
            let dirty = if t.buf.doc.dirty() { "* " } else { "" };
            let pinned = if t.mark.pinned { "（釘選）" } else { "" };
            format!("{dirty}{}{pinned}", menu_text(&t.full_name(), LISTED_WIDTH))
        };
        self.tabs.iter().enumerate().map(|(i, t)| (t.id, text(t), i == self.active)).collect()
    }

    /// Puts a dragged tab into the gap before the tab at `gap`, without letting it pass
    /// between the pinned and the others.
    pub fn drop_tab(&mut self, tab: u64, gap: usize) {
        let Some(from) = self.at(tab) else { return };
        let zone = zone(self.tabs[from].mark.pinned, self.pinned(), self.tabs.len());
        self.move_to(from, dropped(from, gap.clamp(zone.start, zone.end)));
    }

    /// Pins a tab after the pinned ones, or lets it go before all the others.
    pub fn toggle_pin(&mut self, tab: u64) {
        let Some(from) = self.at(tab) else { return };
        let pinned = !self.tabs[from].mark.pinned;
        self.tabs[from].mark.pinned = pinned;
        // Either way it ends up where the pinned ones meet the rest.
        let to = self.pinned() - pinned as usize;
        self.move_to(from, to);
    }

    /// Marks the tab on screen with a colour, or with 0 takes it off.
    pub fn set_color(&mut self, color: u8) {
        self.tab_mut().mark.color = color.min(COLORS);
    }

    pub fn new_tab(&mut self) {
        if !self.room().take(true, std::path::Path::new("")) {
            return self.refuse_full();
        }
        let tab = self.add_tab();
        self.activate(tab);
    }
}

#[cfg(test)]
mod tests {
    use crate::app::App;
    use fastedit_core::tabs::Shift;
    use windows::Win32::Foundation::HWND;

    fn ids(a: &App) -> Vec<u64> {
        a.tabs.iter().map(|t| t.id).collect()
    }

    #[test]
    fn pinned_tabs_stay_first_and_moving_does_not_cross_over() {
        let mut a = App::new(HWND::default(), 96.0).unwrap();
        for _ in 1..4 {
            a.add_tab();
        }
        let t = ids(&a);
        a.activate(t[2]);
        a.toggle_pin(t[2]);
        assert_eq!((ids(&a), a.id(), a.pinned()), (vec![t[2], t[0], t[1], t[3]], t[2], 1));
        a.toggle_pin(t[3]);
        assert_eq!((ids(&a), a.id()), (vec![t[2], t[3], t[0], t[1]], t[2]));
        a.move_tab(Shift::Last);
        assert_eq!((ids(&a), a.active), (vec![t[3], t[2], t[0], t[1]], 1));
        a.move_tab(Shift::Next);
        assert_eq!(ids(&a), [t[3], t[2], t[0], t[1]]);
        a.activate(t[1]);
        a.move_tab(Shift::First);
        assert_eq!((ids(&a), a.active), (vec![t[3], t[2], t[1], t[0]], 2));
        // Unpinned, it goes to the head of the others.
        a.toggle_pin(t[3]);
        assert_eq!((ids(&a), a.pinned()), (vec![t[2], t[3], t[1], t[0]], 1));
    }

    #[test]
    fn dragging_clamps_both_zones_without_changing_the_active_tab() {
        let mut a = App::new(HWND::default(), 96.0).unwrap();
        for _ in 1..4 {
            a.add_tab();
        }
        let t = ids(&a);
        a.toggle_pin(t[0]);
        a.toggle_pin(t[1]);
        a.activate(t[2]);
        a.drop_tab(t[0], usize::MAX);
        a.drop_tab(t[3], 0);
        assert_eq!(ids(&a), [t[1], t[0], t[3], t[2]]);
        assert_eq!((a.id(), a.pinned()), (t[2], 2));
        a.drop_tab(t[2], 0);
        assert_eq!((ids(&a), a.active), (vec![t[1], t[0], t[2], t[3]], 2));
        a.drop_tab(u64::MAX, 0);
        assert_eq!(a.id(), t[2]);
    }

    #[test]
    fn reverse_cycle_wraps_and_the_tab_list_escapes_accelerators() {
        let mut a = App::new(HWND::default(), 96.0).unwrap();
        a.new_tab();
        a.new_tab();
        let t = ids(&a);
        a.tabs[0].buf.path = Some(r"C:\test\a&b.txt".into());
        a.cycle(true);
        assert_eq!(a.id(), t[0]);
        let list = a.tab_list();
        assert_eq!(list.iter().filter(|(_, _, selected)| *selected).count(), 1);
        assert!(list[0].1.contains("a&&b.txt") && list[0].2);
        a.cycle(true);
        assert_eq!(a.id(), t[1]);
        a.cycle(false);
        assert_eq!(a.id(), t[0]);
        a.recent.release();
        a.cycle(true);
        assert_eq!(a.id(), t[1]);
    }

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
