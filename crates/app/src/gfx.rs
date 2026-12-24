//! Direct2D and DirectWrite.
use windows::core::{w, Interface, Result};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN;
use windows_numerics::Vector2;

pub struct Gfx {
    d2d: ID2D1Factory,
    dw: IDWriteFactory,
    hwnd: HWND,
    target: Option<(ID2D1HwndRenderTarget, ID2D1SolidColorBrush)>,
    pub text: IDWriteTextFormat,
    pub ui: IDWriteTextFormat,
    pub line_height: f32,
    pub char_width: f32,
    pub font_size: f32,
}

pub fn rgb(c: u32) -> D2D1_COLOR_F {
    let f = |s: u32| ((c >> s) & 0xFF) as f32 / 255.0;
    D2D1_COLOR_F { r: f(16), g: f(8), b: f(0), a: 1.0 }
}

impl Gfx {
    pub fn new(hwnd: HWND, font_size: f32) -> Result<Gfx> {
        #[cfg(feature = "bench")]
        crate::boot::mark(crate::boot::At::Gfx);
        unsafe {
            let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            #[cfg(feature = "bench")]
            crate::boot::mark(crate::boot::At::D2d);
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            #[cfg(feature = "bench")]
            crate::boot::mark(crate::boot::At::DWrite);
            let format = |name, size| {
                dw.CreateTextFormat(
                    name,
                    None,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!("zh-TW"),
                )
            };
            let text = format(w!("Consolas"), font_size)?;
            text.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            // One fixed height, so rows with Chinese do not jump.
            let line_height = (font_size * 1.4).round();
            text.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, line_height, line_height * 0.78)?;
            let ui = format(w!("Microsoft JhengHei UI"), 12.0)?;
            ui.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            ui.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            #[cfg(feature = "bench")]
            crate::boot::mark(crate::boot::At::Formats);
            let mut g = Gfx { d2d, dw, hwnd, target: None, text, ui, line_height, char_width: 8.0, font_size };
            g.char_width = width(&g.layout(&[b'0' as u16; 10])?) / 10.0;
            #[cfg(feature = "bench")]
            crate::boot::mark(crate::boot::At::Measured);
            g.text.SetIncrementalTabStop(g.char_width * 4.0)?;
            Ok(g)
        }
    }

    pub fn layout(&self, text: &[u16]) -> Result<IDWriteTextLayout> {
        unsafe { self.dw.CreateTextLayout(text, &self.text, 1.0e6, self.line_height) }
    }

    pub fn resize(&mut self, w: u32, h: u32) {
        if let Some((t, _)) = &self.target {
            if unsafe { t.Resize(&D2D_SIZE_U { width: w, height: h }) }.is_err() {
                self.target = None;
            }
        }
    }

    /// Drops the render target; the next frame makes a new one.
    #[cfg(feature = "bench")]
    pub fn release_target(&mut self) {
        self.target = None;
    }

    /// Draws one frame. A lost device is rebuilt on the next frame.
    pub fn frame(&mut self, size: (u32, u32), dpi: f32, draw: impl FnOnce(&Canvas)) -> bool {
        unsafe {
            if self.target.is_none() {
                let made = (|| -> Result<_> {
                    let kind = D2D1_RENDER_TARGET_PROPERTIES {
                        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_UNKNOWN, alphaMode: D2D1_ALPHA_MODE_UNKNOWN },
                        ..Default::default()
                    };
                    #[cfg(feature = "bench")]
                    let kind = crate::boot::target_kind(kind);
                    let t = self.d2d.CreateHwndRenderTarget(
                        &kind,
                        &D2D1_HWND_RENDER_TARGET_PROPERTIES {
                            hwnd: self.hwnd,
                            pixelSize: D2D_SIZE_U { width: size.0.max(1), height: size.1.max(1) },
                            // Do not wait for vertical sync: a key press shows as soon as it is drawn.
                            presentOptions: D2D1_PRESENT_OPTIONS_IMMEDIATELY,
                        },
                    )?;
                    let b = t.CreateSolidColorBrush(&rgb(0), None)?;
                    Ok((t, b))
                })();
                match made {
                    Ok(t) => self.target = Some(t),
                    Err(_) => return false,
                }
                #[cfg(feature = "bench")]
                if let Some((t, _)) = &self.target {
                    crate::boot::mark(crate::boot::At::Target);
                    crate::boot::drawn_by(t);
                }
            }
            let (t, brush) = self.target.as_ref().unwrap();
            t.SetDpi(dpi, dpi);
            t.BeginDraw();
            draw(&Canvas { rt: t.cast().unwrap(), brush });
            crate::window::trace::mark("繪製");
            if t.EndDraw(None, None).is_err() {
                self.target = None;
                return false;
            }
            true
        }
    }
}

