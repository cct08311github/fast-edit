//! The only part that calls Windows: draws shapes on the caller's Direct2D target,
//! measures text, and helps with the colours of the system and of edit controls.
//!
//! Nothing held here belongs to a device, so losing one needs no care: brushes are
//! made for each frame, and text layouts come from DirectWrite alone.
use crate::icons;
use crate::paint::{Align, Font, Measure, Rect, Shape, Text};
use crate::theme::{SystemColors, Theme};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use windows::core::{w, Result, BOOL, PCWSTR};
use windows::Win32::Foundation::{COLORREF, E_INVALIDARG, HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_numerics::Vector2;

/// Text layouts kept at the most; more than a few screens of rows.
const CACHE: usize = 512;
/// The message that gives an edit control its hint.
const EM_SETCUEBANNER: u32 = 0x1501;

#[derive(PartialEq, Eq, Hash)]
struct Key {
    text: String,
    font: Font,
    align: Align,
    wrap: bool,
    size: (u32, u32),
    marked: Vec<Range<usize>>,
}

/// Draws shapes and measures text. Make one and keep it; it works with any render
/// target, also one made again after its device was lost.
pub struct Renderer {
    dw: IDWriteFactory,
    family: PCWSTR,
    /// Small, body and title, each with its ellipsis.
    formats: [(IDWriteTextFormat, IDWriteInlineObject); 3],
    cache: RefCell<HashMap<Key, IDWriteTextLayout>>,
}

fn color(c: u32) -> D2D1_COLOR_F {
    let f = |shift: u32| ((c >> shift) & 0xFF) as f32 / 255.0;
    D2D1_COLOR_F { r: f(16), g: f(8), b: f(0), a: 1.0 }
}

fn rect(r: Rect) -> Result<D2D_RECT_F> {
    if !r.valid() {
        return Err(E_INVALIDARG.into());
    }
    Ok(D2D_RECT_F { left: r.x, top: r.y, right: r.right(), bottom: r.bottom() })
}

fn rounded(r: Rect, radius: f32) -> Result<D2D1_ROUNDED_RECT> {
    let rect = rect(r)?;
    let radius = radius.max(0.0).min(r.w.min(r.h) / 2.0);
    Ok(D2D1_ROUNDED_RECT { rect, radiusX: radius, radiusY: radius })
}

/// Only the clips pushed by this draw, never any belonging to the caller.
struct Clips<'a> {
    target: &'a ID2D1RenderTarget,
    depth: usize,
}

impl Drop for Clips<'_> {
    fn drop(&mut self) {
        for _ in 0..self.depth {
            // SAFETY: even on a failed layout each remaining push has one pop.
            unsafe { self.target.PopAxisAlignedClip() };
        }
    }
}

/// Microsoft JhengHei UI, or Segoe UI where it is not installed.
fn family(dw: &IDWriteFactory) -> Result<PCWSTR> {
    let wanted = w!("Microsoft JhengHei UI");
    let mut fonts = None;
    let (mut index, mut found) = (0, BOOL::default());
    // SAFETY: every pointer is to a local that outlives the call.
    unsafe {
        dw.GetSystemFontCollection(&mut fonts, false)?;
        if let Some(fonts) = fonts {
            fonts.FindFamilyName(wanted, &mut index, &mut found)?;
        }
    }
    Ok(if found.as_bool() { wanted } else { w!("Segoe UI") })
}

