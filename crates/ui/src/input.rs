//! Input, free of any window system. Positions are in the same units as widget
//! rectangles (DIPs); only the left mouse button is reported.

/// Something the person did.
#[derive(Clone, Copy, PartialEq, Debug)]
#[non_exhaustive]
pub enum Event {
    /// The pointer moved to x, y.
    Move(f32, f32),
    /// The button went down.
    Down(f32, f32),
    /// The second press of a double click. Widgets press on it as on `Down`; a
    /// [`crate::widgets::List`] opens the row.
    DoubleClick(f32, f32),
    /// The button was released.
    Up(f32, f32),
    /// The pointer left the window.
    Leave,
    /// The window lost the mouse capture: whatever was held is not any more.
    CaptureLost,
    /// Wheel notches, signed as Windows signs them: positive is the wheel rolled away
    /// from the person, which moves towards the start of the content. Pass
    /// `GET_WHEEL_DELTA_WPARAM / 120`.
    Wheel(f32),
    /// A key that is not text.
    Key(Key),
}

/// The keys widgets react to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[allow(missing_docs)]
#[non_exhaustive]
pub enum Key {
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    Enter,
    Tab,
    Space,
    Escape,
}

impl Event {
    /// Whether every number in it is one; widgets ignore an event that is not.
    pub(crate) fn is_finite(&self) -> bool {
        match *self {
            Event::Move(x, y) | Event::Down(x, y) | Event::DoubleClick(x, y) | Event::Up(x, y) => {
                x.is_finite() && y.is_finite()
            }
            Event::Wheel(notches) => notches.is_finite(),
            Event::Leave | Event::CaptureLost | Event::Key(_) => true,
        }
    }
}

/// How far one notch of the wheel moves a list: the system's setting, which
/// `d2d::wheel_step` reads.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum WheelStep {
    /// So many rows.
    Rows(u32),
    /// One page.
    Page,
}

impl Default for WheelStep {
    fn default() -> WheelStep {
        WheelStep::Rows(3)
    }
}
