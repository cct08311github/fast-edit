//! The only part that calls Windows: draws shapes on the caller's Direct2D target,
//! measures text, and helps with the colours of the system and of edit controls.
//!
//! Nothing held here belongs to a device, so losing one needs no care: brushes are
//! made for each frame, and text layouts come from DirectWrite alone.
use crate::icons;
use crate::input::WheelStep;
use crate::paint::{Align, Font, Measure, Rect, Shape, Text};
use crate::theme::{SystemColors, Theme};
use fast_look::{FONT_CODE, FONT_MAIN, FONT_OTHER};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::time::Duration;
use windows::core::{Result, BOOL, PCWSTR};
use windows::Win32::Foundation::{COLORREF, E_FAIL, HWND, LPARAM, WPARAM};
use windows::Win32::Globalization::GetUserDefaultLocaleName;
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
    fonts: Fonts,
    /// Small, body, title and monospaced, each with its ellipsis.
    formats: [(IDWriteTextFormat, IDWriteInlineObject); 4],
    cache: RefCell<HashMap<Key, IDWriteTextLayout>>,
}

fn slot(font: Font) -> usize {
    match font {
        Font::Small => 0,
        Font::Body => 1,
        Font::Title => 2,
        Font::Mono => 3,
    }
}

fn color(c: u32) -> D2D1_COLOR_F {
    let f = |shift: u32| ((c >> shift) & 0xFF) as f32 / 255.0;
    D2D1_COLOR_F { r: f(16), g: f(8), b: f(0), a: 1.0 }
}

fn rect(r: Rect) -> D2D_RECT_F {
    D2D_RECT_F { left: r.x, top: r.y, right: r.right(), bottom: r.bottom() }
}

fn rounded(r: Rect, radius: f32) -> D2D1_ROUNDED_RECT {
    // Not `clamp`, which panics on a bound that is negative or no number.
    let radius = radius.max(0.0).min((r.w.min(r.h) / 2.0).max(0.0));
    D2D1_ROUNDED_RECT { rect: rect(r), radiusX: radius, radiusY: radius }
}

/// Whether a shape, which may be made by hand, has numbers Direct2D can take.
fn sound(shape: &Shape) -> bool {
    match shape {
        Shape::Fill { rect, radius, .. } => rect.is_drawable() && radius.is_finite(),
        Shape::Frame { rect, radius, width, .. } => {
            rect.is_drawable() && radius.is_finite() && width.is_finite() && *width >= 0.0
        }
        Shape::Icon { x, y, .. } => x.is_finite() && y.is_finite(),
        Shape::Text(t) => t.rect().is_drawable(),
        Shape::Clip(r) => r.is_drawable(),
        Shape::Unclip => true,
    }
}

/// A family that is installed: its name, null-terminated, and its regular face.
struct Face {
    name: Vec<u16>,
    face: IDWriteFontFace,
}

impl Face {
    /// The first of `names` that is installed.
    fn first<'a>(fonts: &IDWriteFontCollection, names: impl Iterator<Item = &'a str>) -> Result<Option<Face>> {
        for name in names {
            let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
            let (mut index, mut found) = (0, BOOL::default());
            // SAFETY: the name is null-terminated and every pointer is to a local.
            unsafe {
                fonts.FindFamilyName(PCWSTR(name.as_ptr()), &mut index, &mut found)?;
                if found.as_bool() {
                    let font = fonts.GetFontFamily(index)?.GetFirstMatchingFont(
                        DWRITE_FONT_WEIGHT_NORMAL,
                        DWRITE_FONT_STRETCH_NORMAL,
                        DWRITE_FONT_STYLE_NORMAL,
                    )?;
                    return Ok(Some(Face { face: font.CreateFontFace()?, name }));
                }
            }
        }
        Ok(None)
    }

    fn name(&self) -> PCWSTR {
        PCWSTR(self.name.as_ptr())
    }

    fn glyph(&self, c: char) -> u16 {
        let (code, mut glyph) = (u32::from(c), 0u16);
        // SAFETY: one code point in, one glyph out.
        match unsafe { self.face.GetGlyphIndices(&code, 1, &mut glyph) } {
            Ok(()) => glyph,
            Err(_) => 0,
        }
    }
}

