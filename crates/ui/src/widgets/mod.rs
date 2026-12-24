//! The widgets. Each holds its own state, takes [`Event`]s, says what happened and
//! paints itself into a [`Painter`]. The caller sets rectangles, routes keys, captures
//! the mouse between `Down` and `Up`, and supplies the time to what comes and goes.
mod button;
mod card;
mod command;
mod field;
mod list;
mod place;
mod scrollbar;
mod toast;
mod tooltip;

pub use button::{Button, ButtonKind};
pub use card::{Card, CardKind};
pub use command::{CommandAction, CommandList};
pub use field::{Field, FieldAction};
pub use list::{Items, List, ListAction, Row};
pub use place::{place_at_caret, place_center};
pub use scrollbar::{Axis, Scrollbar};
pub use toast::Toast;
pub use tooltip::Tooltip;

use crate::input::Event;
use crate::paint::{Painter, Rect};

/// Whether a control has the keyboard, and whether to show it.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
#[non_exhaustive]
pub enum Focus {
    /// Not focused.
    #[default]
    None,
    /// Focused by clicking: no ring.
    Pointer,
    /// Focused from the keyboard: a ring is drawn.
    Keyboard,
}

/// How a control looks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Visual {
    /// At rest.
    Normal,
    /// Under the pointer.
    Hover,
    /// Held down with the pointer still on it.
    Pressed,
    /// Cannot be used.
    Disabled,
}

/// Which part of a widget the pointer is on and which one is held. A part is activated
/// only if the button is released on the part it went down on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Press<T> {
    /// The part under the pointer.
    pub hover: Option<T>,
    /// The part the button went down on.
    pub held: Option<T>,
}

impl<T> Default for Press<T> {
    fn default() -> Self {
        Press { hover: None, held: None }
    }
}

impl<T: Copy + PartialEq> Press<T> {
    /// Follows a pointer event, with `hit` naming the part at a point. Returns the
    /// part that was clicked.
    pub fn pointer(&mut self, event: &Event, hit: impl Fn(f32, f32) -> Option<T>) -> Option<T> {
        if !event.is_finite() {
            return None;
        }
        match *event {
            Event::Move(x, y) => self.hover = hit(x, y),
            Event::Down(x, y) | Event::DoubleClick(x, y) => {
                self.hover = hit(x, y);
                self.held = self.hover;
            }
            Event::Up(x, y) => {
                self.hover = hit(x, y);
                let held = self.held.take();
                return held.filter(|&h| self.hover == Some(h));
            }
            Event::Leave => self.hover = None,
            Event::CaptureLost => self.held = None,
            _ => {}
        }
        None
    }

    /// How a part looks. While another part is held, the rest stay at rest.
    pub fn visual(&self, part: T, disabled: bool) -> Visual {
        let over = self.hover == Some(part);
        match self.held {
            _ if disabled => Visual::Disabled,
            Some(h) if h == part && over => Visual::Pressed,
            None if over => Visual::Hover,
            _ => Visual::Normal,
        }
    }
}

/// The next stop for Tab, or with `back` for Shift+Tab, among `count` controls in order,
/// going round and passing over those that are not `usable`.
pub fn next_focus(current: Option<usize>, count: usize, back: bool, usable: impl Fn(usize) -> bool) -> Option<usize> {
    let start = match current {
        Some(c) if c < count => c,
        _ if back => 0,
        _ => count.checked_sub(1)?,
    };
    (1..=count).map(|i| if back { (start + count - i) % count } else { (start + i) % count }).find(|&i| usable(i))
}

/// Where a theme gives a state the same fill as rest (high contrast), an outline says it.
fn outline_if_alike(p: &mut Painter, rect: Rect, visual: Visual, fill: u32, rest: u32, ink: u32) {
    let width = match visual {
        Visual::Hover => 1.0,
        Visual::Pressed => 2.0,
        _ => return,
    };
    if fill == rest {
        p.frame(rect.inset(2.0), crate::theme::CORNER - 1.0, width, ink);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_elsewhere_does_nothing() {
        let hit = |x: f32, _: f32| (x < 20.0).then_some(x >= 10.0);
        let mut p = Press::default();
        assert_eq!(p.pointer(&Event::Down(1.0, 0.0), hit), None);
        assert_eq!(p.visual(false, false), Visual::Pressed);
        p.pointer(&Event::Move(15.0, 0.0), hit);
        assert_eq!((p.visual(false, false), p.visual(true, false)), (Visual::Normal, Visual::Normal));
        assert_eq!(p.pointer(&Event::Up(15.0, 0.0), hit), None);
        p.pointer(&Event::Down(1.0, 0.0), hit);
        p.pointer(&Event::Move(30.0, 0.0), hit);
        p.pointer(&Event::Move(2.0, 0.0), hit);
        assert_eq!(p.pointer(&Event::Up(2.0, 0.0), hit), Some(false));
    }

    #[test]
    fn losing_the_capture_cancels() {
        let hit = |_: f32, _: f32| Some(());
        let mut p = Press::default();
        p.pointer(&Event::Down(0.0, 0.0), hit);
        p.pointer(&Event::CaptureLost, hit);
        assert_eq!(p.pointer(&Event::Up(0.0, 0.0), hit), None);
    }

    #[test]
    fn focus_goes_round_and_passes_over_what_cannot_be_used() {
        let usable = |i: usize| i != 1;
        assert_eq!(next_focus(None, 3, false, usable), Some(0));
        assert_eq!(next_focus(None, 3, true, usable), Some(2));
        assert_eq!(next_focus(Some(0), 3, false, usable), Some(2));
        assert_eq!(next_focus(Some(2), 3, false, usable), Some(0));
        assert_eq!(next_focus(Some(0), 3, true, usable), Some(2));
        assert_eq!(next_focus(Some(9), 3, false, usable), Some(0));
        assert_eq!(next_focus(Some(0), 3, false, |i| i == 0), Some(0));
        assert_eq!(next_focus(None, 0, false, usable), None);
        assert_eq!(next_focus(Some(0), 3, false, |_| false), None);
    }
}
