//! The colours and sizes every widget uses, all taken from `fast-look`, which the Fast
//! tools share. Only high contrast is made here, of the system's own colours.

use fast_look::Palette;

/// The sizes `fast-look` shares: the step of the spacing grid, the height of a list row
/// and of a button or input box, the corner radius and the width of the focus frame.
pub use fast_look::{CONTROL, CORNER, FOCUS, GAP, ROW};

/// Height of a compact control; `fast-look` has none.
pub const COMPACT: f32 = 24.0;

/// Every colour a widget draws with.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub struct Theme {
    /// The window behind everything.
    pub bg: u32,
    /// Cards, lists and other panels.
    pub surface: u32,
    /// Inside buttons and input boxes.
    pub control: u32,
    /// Under the pointer.
    pub hover: u32,
    /// While the button is held.
    pub pressed: u32,
    /// Behind the selected row.
    pub selected: u32,
    /// Text and marks on `selected`.
    pub on_selected: u32,
    /// Ordinary text.
    pub text: u32,
    /// Secondary text.
    pub text_dim: u32,
    /// Text and marks of what cannot be used.
    pub text_disabled: u32,
    /// Behind what cannot be used.
    pub disabled: u32,
    /// The boundary of a control.
    pub border: u32,
    /// Decorative separators, which carry no information.
    pub line: u32,
    /// Primary buttons, focus rings, the selection bar.
    pub accent: u32,
    /// `accent` under the pointer.
    pub accent_hover: u32,
    /// `accent` while held.
    pub accent_pressed: u32,
    /// Text and marks on the accent colours.
    pub on_accent: u32,
    /// Destructive buttons.
    pub danger: u32,
    /// `danger` under the pointer.
    pub danger_hover: u32,
    /// `danger` while held.
    pub danger_pressed: u32,
    /// Text on the danger colours.
    pub on_danger: u32,
    /// Error text and marks.
    pub error: u32,
    /// Warning marks.
    pub warning: u32,
    /// Behind a tooltip.
    pub tip: u32,
    /// Text of a tooltip.
    pub on_tip: u32,
}

impl Theme {
    /// What each colour of the shared palette is used for here. Its `edge` shows only
    /// on `back`, `pane` and `head`, so what is disabled sits on one of those.
    const fn of(p: &Palette) -> Theme {
        Theme {
            bg: p.back,
            surface: p.pane,
            control: p.pane,
            hover: p.hover,
            pressed: p.pressed,
            selected: p.selected,
            on_selected: p.ink,
            text: p.ink,
            text_dim: p.muted,
            text_disabled: p.edge,
            disabled: p.head,
            border: p.edge,
            line: p.line,
            accent: p.accent,
            accent_hover: p.accent_hover,
            accent_pressed: p.accent_pressed,
            on_accent: p.accent_ink,
            danger: p.problem,
            danger_hover: p.problem_hover,
            danger_pressed: p.problem_pressed,
            on_danger: p.problem_ink,
            error: p.problem,
            warning: p.warning,
            tip: p.ink,
            on_tip: p.pane,
        }
    }
}

/// The light theme.
pub const LIGHT: Theme = Theme::of(&fast_look::LIGHT);

/// The dark theme.
pub const DARK: Theme = Theme::of(&fast_look::DARK);

/// The colours a high contrast scheme of the system provides.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct SystemColors {
    /// Window background.
    pub window: u32,
    /// Window text.
    pub text: u32,
    /// Selection background.
    pub highlight: u32,
    /// Selection text.
    pub highlight_text: u32,
    /// Disabled text.
    pub gray_text: u32,
}

impl SystemColors {
    /// The five colours, in the order of the fields.
    pub fn new(window: u32, text: u32, highlight: u32, highlight_text: u32, gray_text: u32) -> SystemColors {
        SystemColors { window, text, highlight, highlight_text, gray_text }
    }
}

impl Theme {
    /// A theme for high contrast mode, made of nothing but the system's colours. Where
    /// two states then look alike, widgets add an outline.
    pub fn high_contrast(c: SystemColors) -> Theme {
        Theme {
            bg: c.window,
            surface: c.window,
            control: c.window,
            hover: c.window,
            pressed: c.window,
            selected: c.highlight,
            on_selected: c.highlight_text,
            text: c.text,
            text_dim: c.text,
            text_disabled: c.gray_text,
            disabled: c.window,
            border: c.text,
            line: c.text,
            accent: c.highlight,
            accent_hover: c.highlight,
            accent_pressed: c.highlight,
            on_accent: c.highlight_text,
            danger: c.highlight,
            danger_hover: c.highlight,
            danger_pressed: c.highlight,
            on_danger: c.highlight_text,
            error: c.text,
            warning: c.text,
            tip: c.window,
            on_tip: c.text,
        }
    }
}

fn luminance(c: u32) -> f64 {
    let part = |shift: u32| {
        let v = f64::from((c >> shift) & 0xFF) / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * part(16) + 0.7152 * part(8) + 0.0722 * part(0)
}

/// The contrast ratio of two colours, from 1 to 21, as WCAG 2 defines it.
pub fn contrast(a: u32, b: u32) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contrast_ends() {
        assert!((contrast(0, 0xFFFFFF) - 21.0).abs() < 0.01);
        assert_eq!(contrast(0x123456, 0x123456), 1.0);
    }
}