/// The families `fast-look` names. Each of its lists is for letters first and Chinese
/// second; `other` is for a whole text in which the second misses a character.
struct Fonts {
    main: Face,
    chinese: Face,
    other: Face,
    code: Face,
}

impl Fonts {
    fn new(fonts: &IDWriteFontCollection) -> Result<Fonts> {
        let pick = |list: &str, skip| -> Result<Face> {
            // What every Windows has comes last.
            let names = list.split(", ").skip(skip).chain(["Segoe UI", "Arial"]);
            Face::first(fonts, names)?.ok_or_else(|| E_FAIL.into())
        };
        Ok(Fonts {
            main: pick(FONT_MAIN, 0)?,
            chinese: pick(FONT_MAIN, 1)?,
            other: pick(FONT_OTHER, 1)?,
            code: pick(FONT_CODE, 0)?,
        })
    }

    fn first(&self, font: Font) -> &Face {
        if font == Font::Mono {
            &self.code
        } else {
            &self.main
        }
    }

    /// Gives the characters the first family lacks to a Chinese one: the same one for
    /// the whole text.
    fn choose(&self, layout: &IDWriteTextLayout, text: &str, font: Font) -> Result<()> {
        let first = self.first(font);
        let (mut runs, mut at, mut other) = (Vec::<DWRITE_TEXT_RANGE>::new(), 0, false);
        for c in text.chars() {
            let length = c.len_utf16() as u32;
            if !c.is_control() && first.glyph(c) == 0 {
                other |= self.chinese.glyph(c) == 0 && self.other.glyph(c) != 0;
                match runs.last_mut() {
                    Some(run) if run.startPosition + run.length == at => run.length += length,
                    _ => runs.push(DWRITE_TEXT_RANGE { startPosition: at, length }),
                }
            }
            at += length;
        }
        let family = if other { &self.other } else { &self.chinese };
        for run in runs {
            // SAFETY: the name is null-terminated and the run lies inside the text.
            unsafe { layout.SetFontFamilyName(family.name(), run)? };
        }
        Ok(())
    }
}

/// How far above the baseline the middle of a line's ink lies, in ems: of a Chinese
/// character where the face has one, of a capital letter otherwise.
fn ink_middle(face: &Face) -> Result<f32> {
    let glyph = face.glyph('\u{4E2D}');
    // SAFETY: every pointer is to a local that outlives its call, and the count is one.
    unsafe {
        let mut font = DWRITE_FONT_METRICS::default();
        face.face.GetMetrics(&mut font);
        let em = f32::from(font.designUnitsPerEm).max(1.0);
        if glyph == 0 {
            return Ok(f32::from(font.capHeight) / em / 2.0);
        }
        let mut g = DWRITE_GLYPH_METRICS::default();
        face.face.GetDesignGlyphMetrics(&glyph, 1, &mut g, false)?;
        let top = g.verticalOriginY - g.topSideBearing;
        let bottom = g.verticalOriginY - g.advanceHeight as i32 + g.bottomSideBearing;
        Ok((top + bottom) as f32 / 2.0 / em)
    }
}

/// The user's locale name, null-terminated; Traditional Chinese if there is none.
fn system_locale() -> String {
    let mut name = [0u16; 85];
    // SAFETY: the buffer is as long as it says.
    let n = unsafe { GetUserDefaultLocaleName(&mut name) };
    match usize::try_from(n) {
        Ok(n) if n > 1 => String::from_utf16_lossy(&name[..n - 1]),
        _ => "zh-TW".into(),
    }
}

impl Renderer {
    /// Text is shaped for the user's locale. Fails only if DirectWrite is not to be had.
    pub fn new() -> Result<Renderer> {
        Renderer::with_locale(&system_locale())
    }

