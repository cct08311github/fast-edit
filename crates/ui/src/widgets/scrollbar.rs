use crate::input::Event;
use crate::paint::{Painter, Rect};

/// The shortest thumb that can still be caught.
const SHORTEST: f32 = 24.0;

/// Which way a scrollbar runs.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
#[allow(missing_docs)]
pub enum Axis {
    #[default]
    Vertical,
    Horizontal,
}

/// A scrollbar. Amounts are `f64`, so millions of rows stay exact.
#[derive(Clone, Copy, Debug, Default)]
pub struct Scrollbar {
    /// Which way it runs.
    pub axis: Axis,
    /// The track, set by the caller.
    pub rect: Rect,
    /// Size of everything there is, along the axis.
    pub content: f64,
    /// Size of what shows.
    pub view: f64,
    /// How far it is scrolled.
    pub offset: f64,
    /// Where the thumb was caught, past its start, while dragging.
    drag: Option<f32>,
    hover: bool,
}

impl Scrollbar {
    /// Width of the track across its axis.
    pub const WIDTH: f32 = 12.0;

    /// A scrollbar with nothing to scroll yet.
    pub fn new(axis: Axis) -> Scrollbar {
        Scrollbar { axis, ..Scrollbar::default() }
    }

    /// The furthest it can scroll.
    pub fn max(&self) -> f64 {
        if !self.content.is_finite() || !self.view.is_finite() || self.view < 0.0 {
            return 0.0;
        }
        (self.content - self.view).max(0.0)
    }

    /// Whether there is anything to scroll to.
    pub fn needed(&self) -> bool {
        self.max() > 0.0
    }

    /// Scrolls to an offset, kept within range.
    pub fn scroll_to(&mut self, offset: f64) {
        self.offset = self.bounded(offset);
    }

    fn bounded(&self, offset: f64) -> f64 {
        if offset.is_finite() { offset.clamp(0.0, self.max()) } else { 0.0 }
    }

    /// Start and length of the track along the axis.
    fn track(&self) -> (f32, f32) {
        match self.axis {
            Axis::Vertical => (self.rect.y, self.rect.h),
            Axis::Horizontal => (self.rect.x, self.rect.w),
        }
    }

    fn along(&self, x: f32, y: f32) -> f32 {
        match self.axis {
            Axis::Vertical => y,
            Axis::Horizontal => x,
        }
    }

    /// The thumb; `None` if nothing is to be scrolled.
    pub fn thumb(&self) -> Option<Rect> {
        if !self.needed() || !self.rect.valid() {
            return None;
        }
        let (start, length) = self.track();
        let size = ((self.view / self.content) as f32 * length).max(SHORTEST).min(length);
        let at = start + (self.bounded(self.offset) / self.max()) as f32 * (length - size);
        let r = self.rect;
        Some(match self.axis {
            Axis::Vertical => Rect::new(r.x, at, r.w, size),
            Axis::Horizontal => Rect::new(at, r.y, size, r.h),
        })
    }

    /// Drags the thumb or pages on the track; true if the offset changed. The wheel
    /// is the owner's to route, through [`Scrollbar::scroll_to`].
    pub fn event(&mut self, event: &Event) -> bool {
        let before = self.offset;
        match *event {
            Event::Down(x, y) | Event::DoubleClick(x, y) if self.rect.contains(x, y) => {
                if let Some(t) = self.thumb() {
                    let grab = self.along(x, y) - self.along(t.x, t.y);
                    if t.contains(x, y) {
                        self.drag = Some(grab);
                    } else {
                        let page = if grab < 0.0 { -self.view } else { self.view };
                        self.scroll_to(self.bounded(self.offset) + page);
                    }
                }
            }
            Event::Move(x, y) => {
                self.hover = self.thumb().is_some_and(|t| t.contains(x, y));
                if let (Some(grab), Some(t)) = (self.drag, self.thumb()) {
                    let (start, length) = self.track();
                    let room = length - self.along(t.w, t.h);
                    if room > 0.0 {
                        let part = f64::from((self.along(x, y) - grab - start) / room);
                        self.scroll_to(part * self.max());
                    }
                }
            }
            Event::Up(..) | Event::CaptureLost => self.drag = None,
            Event::Leave => self.hover = false,
            _ => {}
        }
        self.offset != before
    }

