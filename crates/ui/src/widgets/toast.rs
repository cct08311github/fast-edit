use super::{Button, ButtonKind};
use crate::input::Event;
use crate::paint::{Font, Measure, Painter, Rect, Text};
use crate::theme::{HEIGHT, RADIUS, SPACE};
use std::time::{Duration, Instant};

/// How long a message stays, and how long one with an action does.
const SHORT: Duration = Duration::from_secs(4);
const LONG: Duration = Duration::from_secs(8);
const WIDEST: f32 = 480.0;

/// A short status message at the bottom of the window, with at most one action such as
/// undo. It never takes the focus, and stays while the pointer is on it. It keeps no
/// timer: the caller says what time it is, and wakes when [`Toast::wake`] says.
#[derive(Clone, Debug, Default)]
pub struct Toast {
    message: String,
    action: Option<Button>,
    /// When to go; `None` while nothing shows.
    until: Option<Instant>,
    rect: Rect,
    words: Rect,
    pointer: Option<(f32, f32)>,
}

impl Toast {
    /// Shows a message in place of any other. Call [`Toast::place`] after.
    pub fn show(&mut self, message: &str, action: Option<&str>, now: Instant) {
        self.message = message.into();
        self.action = action.map(|a| Button::new(a, ButtonKind::Normal));
        self.until = Some(now + self.stay());
    }

    fn stay(&self) -> Duration {
        if self.action.is_some() {
            LONG
        } else {
            SHORT
        }
    }

    /// Whether a message shows.
    pub fn is_open(&self) -> bool {
        self.until.is_some()
    }

    /// Takes it away.
    pub fn hide(&mut self) {
        (self.until, self.action) = (None, None);
    }

    /// Puts it at the bottom middle of `bounds`.
    pub fn place(&mut self, bounds: Rect, m: &dyn Measure) {
        self.place_at(bounds, m, Instant::now());
    }

    /// Like [`Toast::place`], using the same clock as [`Toast::tick`].
    pub fn place_at(&mut self, bounds: Rect, m: &dyn Measure, now: Instant) {
        let was = self.hovered();
        let pad = 3.0 * SPACE;
        let button = self.action.as_ref().map_or(0.0, |b| b.width(m));
        let gap = if button > 0.0 { pad } else { 0.0 };
        let widest = (bounds.w - 4.0 * SPACE).clamp(0.0, WIDEST);
        let words = m.measure(&self.message, Font::Body, None).0.ceil();
        let w = (words + button + gap + 2.0 * pad).min(widest);
        let h = (HEIGHT + 4.0 * SPACE).min(bounds.h);
        let x = bounds.x + ((bounds.w - w) / 2.0).floor();
        self.rect = Rect::new(x, (bounds.bottom() - h - 4.0 * SPACE).max(bounds.y), w, h);
        let button = button.min((w - 2.0 * pad).max(0.0));
        if let Some(b) = &mut self.action {
            b.rect = Rect::new(self.rect.right() - pad - button, self.rect.y + 2.0 * SPACE, button, h - 4.0 * SPACE);
            if let Some((x, y)) = self.pointer {
                b.event(&Event::Move(x, y));
            }
        }
        self.words = Rect::new(x + pad, self.rect.y, w - 2.0 * pad - button - gap, h);
        if self.is_open() && was && !self.hovered() {
            self.until = Some(now + self.stay());
        }
    }

    /// Where it is.
    pub fn rect(&self) -> Rect {
        self.rect
    }

    fn hovered(&self) -> bool {
        self.pointer.is_some_and(|(x, y)| self.rect.contains(x, y))
    }

    /// Follows the mouse. Returns true when the action is clicked, which also closes
    /// the message. Keys are not taken: offer the action's shortcut yourself.
    pub fn event(&mut self, event: &Event, now: Instant) -> bool {
        let was = self.hovered();
        match *event {
            Event::Move(x, y) | Event::Down(x, y) | Event::Up(x, y) | Event::DoubleClick(x, y) => {
                self.pointer = Some((x, y));
            }
            Event::Leave => self.pointer = None,
            _ => {}
        }
        if !self.is_open() || matches!(event, Event::Key(_)) {
            return false;
        }
        // Time starts again once the pointer has gone.
        if was && !self.hovered() {
            self.until = Some(now + self.stay());
        }
        let picked = self.action.as_mut().is_some_and(|b| b.event(event));
        if picked {
            self.hide();
        }
        picked
    }

    /// Closes it if its time is up; true if it did.
    pub fn tick(&mut self, now: Instant) -> bool {
        let due = !self.hovered() && self.until.is_some_and(|at| now >= at);
        if due {
            self.hide();
        }
        due
    }

    /// When to call [`Toast::tick`] next.
    pub fn wake(&self) -> Option<Instant> {
        self.until.filter(|_| !self.hovered())
    }

