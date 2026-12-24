use super::{Button, ButtonKind};
use crate::input::Event;
use crate::paint::{Font, Measure, Painter, Rect, Text};
use crate::theme::{CONTROL, CORNER, GAP};
use std::time::{Duration, Instant};

/// How long a message stays, and how long one with an action does.
const SHORT: Duration = Duration::from_secs(4);
const LONG: Duration = Duration::from_secs(8);
const LONGEST: Duration = Duration::from_secs(365 * 24 * 60 * 60);
const WIDEST: f32 = 480.0;

/// A short status message at the bottom of the window, with at most one action such as
/// undo. It never takes the focus, and stays while the pointer is on it. It keeps no
/// timer: the caller says what time it is, and wakes when [`Toast::wake`] says.
#[derive(Clone, Default)]
pub struct Toast {
    message: String,
    action: Option<Button>,
    /// When to go; `None` while nothing shows.
    until: Option<Instant>,
    rect: Rect,
    words: Rect,
    hover: bool,
    /// The message must not be remembered.
    secret: bool,
    /// The caller's times in place of [`SHORT`] and [`LONG`].
    stay: Option<(Duration, Duration)>,
}

/// The words stay out: they may be someone's.
impl std::fmt::Debug for Toast {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("Toast").field("open", &self.until.is_some()).field("rect", &self.rect).finish_non_exhaustive()
    }
}

impl Toast {
    /// The same for a message that holds something secret, which the renderer then
    /// does not remember. The words of the action are not protected.
    pub fn show_sensitive(&mut self, message: &str, action: Option<&str>, now: Instant) {
        self.show(message, action, now);
        self.secret = true;
    }

    /// Shows a message in place of any other. Call [`Toast::place`] after.
    pub fn show(&mut self, message: &str, action: Option<&str>, now: Instant) {
        self.secret = false;
        self.message = message.into();
        self.action = action.map(|a| Button::new(a, ButtonKind::Normal));
        self.hover = false;
        self.until = now.checked_add(self.stay());
    }

    /// Sets how long a message stays, and how long one with an action, from the next
    /// message on. Four and eight seconds if never set.
    pub fn set_stay(&mut self, plain: Duration, with_action: Duration) {
        self.stay = Some((plain, with_action));
    }

    fn stay(&self) -> Duration {
        let (plain, with_action) = self.stay.unwrap_or((SHORT, LONG));
        // A time too far to add to the clock would hide the message at once.
        let wanted = if self.action.is_some() { with_action } else { plain };
        wanted.min(LONGEST)
    }

    /// Takes the action from the keyboard, as for the shortcut that offers it: true if
    /// there was one, which also closes the message. [`Toast::hide`] closes it without.
    pub fn take_action(&mut self) -> bool {
        let taken = self.action.is_some();
        if taken {
            self.hide();
        }
        taken
    }

    /// Whether a message shows.
    pub fn is_open(&self) -> bool {
        self.until.is_some()
    }

    /// Takes it away and lets go of its words.
    pub fn hide(&mut self) {
        (self.until, self.action, self.hover) = (None, None, false);
        self.message = String::new();
    }

    /// Puts it at the bottom middle of `bounds`.
    pub fn place(&mut self, bounds: Rect, m: &dyn Measure) {
        let pad = 3.0 * GAP;
        let button = self.action.as_ref().map_or(0.0, |b| b.width(m));
        let gap = if button > 0.0 { pad } else { 0.0 };
        let widest = (bounds.w - 4.0 * GAP).clamp(0.0, WIDEST);
        let measured = match self.secret {
            true => m.measure_sensitive(&self.message, Font::Body, None),
            false => m.measure(&self.message, Font::Body, None),
        };
        let words = measured.0.ceil();
        let w = (words + button + gap + 2.0 * pad).min(widest);
        let h = CONTROL + 4.0 * GAP;
        let x = bounds.x + ((bounds.w - w) / 2.0).floor();
        self.rect = Rect::new(x, (bounds.bottom() - h - 4.0 * GAP).max(bounds.y), w, h);
        let button = button.min((w - 2.0 * pad).max(0.0));
        if let Some(b) = &mut self.action {
            b.rect = Rect::new(self.rect.right() - pad - button, self.rect.y + 2.0 * GAP, button, CONTROL);
        }
        self.words = Rect::new(x + pad, self.rect.y, w - 2.0 * pad - button - gap, h);
    }

    /// Where it is.
    pub fn rect(&self) -> Rect {
        self.rect
    }