impl Renderer {
    /// Fails only if DirectWrite is not to be had.
    pub fn new() -> Result<Renderer> {
        // SAFETY: plain COM calls with valid arguments.
        unsafe {
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let family = family(&dw)?;
            let format = |font: Font| -> Result<(IDWriteTextFormat, IDWriteInlineObject)> {
                let weight = if font == Font::Title { DWRITE_FONT_WEIGHT_SEMI_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL };
                let (style, stretch) = (DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL);
                let f = dw.CreateTextFormat(family, None, weight, style, stretch, font.size(), w!("zh-TW"))?;
                // One fixed line height, so that rows with and without Chinese agree.
                f.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, font.line(), font.line() * 0.78)?;
                let ellipsis = dw.CreateEllipsisTrimmingSign(&f)?;
                Ok((f, ellipsis))
            };
            let formats = [format(Font::Small)?, format(Font::Body)?, format(Font::Title)?];
            Ok(Renderer { dw, family, formats, cache: RefCell::default() })
        }
    }

    fn layout(&self, t: &Text) -> Result<IDWriteTextLayout> {
        rect(t.rect)?;
        let size = (t.rect.w.to_bits(), t.rect.h.to_bits());
        let key =
            Key { text: t.text.clone(), font: t.font, align: t.align, wrap: t.wrap, size, marked: t.marked.clone() };
        if let Some(l) = self.cache.borrow().get(&key) {
            return Ok(l.clone());
        }
        let (format, ellipsis) = &self.formats[match t.font {
            Font::Small => 0,
            Font::Body => 1,
            Font::Title => 2,
        }];
        let units: Vec<u16> = t.text.encode_utf16().collect();
        u32::try_from(units.len()).map_err(|_| E_INVALIDARG)?;
        // SAFETY: plain COM calls with valid arguments.
        let layout = unsafe {
            let l = self.dw.CreateTextLayout(&units, format, t.rect.w, t.rect.h)?;
            l.SetTextAlignment(match t.align {
                Align::Start => DWRITE_TEXT_ALIGNMENT_LEADING,
                Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                Align::End => DWRITE_TEXT_ALIGNMENT_TRAILING,
            })?;
            if t.wrap {
                l.SetWordWrapping(DWRITE_WORD_WRAPPING_EMERGENCY_BREAK)?;
            } else {
                l.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                l.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                let trim = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, ..Default::default() };
                l.SetTrimming(&trim, ellipsis)?;
            }
            for r in &t.marked {
                // A caller can also populate the public ranges without Text::marked.
                let Some(part) = t.text.get(r.clone()).filter(|s| !s.is_empty()) else { continue };
                let start = t.text[..r.start].encode_utf16().count() as u32;
                let length = part.encode_utf16().count() as u32;
                let range = DWRITE_TEXT_RANGE { startPosition: start, length };
                l.SetFontWeight(DWRITE_FONT_WEIGHT_BOLD, range)?;
                l.SetUnderline(true, range)?;
            }
            l
        };
        let mut cache = self.cache.borrow_mut();
        if cache.len() >= CACHE {
            cache.clear();
        }
        cache.insert(key, layout.clone());
        Ok(layout)
    }

    /// Draws one frame's shapes. Call it between `BeginDraw` and `EndDraw`, with the
    /// target's DPI set to match the painter's scale.
    pub fn draw(&self, target: &ID2D1RenderTarget, shapes: &[Shape]) -> Result<()> {
        // SAFETY: the target is valid, and every clip pushed is popped before return.
        unsafe {
            let brush = target.CreateSolidColorBrush(&color(0), None)?;
            let round = D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                miterLimit: 1.0,
                ..Default::default()
            };
            let round = target.GetFactory()?.CreateStrokeStyle(&round, None)?;
            let mut clips = Clips { target, depth: 0 };
            for shape in shapes {
                match shape {
                    Shape::Fill { rect: r, radius, color: c, .. } => {
                        brush.SetColor(&color(*c));
                        if *radius > 0.0 {
                            target.FillRoundedRectangle(&rounded(*r, *radius)?, &brush);
                        } else {
                            target.FillRectangle(&rect(*r)?, &brush);
                        }
                    }
                    Shape::Frame { rect: r, radius, color: c, width } => {
                        brush.SetColor(&color(*c));
                        // A stroke is centred on its path; keep all of it inside.
                        rect(*r)?;
                        if !width.is_finite() || *width < 0.0 {
                            return Err(E_INVALIDARG.into());
                        }
                        let inner = rounded(r.inset(width / 2.0), radius - width / 2.0)?;
                        target.DrawRoundedRectangle(&inner, &brush, *width, None);
                    }
                    Shape::Icon { x, y, icon, color: c } => {
                        brush.SetColor(&color(*c));
                        let at = |p: (f32, f32)| Vector2 { X: x + p.0, Y: y + p.1 };
                        for stroke in icon.strokes() {
                            for pair in stroke.windows(2) {
                                target.DrawLine(at(pair[0]), at(pair[1]), &brush, icons::STROKE, &round);
                            }
                        }
                    }
                    Shape::Text(t) => {
                        brush.SetColor(&color(t.color));
                        let origin = Vector2 { X: t.rect.x, Y: t.rect.y };
                        let options = D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT;
                        target.DrawTextLayout(origin, &self.layout(t)?, &brush, options);
                    }
                    Shape::Clip(r) => {
                        target.PushAxisAlignedClip(&rect(*r)?, D2D1_ANTIALIAS_MODE_ALIASED);
                        clips.depth += 1;
                    }
                    Shape::Unclip if clips.depth > 0 => {
                        target.PopAxisAlignedClip();
                        clips.depth -= 1;
                    }
                    Shape::Unclip => {}
                }
            }
        }
        Ok(())
    }

    /// Font and colours for the edit controls placed on input boxes. `scale` is the
    /// window's DPI divided by 96.
    pub fn edit_style(&self, theme: &Theme, scale: f32) -> EditStyle {
        // COLORREF is 0x00BBGGRR.
        let text = COLORREF(theme.text.swap_bytes() >> 8);
        let back = COLORREF(theme.control.swap_bytes() >> 8);
        let height = -(Font::Body.size() * scale).round() as i32;
        // SAFETY: the family name is a static, null-terminated string.
        let (font, brush) = unsafe {
            let font = CreateFontW(
                height,
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                0,
                self.family,
            );
            (font, CreateSolidBrush(back))
        };
        EditStyle { font, brush, text, back }
    }
}

