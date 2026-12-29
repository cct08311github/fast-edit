use crate::paint::{Font, Painter, Rect, Text};
use crate::theme::{RADIUS, SPACE};
use std::time::{Duration, Instant};

/// How long the pointer rests before a tooltip shows.
const DELAY: Duration = Duration::from_millis(500);
/// The widest a tooltip gets.
const WIDEST: f32 = 320.0;

/// A note that shows by what the pointer rests on. It keeps no timer: the caller says
/// what time it is, and wakes when [`Tooltip::wake`] says.
#[derive(Clone, Debug, Default)]
pub struct Tooltip {
    /// Anchor, words and when to show.
    target: Option<(Rect, String, Instant)>,
    suppressed: bool,
}

impl Tooltip {
    /// Says what the pointer is over now, `None` for nothing that has a note. Moving
    /// within one anchor or changing its words keeps the original delay. Send
    /// `None` between distinct targets that occupy the same rectangle.
    pub fn over(&mut self, target: Option<(Rect, &str)>, now: Instant) {
        if let (Some((r, words, _)), Some((anchor, text))) = (&mut self.target, target) {
            if *r == anchor {
                if words != text {
                    text.clone_into(words);
                }
                return;
            }
        }
        self.suppressed = false;
        self.target = target.filter(|t| !t.1.is_empty()).map(|(r, s)| (r, s.into(), now + DELAY));
    }

    /// Takes it away, as on a click or a key, until the pointer changes targets.
    pub fn hide(&mut self) {
        self.suppressed = true;
    }

    /// Whether it shows at this time.
    pub fn visible(&self, now: Instant) -> bool {
        !self.suppressed && self.target.as_ref().is_some_and(|(_, words, at)| !words.is_empty() && now >= *at)
    }

    /// When to draw again for it to appear.
    pub fn wake(&self, now: Instant) -> Option<Instant> {
        let (_, words, at) = self.target.as_ref()?;
        (!self.suppressed && !words.is_empty() && *at > now).then_some(*at)
    }

