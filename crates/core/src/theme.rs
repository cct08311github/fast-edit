//! Every colour on screen, by what it is for, as 0xRRGGBB. Only a light set for now;
//! tests hold text to 4.5:1 and marks to 3:1 against what they are drawn on.

pub struct Theme {
    pub page: u32,
    pub ink: u32,
    /// Line numbers and notes inside the text area.
    pub faint: u32,
    pub gutter: u32,
    pub selection: u32,
    /// The find and status bars.
    pub bar: u32,
    /// The row of tabs where there is no tab.
    pub strip: u32,
    pub tab: u32,
    pub tab_hover: u32,
    pub tab_pressed: u32,
    pub tab_shown: u32,
    pub tab_ink: u32,
    pub tab_ink_shown: u32,
    pub border: u32,
    /// Along the top of the tab on screen, while the window has the focus and not.
    pub accent: u32,
    pub accent_idle: u32,
    pub unsaved: u32,
    pub alert: u32,
    /// The lock and the close cross.
    pub mark: u32,
    /// The colours a tab can be marked with, along its bottom.
    pub tag: [u32; 5],
    pub close_hover: u32,
    pub close_pressed: u32,
    pub tip: u32,
    pub tip_ink: u32,
}

pub const LIGHT: Theme = Theme {
    page: 0xFFFFFF,
    ink: 0x1F2328,
    faint: 0x636C76,
    gutter: 0xF6F8FA,
    selection: 0xB6D7FF,
    bar: 0xEAEEF2,
    strip: 0xDDE3EA,
    tab: 0xEAEEF2,
    tab_hover: 0xF6F8FA,
    tab_pressed: 0xD0D7DE,
    tab_shown: 0xFFFFFF,
    tab_ink: 0x424A53,
    tab_ink_shown: 0x1F2328,
    border: 0xAFB8C1,
    accent: 0x0969DA,
    accent_idle: 0x6E7781,
    unsaved: 0xB4232C,
    alert: 0x8A4600,
    mark: 0x4D5560,
    tag: [0xBC4C00, 0x1A7F37, 0x0E7490, 0x8250DF, 0xBF3989],
    close_hover: 0xD0D7DE,
    close_pressed: 0xAFB8C1,
    tip: 0x24292F,
    tip_ink: 0xFFFFFF,
};

fn luminance(c: u32) -> f64 {
    let part = |shift: u32| {
        let v = ((c >> shift) & 0xFF) as f64 / 255.0;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * part(16) + 0.7152 * part(8) + 0.0722 * part(0)
}
/// The contrast ratio of two colours, from 1 to 21, as WCAG 2 defines it.
pub fn contrast(a: u32, b: u32) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}