impl Measure for Renderer {
    fn text_width(&self, text: &Text) -> f32 {
        let mut t = text.clone();
        t.rect = Rect::new(0.0, 0.0, 1.0e6, t.font.line());
        t.wrap = false;
        // Keep the marks used for drawing. On failure leave the full row
        // to the title, rather than putting the detail over an unknown width.
        let mut metrics = DWRITE_TEXT_METRICS::default();
        // SAFETY: metrics is valid for the duration of the DirectWrite call.
        match self.layout(&t).and_then(|l| unsafe { l.GetMetrics(&mut metrics) }) {
            Ok(()) => metrics.widthIncludingTrailingWhitespace,
            Err(_) => f32::INFINITY,
        }
    }

    fn measure(&self, text: &str, font: Font, wrap: Option<f32>) -> (f32, f32) {
        let width = wrap.unwrap_or(1.0e6).max(1.0);
        let mut t = Text::new(crate::paint::Rect::new(0.0, 0.0, width, 1.0e6), text, font, 0);
        t.wrap = wrap.is_some();
        // One line is centred down its box, so measure it in a box of one line.
        if wrap.is_none() {
            t.rect.h = font.line();
        }
        let mut m = DWRITE_TEXT_METRICS::default();
        // SAFETY: `m` outlives the call.
        match self.layout(&t).and_then(|l| unsafe { l.GetMetrics(&mut m) }) {
            Ok(()) => (m.widthIncludingTrailingWhitespace, m.height),
            Err(_) => (0.0, font.line()),
        }
    }
}

/// What a system edit control needs to look like part of the input box around it. Keep
/// it as long as the control uses its font.
pub struct EditStyle {
    font: HFONT,
    brush: HBRUSH,
    text: COLORREF,
    back: COLORREF,
}

impl EditStyle {
    /// Gives the control its font and, where the program's manifest asks for the
    /// common controls of version 6, its hint in the system's grey.
    pub fn apply(&self, edit: HWND, hint: &str) {
        let hint: Vec<u16> = hint.encode_utf16().chain([0]).collect();
        // SAFETY: the hint is null-terminated and copied by the control during the call.
        unsafe {
            SendMessageW(edit, WM_SETFONT, Some(WPARAM(self.font.0 as usize)), Some(LPARAM(1)));
            SendMessageW(edit, EM_SETCUEBANNER, Some(WPARAM(1)), Some(LPARAM(hint.as_ptr() as isize)));
        }
    }

    /// Answers `WM_CTLCOLOREDIT`: sets the colours on `dc` and returns the brush to
    /// return from the window procedure.
    pub fn colors(&self, dc: HDC) -> HBRUSH {
        // SAFETY: a stale device context only makes these calls fail.
        unsafe {
            SetBkMode(dc, OPAQUE);
            SetTextColor(dc, self.text);
            SetBkColor(dc, self.back);
        }
        self.brush
    }
}