    /// The same for a locale such as `zh-TW` or `en-US`.
    pub fn with_locale(locale: &str) -> Result<Renderer> {
        let locale: Vec<u16> = locale.encode_utf16().chain([0]).collect();
        // SAFETY: plain COM calls; the names are null-terminated and outlive them.
        unsafe {
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let mut fonts = None;
            dw.GetSystemFontCollection(&mut fonts, false)?;
            let fonts = fonts.ok_or(E_FAIL)?;
            let fonts = Fonts::new(&fonts)?;
            let format = |font: Font| -> Result<(IDWriteTextFormat, IDWriteInlineObject)> {
                let weight = if font == Font::Title { DWRITE_FONT_WEIGHT_SEMI_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL };
                let family = fonts.first(font).name();
                let (style, stretch) = (DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL);
                let name = PCWSTR(locale.as_ptr());
                let f = dw.CreateTextFormat(family, None, weight, style, stretch, font.size(), name)?;
                // One fixed line height, so that rows with and without Chinese agree, and
                // a baseline that puts the ink, not the font's box, in its middle.
                let middle = ink_middle(&fonts.chinese)?;
                let baseline = (font.line() / 2.0 + middle * font.size()).round();
                f.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, font.line(), baseline)?;
                let ellipsis = dw.CreateEllipsisTrimmingSign(&f)?;
                Ok((f, ellipsis))
            };
            let formats = [format(Font::Small)?, format(Font::Body)?, format(Font::Title)?, format(Font::Mono)?];
            Ok(Renderer { dw, fonts, formats, cache: RefCell::default() })
        }
    }

    /// Forgets every text laid out, as when what was shown is locked away. This drops
    /// the references; it does not wipe memory.
    pub fn clear_cache(&self) {
        self.cache.borrow_mut().clear();
    }

    fn layout(&self, t: &Text) -> Result<IDWriteTextLayout> {
        let r = t.rect();
        // Text that must not be remembered never gets near the cache.
        let key = (!t.is_sensitive()).then(|| Key {
            text: t.text().into(),
            font: t.font(),
            align: t.align(),
            wrap: t.wraps(),
            size: (r.w.to_bits(), r.h.to_bits()),
            marked: t.marks().to_vec(),
        });
        if let Some(l) = key.as_ref().and_then(|k| self.cache.borrow().get(k).cloned()) {
            return Ok(l);
        }
        let (format, ellipsis) = &self.formats[slot(t.font())];
        let text = t.text();
        let units: Vec<u16> = text.encode_utf16().collect();
        // SAFETY: plain COM calls with valid arguments.
        let layout = unsafe {
            let l = self.dw.CreateTextLayout(&units, format, r.w, r.h)?;
            l.SetTextAlignment(match t.align() {
                Align::Start => DWRITE_TEXT_ALIGNMENT_LEADING,
                Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                Align::End => DWRITE_TEXT_ALIGNMENT_TRAILING,
            })?;
            if t.wraps() {
                l.SetWordWrapping(DWRITE_WORD_WRAPPING_EMERGENCY_BREAK)?;
            } else {
                l.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                l.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                let trim = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, ..Default::default() };
                l.SetTrimming(&trim, ellipsis)?;
            }
            self.fonts.choose(&l, text, t.font())?;
            for m in t.marks() {
                let start = text[..m.start].encode_utf16().count() as u32;
                let length = text[m.clone()].encode_utf16().count() as u32;
                let range = DWRITE_TEXT_RANGE { startPosition: start, length };
                l.SetFontWeight(DWRITE_FONT_WEIGHT_BOLD, range)?;
                l.SetUnderline(true, range)?;
            }
            l
        };
        if let Some(key) = key {
            let mut cache = self.cache.borrow_mut();
            if cache.len() >= CACHE {
                cache.clear();
            }
            cache.insert(key, layout.clone());
        }
        Ok(layout)
    }

    /// Draws one frame's shapes. Call it between `BeginDraw` and `EndDraw`, with the
    /// target's DPI set to match the painter's scale.
    ///
    /// Shapes with numbers that are not finite or a negative size are left out.
    ///
    /// Call `EndDraw` even when this returns an error.
    ///
    /// A text that cannot be laid out is left out and the rest is drawn; the first such
    /// error is returned. Every clip is popped again in any case.
    pub fn draw(&self, target: &ID2D1RenderTarget, shapes: &[Shape]) -> Result<()> {
        let mut first = None;
        // SAFETY: the target, brush and stroke style are valid COM objects and every
        // pointer is to a value that outlives its call. Nothing returns between the first
        // clip pushed and the last popped.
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
            let mut clips = 0;
            for shape in shapes {
                if !sound(shape) {
                    // An empty clip, so that its `Unclip` still has a partner.
                    if matches!(shape, Shape::Clip(_)) {
                        target.PushAxisAlignedClip(&rect(Rect::default()), D2D1_ANTIALIAS_MODE_ALIASED);
                        clips += 1;
                    }
                    continue;
                }
                match shape {
                    Shape::Fill { rect: r, radius, color: c } => {
                        brush.SetColor(&color(*c));
                        if *radius > 0.0 {
                            target.FillRoundedRectangle(&rounded(*r, *radius), &brush);
                        } else {
                            target.FillRectangle(&rect(*r), &brush);
                        }
                    }
                    Shape::Frame { rect: r, radius, color: c, width } => {
                        brush.SetColor(&color(*c));
                        // A stroke is centred on its path; keep all of it inside.
                        let inner = rounded(r.inset(width / 2.0), radius - width / 2.0);
                        target.DrawRoundedRectangle(&inner, &brush, *width, None);
                    }
                    Shape::Icon { x, y, icon, color: c } => {
                        brush.SetColor(&color(*c));
                        let at = |p: (f32, f32)| Vector2 { X: x + p.0, Y: y + p.1 };
                        for &(cx, cy, radius) in icon.circles() {
                            let ellipse = D2D1_ELLIPSE { point: at((cx, cy)), radiusX: radius, radiusY: radius };
                            target.DrawEllipse(&ellipse, &brush, icons::STROKE, &round);
                        }
                        for stroke in icon.strokes() {
                            for pair in stroke.windows(2) {
                                target.DrawLine(at(pair[0]), at(pair[1]), &brush, icons::STROKE, &round);
                            }
                        }
                    }
                    Shape::Text(t) => {
                        brush.SetColor(&color(t.color()));
                        let origin = Vector2 { X: t.rect().x, Y: t.rect().y };
                        let options = D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT;
                        match self.layout(t) {
                            Ok(layout) => target.DrawTextLayout(origin, &layout, &brush, options),
                            Err(e) => drop(first.get_or_insert(e)),
                        }
                    }
                    Shape::Clip(r) => {
                        target.PushAxisAlignedClip(&rect(*r), D2D1_ANTIALIAS_MODE_ALIASED);
                        clips += 1;
                    }
                    Shape::Unclip if clips > 0 => {
                        target.PopAxisAlignedClip();
                        clips -= 1;
                    }
                    Shape::Unclip => {}
                }
            }
            for _ in 0..clips {
                target.PopAxisAlignedClip();
            }
        }
        first.map_or(Ok(()), Err)
    }

    /// Font and colours for the edit controls placed on input boxes. `scale` is the
    /// window's DPI divided by 96; `font` is [`Font::Body`], or [`Font::Mono`] for a
    /// field that draws in it.
    pub fn edit_style(&self, theme: &Theme, scale: f32, font: Font) -> EditStyle {
        let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        // COLORREF is 0x00BBGGRR.
        let text = COLORREF(theme.text.swap_bytes() >> 8);
        let back = COLORREF(theme.control.swap_bytes() >> 8);
        let height = -(font.size() * scale).round() as i32;
        let family = self.fonts.first(font).name();
        // SAFETY: the family name is null-terminated and outlives the call.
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
                family,
            );
            (font, CreateSolidBrush(back))
        };
        EditStyle { font, brush, text, back }
    }
}