    /// Draws it below the target, or above if there is no room, always inside `bounds`.
    pub fn paint(&self, p: &mut Painter, bounds: Rect, now: Instant) {
        let Some((anchor, text, _)) = self.target.as_ref().filter(|_| self.visible(now)) else { return };
        let bounds = p.inside(bounds);
        if !bounds.valid() || bounds.w <= 4.0 * SPACE || bounds.h <= 2.0 * SPACE {
            return;
        }
        let t = p.theme;
        let room = (bounds.w - 4.0 * SPACE).min(WIDEST);
        let (tw, th) = p.measure(text, Font::Small, Some(room));
        let w = tw.ceil().min(room) + 4.0 * SPACE;
        let h = (th.ceil() + 2.0 * SPACE).min(bounds.h);
        let x = anchor.x.min(bounds.right() - w).max(bounds.x);
        let below = anchor.bottom() + SPACE;
        let above = anchor.y - SPACE - h;
        let y = if below + h <= bounds.bottom() { below } else { above.min(bounds.bottom() - h) };
        let y = y.max(bounds.y);
        let r = Rect::new(x, y, w, h);
        p.fill(r, RADIUS, t.tip);
        // In high contrast the fill is the window's own.
        if t.tip == t.bg {
            p.frame(r, RADIUS, 1.0, t.on_tip);
        }
        let words = Rect::new(r.x + 2.0 * SPACE, r.y + SPACE, w - 4.0 * SPACE, h - 2.0 * SPACE);
        p.text(Text::new(words, text, Font::Small, t.on_tip).wrapped());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_the_tip_and_its_text_stay_within_the_window() {
        use crate::paint::{Measure, Shape};
        use crate::theme::LIGHT;

        struct Fixed;
        impl Measure for Fixed {
            fn measure(&self, _: &str, font: Font, _: Option<f32>) -> (f32, f32) {
                (50.0, font.line())
            }
        }
        let start = Instant::now();
        for (scale, x0, y0, w, h) in [
            (1.0, 12.0, 8.0, 180.0, 100.0),
            (1.0, 12.0, 8.0, 32.0, 16.0),
            (1.0, 12.0, 8.0, 2.0, 1.0),
            (1.0, 12.0, 8.0, 0.0, 0.0),
            (1.25, 12.1, 8.1, 160.4, 80.4),
            (1.5, 12.3, 8.1, 32.2, 16.2),
        ] {
            let bounds = Rect::new(x0, y0, w, h);
            for (x, y) in [(-50.0, -60.0), (240.0, 400.0), (180.0, 88.0), (36.0, 12.0)] {
                let mut tip = Tooltip::default();
                let anchor = Rect::new(x, y, 16.0, 16.0);
                tip.over(Some((anchor, "提示")), start);
                let mut p = Painter::new(LIGHT, scale, &Fixed);
                tip.paint(&mut p, bounds, start + DELAY);
                let shapes = p.finish();
                if w == 180.0 {
                    let Shape::Fill { rect, .. } = &shapes[0] else { panic!("no tooltip") };
                    if y == 88.0 {
                        assert_eq!(rect.bottom(), y - SPACE);
                        assert_eq!(rect.right(), bounds.right());
                    } else if y == 12.0 {
                        assert_eq!(rect.y, anchor.bottom() + SPACE);
                    }
                }
                for shape in shapes {
                    let r = match shape {
                        Shape::Fill { rect, .. } | Shape::Frame { rect, .. } => rect,
                        Shape::Text(t) => t.rect,
                        _ => panic!("unexpected shape"),
                    };
                    assert!(r.x >= bounds.x && r.y >= bounds.y, "{r:?}");
                    assert!(r.right() <= bounds.right() && r.bottom() <= bounds.bottom(), "{r:?}");
                }
            }
        }
    }

    #[test]
    fn changing_the_words_preserves_the_delay_and_click_suppression() {
        let r = Rect::new(5.0, 8.0, 100.0, 28.0);
        let start = Instant::now();
        let mut tip = Tooltip::default();
        for (ms, text) in [(0, "10%"), (200, "20%"), (400, "30%")] {
            let now = start + Duration::from_millis(ms);
            tip.over(Some((r, text)), now);
            assert_eq!(tip.wake(now), Some(start + DELAY));
        }
        assert!(tip.visible(start + DELAY));
        assert_eq!(tip.target.as_ref().unwrap().1, "30%");
        tip.hide();
        tip.over(Some((r, "")), start + DELAY);
        assert_eq!(tip.wake(start + DELAY), None);
        tip.over(Some((r, "40%")), start + DELAY);
        assert_eq!(tip.wake(start + DELAY), None);
        assert!(!tip.visible(start + 2 * DELAY));
        tip.over(None, start + 2 * DELAY);
        tip.over(Some((r, "50%")), start + 2 * DELAY);
        assert!(tip.visible(start + 3 * DELAY));
    }

    #[test]
    fn waits_then_shows_until_the_target_changes() {
        let (a, b) = (Rect::new(0.0, 0.0, 28.0, 28.0), Rect::new(40.0, 0.0, 28.0, 28.0));
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut t = Tooltip::default();
        t.over(Some((a, "新增")), at(0));
        assert!(!t.visible(at(499)) && t.wake(at(0)) == Some(at(500)));
        t.over(Some((a, "新增")), at(400));
        assert!(t.visible(at(500)) && t.wake(at(500)).is_none());
        t.over(Some((b, "關閉")), at(600));
        assert!(!t.visible(at(700)));
        t.hide();
        assert!(!t.visible(at(5000)) && t.wake(at(0)).is_none());
        t.over(Some((b, "關閉")), at(800));
        assert!(t.wake(at(800)).is_none() && !t.visible(at(5000)));
        t.over(None, at(900));
        t.over(Some((b, "關閉")), at(1000));
        assert!(!t.visible(at(1499)) && t.visible(at(1500)));
        t.hide();
        t.over(Some((a, "新增")), at(1600));
        assert!(t.visible(at(2100)));
        t.over(Some((a, "")), at(0));
        assert!(!t.visible(at(5000)));
    }
}
