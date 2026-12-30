//! Where a list that floats over the window goes.
use crate::paint::Rect;
use crate::theme::SPACE;

/// Centred across `bounds`, with its top a sixth down so that it does not move as
/// results come and go; cut to what fits.
pub fn place_center(bounds: Rect, width: f32, height: f32) -> Rect {
    let w = width.min(bounds.w - 4.0 * SPACE).max(0.0);
    let top = bounds.y + (bounds.h / 6.0).floor();
    let h = height.min(bounds.bottom() - top - 2.0 * SPACE).max(0.0);
    Rect::new(bounds.x + ((bounds.w - w) / 2.0).floor(), top, w, h)
}

/// By a text caret: below it if it fits, else above if it fits there, else on the side
/// with more room and cut to it. It never leaves `bounds` and never covers the caret.
pub fn place_at_caret(caret: Rect, bounds: Rect, width: f32, height: f32) -> Rect {
    let w = width.min(bounds.w).max(0.0);
    let x = caret.x.min(bounds.right() - w).max(bounds.x);
    let below = caret.bottom().max(bounds.y).min(bounds.bottom()) + SPACE;
    let above = caret.y.max(bounds.y).min(bounds.bottom()) - SPACE;
    let (room_below, room_above) = ((bounds.bottom() - below).max(0.0), (above - bounds.y).max(0.0));
    if height <= room_below || (height > room_above && room_below >= room_above) {
        Rect::new(x, below.min(bounds.bottom()), w, height.min(room_below))
    } else {
        let h = height.min(room_above);
        Rect::new(x, above - h, w, h)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOUNDS: Rect = Rect { x: 0.0, y: 0.0, w: 800.0, h: 600.0 };

    fn caret(x: f32, y: f32) -> Rect {
        Rect::new(x, y, 1.0, 20.0)
    }

    #[test]
    fn below_then_above_then_the_larger_side() {
        assert_eq!(place_at_caret(caret(100.0, 100.0), BOUNDS, 280.0, 200.0), Rect::new(100.0, 124.0, 280.0, 200.0));
        assert_eq!(place_at_caret(caret(100.0, 500.0), BOUNDS, 280.0, 200.0), Rect::new(100.0, 296.0, 280.0, 200.0));
        assert_eq!(place_at_caret(caret(100.0, 250.0), BOUNDS, 280.0, 900.0), Rect::new(100.0, 274.0, 280.0, 326.0));
        assert_eq!(place_at_caret(caret(100.0, 400.0), BOUNDS, 280.0, 900.0), Rect::new(100.0, 0.0, 280.0, 396.0));
    }

    #[test]
    fn never_outside() {
        for x in [-50.0, 0.0, 790.0, 2000.0] {
            for y in [-100.0, 0.0, 290.0, 595.0, 900.0] {
                for (w, h) in [(280.0, 200.0), (2000.0, 2000.0), (0.0, 0.0)] {
                    for b in [BOUNDS, Rect::new(10.0, 10.0, 30.0, 12.0), Rect::default()] {
                        let r = place_at_caret(caret(x, y), b, w, h);
                        assert!(r.x >= b.x && r.right() <= b.right() + 0.01, "{r:?} in {b:?}");
                        assert!(r.h == 0.0 || (r.y >= b.y && r.bottom() <= b.bottom() + 0.01), "{r:?} in {b:?}");
                        let c = caret(x, y);
                        assert!(r.h == 0.0 || r.bottom() <= c.y.max(b.y) || r.y >= c.bottom().min(b.bottom()));
                    }
                }
            }
        }
    }

    #[test]
    fn centred() {
        assert_eq!(place_center(BOUNDS, 560.0, 300.0), Rect::new(120.0, 100.0, 560.0, 300.0));
        assert_eq!(place_center(BOUNDS, 2000.0, 2000.0), Rect::new(8.0, 100.0, 784.0, 492.0));
        assert_eq!(place_center(Rect::default(), 560.0, 300.0).h, 0.0);
    }
}