impl Renderer {
    fn size_of(&self, t: Text) -> (f32, f32) {
        let mut m = DWRITE_TEXT_METRICS::default();
        // SAFETY: `m` outlives the call.
        match self.layout(&t).and_then(|l| unsafe { l.GetMetrics(&mut m) }) {
            Ok(()) => (m.widthIncludingTrailingWhitespace, m.height),
            Err(_) => (0.0, t.font().line()),
        }
    }
}

/// The text a measurement lays out: in a box of one line, which one line is centred
/// down, or of the width it wraps to.
fn measured(text: &str, font: Font, wrap: Option<f32>) -> Text {
    let width = wrap.unwrap_or(1.0e6).max(1.0);
    match wrap {
        Some(_) => Text::wrapped(Rect::new(0.0, 0.0, width, 1.0e6), text, font, 0),
        None => Text::new(Rect::new(0.0, 0.0, width, font.line()), text, font, 0),
    }
}

impl Measure for Renderer {
    fn measure(&self, text: &str, font: Font, wrap: Option<f32>) -> (f32, f32) {
        self.size_of(measured(text, font, wrap))
    }

    fn measure_sensitive(&self, text: &str, font: Font, wrap: Option<f32>) -> (f32, f32) {
        self.size_of(measured(text, font, wrap).sensitive())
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
    /// For an EDIT control only: the messages sent mean something else to other
    /// windows. Gives the control its font and, where the program's manifest asks for the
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
    Some(Theme::high_contrast(SystemColors::new(
        get(COLOR_WINDOW),
        get(COLOR_WINDOWTEXT),
        get(COLOR_HIGHLIGHT),
        get(COLOR_HIGHLIGHTTEXT),
        get(COLOR_GRAYTEXT),
    )))
}

/// How far a notch of the wheel is to scroll, as the person set it. Ask again on
/// `WM_SETTINGCHANGE`.
pub fn wheel_step() -> WheelStep {
    let mut lines = 0u32;
    let at = Some((&mut lines as *mut u32).cast());
    // SAFETY: the setting is one 32 bit number, written to a local.
    let read = unsafe { SystemParametersInfoW(SPI_GETWHEELSCROLLLINES, 0, at, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)) };
    match (read, lines) {
        (Err(_), _) => WheelStep::default(),
        // WHEEL_PAGESCROLL.
        (Ok(()), u32::MAX) => WheelStep::Page,
        (Ok(()), n) => WheelStep::Rows(n),
    }
}

