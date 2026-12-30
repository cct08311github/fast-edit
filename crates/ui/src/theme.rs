//! Colours by what they are for, as 0xRRGGBB, and the few sizes every widget uses.

/// Height of a control and of a list row.
pub const HEIGHT: f32 = 28.0;
/// Height of a compact control.
pub const COMPACT: f32 = 24.0;
/// Corner radius of controls and panels.
pub const RADIUS: f32 = 4.0;
/// The step of the spacing grid; gaps and paddings are multiples of it.
pub const SPACE: f32 = 4.0;

/// Every colour a widget draws with.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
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

/// The light theme.
pub const LIGHT: Theme = Theme {
    bg: 0xF5F6F8,
    surface: 0xFFFFFF,
    control: 0xFFFFFF,
    hover: 0xEDF0F4,
    pressed: 0xE1E6EC,
    selected: 0xDCEAFB,
    on_selected: 0x10233A,
    text: 0x1C2128,
    text_dim: 0x525C68,
    text_disabled: 0x646D77,
    disabled: 0xEEF0F3,
    border: 0x838B95,
    line: 0xDFE3E8,
    accent: 0x0B62C4,
    accent_hover: 0x0A56AD,
    accent_pressed: 0x084992,
    on_accent: 0xFFFFFF,
    danger: 0xB92D35,
    danger_hover: 0xA6272E,
    danger_pressed: 0x8F2027,
    on_danger: 0xFFFFFF,
    error: 0xB0252D,
    warning: 0x8A5300,
    tip: 0x2B3038,
    on_tip: 0xF5F6F8,
};

/// The dark theme: layered greys rather than black, and lighter accents.
pub const DARK: Theme = Theme {
    bg: 0x16191E,
    surface: 0x1E2228,
    control: 0x252A31,
    hover: 0x2D333B,
    pressed: 0x363D47,
    selected: 0x233A56,
    on_selected: 0xEEF3F9,
    text: 0xE2E5E9,
    text_dim: 0xAAB3BE,
    text_disabled: 0x929BA6,
    disabled: 0x22262D,
    border: 0x737D89,
    line: 0x30353D,
    accent: 0x6CAEF8,
    accent_hover: 0x87BDFA,
    accent_pressed: 0x559BEA,
    on_accent: 0x0D1A2B,
    danger: 0xEE868C,
    danger_hover: 0xF39DA2,
    danger_pressed: 0xE06F76,
    on_danger: 0x2B0B0D,
    error: 0xFF959B,
    warning: 0xE3B261,
    tip: 0xDDE1E6,
    on_tip: 0x16191E,
};

/// The colours a high contrast scheme of the system provides.
#[derive(Clone, Copy, Debug)]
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

    #[test]
    fn disabled_text_is_readable_but_weaker_than_text() {
        for t in [LIGHT, DARK] {
            for bg in [t.disabled, t.surface, t.bg] {
                assert!(contrast(t.text_disabled, bg) >= 4.5);
            }
            assert!(contrast(t.text_disabled, t.surface) < contrast(t.text, t.surface) / 1.8);
        }
    }
}
