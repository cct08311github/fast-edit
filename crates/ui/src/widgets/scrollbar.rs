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
    content: f64,
    view: f64,
    offset: f64,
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

    /// Says how much there is and how much of it shows, along the axis. A number that
    /// is not one changes nothing.
    pub fn set_range(&mut self, content: f64, view: f64) {
        if content.is_finite() && view.is_finite() {
            (self.content, self.view) = (content.max(0.0), view.max(0.0));
            self.scroll_to(self.offset);
        }
    }

    /// Size of everything there is.
    pub fn content(&self) -> f64 {
        self.content
    }

    /// Size of what shows.
    pub fn view(&self) -> f64 {
        self.view
    }

    /// How far it is scrolled, never past either end.
    pub fn offset(&self) -> f64 {
        self.offset
    }

    /// The furthest it can scroll.
    pub fn max(&self) -> f64 {
        (self.content - self.view).max(0.0)
    }

    /// Whether there is anything to scroll to.
    pub fn needed(&self) -> bool {
        self.max() > 0.0
    }

    /// Scrolls to an offset, kept within range.
    pub fn scroll_to(&mut self, offset: f64) {
        if offset.is_finite() {
            self.offset = offset.clamp(0.0, self.max());
        }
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
        if !self.needed() {
            return None;
        }
        let (start, length) = self.track();
        let size = ((self.view / self.content) as f32 * length).max(SHORTEST).min(length);
        let at = start + (self.offset / self.max()) as f32 * (length - size);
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
        if !event.is_finite() {
            return false;
        }
        match *event {
            Event::Down(x, y) | Event::DoubleClick(x, y) if self.rect.contains(x, y) => {
                if let Some(t) = self.thumb() {
                    let grab = self.along(x, y) - self.along(t.x, t.y);
                    if t.contains(x, y) {
                        self.drag = Some(grab);
                    } else {
                        let page = if grab < 0.0 { -self.view } else { self.view };
                        self.scroll_to(self.offset + page);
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
        // Three widths, so that the states differ where colours do not.
        let side = match () {
            _ if self.drag.is_some() => 1.0,
            _ if self.hover => 2.0,
            _ => 3.0,
        };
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
    fn huge_content_and_tiny_track() {
        for axis in [Axis::Vertical, Axis::Horizontal] {
            let mut b = bar(axis, 1e12);
            b.scroll_to(1e13);
            for nonsense in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
                b.scroll_to(nonsense);
                b.set_range(nonsense, 200.0);
                assert_eq!((b.offset(), b.content()), (1e12 - 200.0, 1e12));
            }
            assert!(!b.event(&Event::Down(f32::NAN, f32::NAN)));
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

    #[test]
    fn what_is_no_number_changes_nothing() {
        let mut b = bar(Axis::Vertical, 1000.0);
        b.scroll_to(100.0);
        let was = (b.content(), b.view(), b.offset());
        for n in [f64::NAN, f64::INFINITY] {
            b.set_range(n, 10.0);
            b.set_range(10.0, n);
            b.scroll_to(n);
            b.event(&Event::Wheel(n as f32));
            b.event(&Event::Down(n as f32, 1.0));
        }
        assert_eq!((b.content(), b.view(), b.offset()), was);
    }
}