    /// Follows the mouse. Returns true when the action is clicked, which also closes
    /// the message. Keys are not taken: see [`Toast::take_action`].
    pub fn event(&mut self, event: &Event, now: Instant) -> bool {
        if !self.is_open() || matches!(event, Event::Key(_)) || !event.is_finite() {
            return false;
        }
        let was = self.hover;
        match *event {
            Event::Move(x, y) | Event::Down(x, y) | Event::Up(x, y) => self.hover = self.rect.contains(x, y),
            Event::Leave => self.hover = false,
            _ => {}
        }
        // Time starts again once the pointer has gone.
        if was && !self.hover {
            self.until = now.checked_add(self.stay());
        }
        let picked = self.action.as_mut().is_some_and(|b| b.event(event));
        if picked {
            self.hide();
        }
        picked
    }

    /// Closes it if its time is up; true if it did.
    pub fn tick(&mut self, now: Instant) -> bool {
        let due = !self.hover && self.until.is_some_and(|at| now >= at);
        if due {
            self.hide();
        }
        due
    }

    /// When to call [`Toast::tick`] next: `now` if its time is already up.
    pub fn wake(&self, now: Instant) -> Option<Instant> {
        self.until.filter(|_| !self.hover).map(|at| at.max(now))
    }

    /// Draws it.
    pub fn paint(&self, p: &mut Painter) {
        if !self.is_open() {
            return;
        }
        let t = p.theme;
        p.fill(self.rect, CORNER, t.surface);
        p.frame(self.rect, CORNER, 1.0, t.border);
        let words = Text::new(self.words, &self.message, Font::Body, t.text);
        p.text(if self.secret { words.sensitive() } else { words });
        if let Some(b) = &self.action {
            b.paint(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::Fake;

    const BOUNDS: Rect = Rect { x: 0.0, y: 0.0, w: 800.0, h: 600.0 };

    #[test]
    fn goes_after_its_time_but_not_under_the_pointer() {
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let mut t = Toast::default();
        assert!(!t.is_open() && !t.tick(at(9)) && !t.event(&Event::Move(0.0, 0.0), at(0)));
        t.show("已儲存", None, at(0));
        assert_eq!((t.wake(at(0)), t.wake(at(9))), (Some(at(4)), Some(at(9))));
        assert!(!t.tick(at(3)) && t.tick(at(4)) && !t.is_open());
        t.show("已刪除", Some("復原"), at(0));
        t.place(BOUNDS, &Fake);
        let r = t.rect();
        t.event(&Event::Move(r.x + 1.0, r.y + 1.0), at(7));
        assert!(!t.tick(at(100)) && t.wake(at(100)).is_none());
        t.event(&Event::Leave, at(100));
        assert!(!t.tick(at(107)) && t.tick(at(108)));
    }

    #[test]
    fn the_action_is_clicked_once() {
        let now = Instant::now();
        let mut t = Toast::default();
        t.show("已刪除", Some("復原"), now);
        t.place(BOUNDS, &Fake);
        let r = t.action.as_ref().unwrap().rect;
        assert!(t.rect().contains(r.x, r.y) && t.rect().bottom() <= 600.0);
        assert!(!t.event(&Event::Key(crate::input::Key::Enter), now));
        assert!(!t.event(&Event::Down(r.x + 1.0, r.y + 1.0), now));
        assert!(t.event(&Event::Up(r.x + 1.0, r.y + 1.0), now));
        assert!(!t.is_open());
        assert!(!t.event(&Event::Up(r.x + 1.0, r.y + 1.0), now));
        t.show(&"很長".repeat(500), Some("復原"), now);
        for w in [0.0, 10.0, 100.0] {
            t.place(Rect::new(0.0, 0.0, w, 10.0), &Fake);
            assert!(t.rect().w <= w);
        }
    }

    #[test]
    fn times_keys_and_letting_go() {
        let now = Instant::now();
        let mut t = Toast::default();
        t.set_stay(Duration::from_secs(20), Duration::from_secs(40));
        t.show("已儲存", None, now);
        assert_eq!(t.wake(now), Some(now + Duration::from_secs(20)));
        assert!(!t.take_action() && t.is_open());
        t.show("已刪除", Some("復原"), now);
        assert_eq!(t.wake(now), Some(now + Duration::from_secs(40)));
        assert!(t.take_action() && !t.is_open() && !t.take_action());
        t.show("帳號已複製", None, now);
        t.hide();
        assert!(t.message.is_empty() && t.message.capacity() == 0);
        // Forever is not a panic.
        t.set_stay(Duration::MAX, Duration::MAX);
        t.show("一直", None, now);
    }

    #[test]
    fn staying_for_good_still_shows() {
        let now = Instant::now();
        let mut t = Toast::default();
        t.set_stay(Duration::MAX, Duration::MAX);
        t.show("一直", None, now);
        assert!(t.is_open() && !t.tick(now + Duration::from_secs(3600)));
    }
}