    /// Draws it.
    pub fn paint(&self, p: &mut Painter) {
        if !self.is_open() || self.rect.w <= 0.0 || self.rect.h <= 0.0 {
            return;
        }
        let t = p.theme;
        p.clip(self.rect, |p| {
            p.fill(self.rect, RADIUS, t.surface);
            p.frame(self.rect, RADIUS, 1.0, t.border);
            p.text(Text::new(self.words, &self.message, Font::Body, t.text));
            if let Some(b) = self.action.as_ref().filter(|b| b.rect.w > 0.0 && b.rect.h > 0.0) {
                b.paint(p);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixed;
    impl Measure for Fixed {
        fn measure(&self, s: &str, f: Font, _: Option<f32>) -> (f32, f32) {
            (s.chars().count() as f32 * f.size(), f.line())
        }
    }
    const BOUNDS: Rect = Rect { x: 0.0, y: 0.0, w: 800.0, h: 600.0 };

    #[test]
    fn goes_after_its_time_but_not_under_the_pointer() {
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let mut t = Toast::default();
        assert!(!t.is_open() && !t.tick(at(9)) && !t.event(&Event::Move(0.0, 0.0), at(0)));
        t.show("已儲存", None, at(0));
        assert_eq!(t.wake(), Some(at(4)));
        assert!(!t.tick(at(3)) && t.tick(at(4)) && !t.is_open());
        t.show("已刪除", Some("復原"), at(0));
        t.place(BOUNDS, &Fixed);
        let r = t.rect();
        t.event(&Event::Move(r.x + 1.0, r.y + 1.0), at(7));
        assert!(!t.tick(at(100)) && t.wake().is_none());
        t.event(&Event::Leave, at(100));
        assert!(!t.tick(at(107)) && t.tick(at(108)));
    }

    #[test]
    fn a_replacement_and_a_resize_follow_the_stationary_pointer() {
        let now = Instant::now();
        let mut t = Toast::default();
        t.show("已儲存", None, now);
        t.place(BOUNDS, &Fixed);
        t.event(&Event::Move(400.0, t.rect().y + 1.0), now);
        t.show("已刪除", Some("復原"), now);
        t.place(BOUNDS, &Fixed);
        assert!(!t.tick(now + LONG) && t.wake().is_none());
        t.place(Rect { w: 300.0, ..BOUNDS }, &Fixed);
        assert!(t.wake().is_some());
        t.place(BOUNDS, &Fixed);
        assert!(t.wake().is_none());
        t.event(&Event::Leave, now + LONG);
        t.place(BOUNDS, &Fixed);
        assert!(t.tick(now + LONG + LONG));
    }

    #[test]
    fn a_resize_that_moves_the_toast_away_starts_a_full_new_timeout() {
        let now = Instant::now();
        for (action, duration) in [(Some("復原"), LONG), (None, SHORT)] {
            let mut t = Toast::default();
            t.show("已刪除", action, now);
            t.place(BOUNDS, &Fixed);
            t.event(&Event::Move(400.0, t.rect().y + 1.0), now);
            let later = now + LONG + SHORT;
            assert!(!t.tick(later));
            let small = Rect { w: 300.0, ..BOUNDS };
            t.place_at(small, &Fixed, later);
            assert_eq!(t.wake(), Some(later + duration));
            t.place_at(small, &Fixed, later + Duration::from_secs(1));
            assert!(!t.tick(later + duration - Duration::from_millis(1)));
            assert!(t.tick(later + duration));
            t.place(BOUNDS, &Fixed);
            assert!(!t.is_open());
        }
    }

    #[test]
    fn the_action_is_clicked_once() {
        let now = Instant::now();
        let mut t = Toast::default();
        t.show("已刪除", Some("復原"), now);
        t.place(BOUNDS, &Fixed);
        let r = t.action.as_ref().unwrap().rect;
        assert!(t.rect().contains(r.x, r.y) && t.rect().bottom() <= 600.0);
        assert!(!t.event(&Event::Key(crate::input::Key::Enter), now));
        assert!(!t.event(&Event::Down(r.x + 1.0, r.y + 1.0), now));
        assert!(t.event(&Event::Up(r.x + 1.0, r.y + 1.0), now));
        assert!(!t.is_open());
        assert!(!t.event(&Event::Up(r.x + 1.0, r.y + 1.0), now));
        t.show(&"很長".repeat(500), Some("復原"), now);
        for w in [0.0, 10.0, 100.0] {
            t.place(Rect::new(0.0, 0.0, w, 10.0), &Fixed);
            assert!(t.rect().w <= w && t.rect().bottom() <= 10.0);
            let button = t.action.as_ref().unwrap().rect;
            assert!(button.h == 0.0 || button.bottom() <= t.rect().bottom());
        }
    }
}