pub fn width(l: &IDWriteTextLayout) -> f32 {
    let mut m = DWRITE_TEXT_METRICS::default();
    let _ = unsafe { l.GetMetrics(&mut m) };
    m.widthIncludingTrailingWhitespace
}
/// Clusters as (first unit, units, x, width), left to right. Used where hit testing is not available.
fn clusters(l: &IDWriteTextLayout) -> Vec<(usize, usize, f32, f32)> {
    let mut n = 0;
    let _ = unsafe { l.GetClusterMetrics(None, &mut n) };
    let mut v = vec![DWRITE_CLUSTER_METRICS::default(); n as usize];
    if unsafe { l.GetClusterMetrics(Some(&mut v), &mut n) }.is_err() {
        return vec![];
    }
    let (mut at, mut x) = (0, 0.0);
    v.iter()
        .map(|c| {
            let r = (at, c.length as usize, x, c.width);
            at += c.length as usize;
            x += c.width;
            r
        })
        .collect()
}
fn locate(l: &IDWriteTextLayout, unit: usize) -> (f32, usize, usize) {
    let (mut x, mut y, mut m) = (0.0, 0.0, DWRITE_HIT_TEST_METRICS::default());
    if unsafe { l.HitTestTextPosition(unit as u32, false, &mut x, &mut y, &mut m) }.is_ok() {
        return (x, m.textPosition as usize, (m.length as usize).max(1));
    }
    let all = clusters(l);
    match all.iter().find(|c| unit < c.0 + c.1) {
        Some(c) => (c.2, c.0, c.1.max(1)),
        None => (all.last().map_or(0.0, |c| c.2 + c.3), unit, 1),
    }
}
/// X of a text position.
pub fn x_of(l: &IDWriteTextLayout, unit: usize) -> f32 {
    locate(l, unit).0
}
/// The cluster (start, length) at a text position.
pub fn cluster(l: &IDWriteTextLayout, unit: usize) -> (usize, usize) {
    let (_, a, n) = locate(l, unit);
    (a, n)
}
/// The caret position nearest to `x`.
pub fn unit_at(l: &IDWriteTextLayout, x: f32) -> usize {
    let (mut trailing, mut inside) = Default::default();
    let mut m = DWRITE_HIT_TEST_METRICS::default();
    if unsafe { l.HitTestPoint(x, 1.0, &mut trailing, &mut inside, &mut m) }.is_ok() {
        return m.textPosition as usize + if trailing.as_bool() { m.length as usize } else { 0 };
    }
    clusters(l).iter().take_while(|c| c.2 + c.3 / 2.0 <= x).last().map_or(0, |c| c.0 + c.1)
}

pub struct Canvas<'a> {
    rt: ID2D1RenderTarget,
    brush: &'a ID2D1SolidColorBrush,
}
impl Canvas<'_> {
    pub fn clear(&self, c: D2D1_COLOR_F) {
        unsafe { self.rt.Clear(Some(&c)) }
    }
    pub fn rect(&self, x: f32, y: f32, w: f32, h: f32, c: D2D1_COLOR_F) {
        unsafe {
            self.brush.SetColor(&c);
            self.rt.FillRectangle(&D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h }, self.brush);
        }
    }
    pub fn layout(&self, x: f32, y: f32, l: &IDWriteTextLayout, c: D2D1_COLOR_F) {
        unsafe {
            self.brush.SetColor(&c);
            self.rt.DrawTextLayout(Vector2 { X: x, Y: y }, l, self.brush, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
        }
    }
    pub fn text(&self, s: &str, f: &IDWriteTextFormat, x: f32, y: f32, w: f32, h: f32, c: D2D1_COLOR_F) {
        let t: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            self.brush.SetColor(&c);
            self.rt.DrawText(
                &t,
                f,
                &D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h },
                self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }
    pub fn clip(&self, x: f32, y: f32, w: f32, h: f32, f: impl FnOnce()) {
        unsafe {
            let r = D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h };
            self.rt.PushAxisAlignedClip(&r, D2D1_ANTIALIAS_MODE_ALIASED);
            f();
            self.rt.PopAxisAlignedClip();
        }
    }
}