impl Drop for EditStyle {
    fn drop(&mut self) {
        // SAFETY: both are owned by this value alone.
        unsafe {
            let _ = DeleteObject(self.font.into());
            let _ = DeleteObject(self.brush.into());
        }
    }
}

/// The theme to use while a high contrast scheme is on, `None` otherwise. Ask again on
/// `WM_SYSCOLORCHANGE` and `WM_SETTINGCHANGE`.
pub fn system_theme() -> Option<Theme> {
    let size = std::mem::size_of::<HIGHCONTRASTW>() as u32;
    let mut hc = HIGHCONTRASTW { cbSize: size, ..Default::default() };
    let at = Some((&mut hc as *mut HIGHCONTRASTW).cast());
    // SAFETY: the structure is as large as stated and outlives the call.
    unsafe { SystemParametersInfoW(SPI_GETHIGHCONTRAST, size, at, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)) }.ok()?;
    if !hc.dwFlags.contains(HCF_HIGHCONTRASTON) {
        return None;
    }
    // SAFETY: no pointers.
    let get = |i| unsafe { GetSysColor(i) }.swap_bytes() >> 8;
    Some(Theme::high_contrast(SystemColors {
        window: get(COLOR_WINDOW),
        text: get(COLOR_WINDOWTEXT),
        highlight: get(COLOR_HIGHLIGHT),
        highlight_text: get(COLOR_HIGHLIGHTTEXT),
        gray_text: get(COLOR_GRAYTEXT),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_line_width_matches_the_layout_with_bold_marks() {
        let renderer = Renderer::new().unwrap();
        let phrase = "measurement".repeat(5);
        for range in [0..phrase.len(), 11..33] {
            let area = Rect::new(0.0, 0.0, 4096.0, Font::Body.line());
            let mut text = Text::new(area, &phrase, Font::Body, 0).marked(&[range]);
            let layout = renderer.layout(&text).unwrap();
            let mut metrics = DWRITE_TEXT_METRICS::default();
            // SAFETY: the output lives through this call.
            unsafe { layout.GetMetrics(&mut metrics) }.unwrap();
            text.rect.w = 20.0;
            assert!(metrics.widthIncludingTrailingWhitespace > text.rect.w);
            assert_eq!(renderer.text_width(&text), metrics.widthIncludingTrailingWhitespace);
        }
    }

    #[test]
    fn marks_cover_utf16_units_including_both_halves_of_an_emoji() {
        let renderer = Renderer::new().unwrap();
        let mut text = Text::new(Rect::new(0.0, 0.0, 160.0, 28.0), "甲📝乙丙", Font::Body, 0);
        text.marked = vec![3..7, 10..13, 4..8, 7..7];
        let layout = renderer.layout(&text).unwrap();
        for (i, expected) in [false, true, true, false, true].into_iter().enumerate() {
            let mut underlined = windows::core::BOOL::default();
            let mut weight = DWRITE_FONT_WEIGHT_NORMAL;
            // SAFETY: each index is inside the UTF-16 string and both outputs live through the calls.
            unsafe {
                layout.GetUnderline(i as u32, &mut underlined, None).unwrap();
                layout.GetFontWeight(i as u32, &mut weight, None).unwrap();
            }
            assert_eq!(underlined.as_bool(), expected);
            assert_eq!(weight == DWRITE_FONT_WEIGHT_BOLD, expected);
        }
    }

    #[test]
    fn edit_controls_and_shapes_use_the_same_rgb_channels() {
        let theme = Theme { text: 0x123456, control: 0x9ABCDE, ..crate::theme::LIGHT };
        let style = Renderer::new().unwrap().edit_style(&theme, 1.5);
        assert_eq!((style.text.0, style.back.0), (0x563412, 0xDEBC9A));
        let c = color(theme.text);
        assert_eq!((c.r, c.g, c.b, c.a), (18.0 / 255.0, 52.0 / 255.0, 86.0 / 255.0, 1.0));
        let r = Rect::new(2.0, 3.0, 4.0, 5.0);
        for invalid in [Rect { h: -1.0, ..r }, Rect { x: f32::NAN, ..r }, Rect { y: f32::MAX, h: f32::MAX, ..r }] {
            assert_eq!(rect(invalid).unwrap_err().code(), E_INVALIDARG);
        }
    }
}
