//! Input, free of any window system. Positions are in the same units as widget
//! rectangles (DIPs); only the left mouse button is reported.

/// Something the person did.
#[derive(Clone, Copy, PartialEq, Debug)]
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
    /// Wheel notches; positive moves towards the end of the content.
    Wheel(f32),
    /// A key that is not text.
    Key(Key),
}

/// The keys widgets react to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[allow(missing_docs)]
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