    /// Whether the thumb is being dragged.
    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// Draws the thumb, wider and darker while it is pointed at or dragged.
    pub fn paint(&self, p: &mut Painter) {
        let Some(t) = self.thumb() else { return };
        let active = self.hover || self.drag.is_some();
        let color = if active { p.theme.text_dim } else { p.theme.border };
        let side = if active { 2.0 } else { 3.0 };
        let thumb = match self.axis {
            Axis::Vertical => Rect::new(t.x + side, t.y + 2.0, t.w - 2.0 * side, t.h - 4.0),
            Axis::Horizontal => Rect::new(t.x + 2.0, t.y + side, t.w - 4.0, t.h - 2.0 * side),
        };
        p.mark(thumb, thumb.w.min(thumb.h) / 2.0, color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar(axis: Axis, content: f64) -> Scrollbar {
        let rect = match axis {
            Axis::Vertical => Rect::new(0.0, 100.0, 12.0, 200.0),
            Axis::Horizontal => Rect::new(100.0, 0.0, 200.0, 12.0),
        };
        Scrollbar { axis, rect, content, view: 200.0, ..Scrollbar::default() }
    }

    #[test]
    fn thumb_drag_and_track_work_both_ways() {
        for axis in [Axis::Vertical, Axis::Horizontal] {
            let at = |v: f32| match axis {
                Axis::Vertical => (5.0, v),
                Axis::Horizontal => (v, 5.0),
            };
            let down = |v| Event::Down(at(v).0, at(v).1);
            let to = |v| Event::Move(at(v).0, at(v).1);
            let mut b = bar(axis, 800.0);
            let size = |b: &Scrollbar| b.along(b.thumb().unwrap().w, b.thumb().unwrap().h);
            let start = |b: &Scrollbar| b.along(b.thumb().unwrap().x, b.thumb().unwrap().y);
            assert_eq!((start(&b), size(&b)), (100.0, 50.0));
            b.scroll_to(9e9);
            assert_eq!((b.offset, start(&b) + size(&b)), (600.0, 300.0));
            b.scroll_to(0.0);
            assert!(!b.event(&down(110.0)));
            assert!(b.event(&to(185.0)));
            assert_eq!(b.offset, 300.0);
            b.event(&to(-500.0));
            assert_eq!(b.offset, 0.0);
            b.event(&Event::CaptureLost);
            assert!(!b.event(&to(250.0)));
            assert!(b.event(&down(290.0)));
            assert_eq!(b.offset, 200.0);
            assert!(b.event(&down(101.0)));
            assert_eq!(b.offset, 0.0);
        }
    }

    #[test]
    fn changing_public_amounts_cannot_move_the_thumb_off_the_track() {
        for axis in [Axis::Vertical, Axis::Horizontal] {
            let mut b = bar(axis, 800.0);
            b.scroll_to(600.0);
            b.content = 400.0;
            let thumb = b.thumb().unwrap();
            assert_eq!(b.along(thumb.right(), thumb.bottom()), 300.0);
            assert!(b.event(&Event::Down(b.rect.x + 1.0, b.rect.y + 1.0)));
            assert_eq!(b.offset, 0.0, "page up from the visible end of the track");
            for offset in [-1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
                b.offset = offset;
                let thumb = b.thumb().unwrap();
                assert_eq!(b.along(thumb.x, thumb.y), 100.0);
            }
            for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.0] {
                assert!(Scrollbar { content: bad, ..b }.thumb().is_none());
                assert!(Scrollbar { view: bad, ..b }.thumb().is_none());
                let rect = Rect { w: bad as f32, h: bad as f32, ..b.rect };
                assert!(Scrollbar { rect, ..b }.thumb().is_none());
            }
        }
    }

    #[test]
    fn huge_content_and_tiny_track() {
        for axis in [Axis::Vertical, Axis::Horizontal] {
            let mut b = bar(axis, 1e12);
            b.scroll_to(f64::INFINITY);
            assert_eq!(b.offset, 0.0);
            b.scroll_to(1e13);
            let t = b.thumb().unwrap();
            assert_eq!((b.along(t.w, t.h), b.along(t.right(), t.bottom())), (SHORTEST, 300.0));
            b.rect = Rect::new(0.0, 0.0, 3.0, 3.0);
            assert_eq!(b.thumb().map(|t| b.along(t.w, t.h)), Some(3.0));
            b.event(&Event::Down(1.0, 1.0));
            b.event(&Event::Move(200.0, 200.0));
            assert!(b.offset.is_finite() && b.offset <= b.max());
            assert!(!bar(axis, 100.0).needed() && bar(axis, 100.0).thumb().is_none());
        }
    }
}
