//! Dragging a tab, from the button going down to the drop. Every way out other than
//! letting go over the tabs leaves the order as it was.

#[derive(Clone, Copy, Debug)]
struct Held {
    tab: u64,
    /// Where the button went down, and where the pointer is, in pixels.
    from: (i32, i32),
    at: (i32, i32),
    moving: bool,
}

#[derive(Default, Debug)]
pub struct Drag(Option<Held>);

impl Drag {
    /// The button went down on a tab. Nothing is dragged until the pointer has gone far
    /// enough.
    pub fn press(&mut self, tab: u64, at: (i32, i32)) {
        self.0 = Some(Held { tab, from: at, at, moving: false });
    }
    /// The pointer is at `at`; `slack` is how far it may wander in a click, each way.
    /// True while a tab is being dragged.
    pub fn motion(&mut self, at: (i32, i32), slack: (i32, i32)) -> bool {
        let Some(h) = &mut self.0 else { return false };
        h.at = at;
        h.moving |= (at.0 - h.from.0).abs() > slack.0 || (at.1 - h.from.1).abs() > slack.1;
        h.moving
    }
    /// The tab being dragged and where the pointer is.
    pub fn dragging(&self) -> Option<(u64, (i32, i32))> {
        self.0.filter(|h| h.moving).map(|h| (h.tab, h.at))
    }
    /// The button was let go: the tab to drop, if one was being dragged.
    pub fn release(&mut self) -> Option<u64> {
        self.0.take().filter(|h| h.moving).map(|h| h.tab)
    }
    /// Gives it up. True if a tab was being dragged, not merely held.
    pub fn cancel(&mut self) -> bool {
        self.release().is_some()
    }
    /// Gives it up if the tab is no longer there.
    pub fn check(&mut self, there: impl Fn(u64) -> bool) {
        if self.0.is_some_and(|h| !there(h.tab)) {
            self.0 = None;
        }
    }
}