/// How long the person wants messages to stay, for [`crate::widgets::Toast::set_stay`].
pub fn notification_time() -> Option<Duration> {
    let mut seconds = 0u32;
    let at = Some((&mut seconds as *mut u32).cast());
    // SAFETY: as above.
    unsafe { SystemParametersInfoW(SPI_GETMESSAGEDURATION, 0, at, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)) }.ok()?;
    (seconds > 0).then(|| Duration::from_secs(seconds.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_radius_never_panics() {
        for n in [-5.0, 0.0, f32::NAN, f32::INFINITY] {
            rounded(Rect { x: 0.0, y: 0.0, w: n, h: n }, 4.0);
            rounded(Rect::new(0.0, 0.0, 10.0, 10.0), n);
        }
    }

    #[test]
    fn sensitive_text_is_never_cached() {
        let renderer = Renderer::new().unwrap();
        let secret = Text::new(Rect::new(0.0, 0.0, 100.0, 20.0), "秘密", Font::Body, 0).sensitive();
        renderer.layout(&secret).unwrap();
        renderer.measure_sensitive("秘密", Font::Body, None);
        renderer.measure_sensitive("秘密", Font::Small, Some(50.0));
        assert_eq!(renderer.cache.borrow().len(), 0);
        renderer.measure("公開", Font::Body, None);
        assert_eq!(renderer.cache.borrow().len(), 1);
    }
}
