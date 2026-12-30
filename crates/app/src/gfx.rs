//! Direct2D and DirectWrite.
use crate::card::Card;
use crate::text::Marks;
use fastedit_core::theme::LIGHT as COLOR;
use fastedit_core::pieces::{self, Piece};
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Instant;
use windows::core::{w, Interface, Result};
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, HWND};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN;
use windows_numerics::Vector2;

/// Height of a line of interface text, which layouts centre it in.
const UI_LINE: f32 = 28.0;

pub struct Gfx {
    d2d: ID2D1Factory,
    shaper: Rc<Shaper>,
    hwnd: HWND,
    target: Option<Target>,
    /// What draws while the graphics card is not in use.
    base: D2D1_RENDER_TARGET_TYPE,
    pub card: Card,
    pub on_card: bool,
    ui: IDWriteTextFormat,
    labels: Vec<Label>,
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
            let (shaper, ui) = fonts(dw, font_size)?;
            let (line_height, char_width) = (shaper.line_height, shaper.char_width);
            let (base, card) = (D2D1_RENDER_TARGET_TYPE_SOFTWARE, Card::new());
            #[cfg(feature = "bench")]
            let (base, card) = crate::boot::drawing(base, card);
            let shaper = Rc::new(shaper);
            Ok(Gfx {
                d2d, shaper, hwnd, target: None, base, card, on_card: false,
                ui, labels: vec![], line_height, char_width, font_size,
            })
        }
    }

    /// Changes only what depends on the size: the factory and the target stay.
    pub fn set_font_size(&mut self, font_size: f32) -> Result<()> {
        let (shaper, ui) = fonts(self.shaper.dw.clone(), font_size)?;
        (self.line_height, self.char_width, self.font_size) = (shaper.line_height, shaper.char_width, font_size);
        (self.shaper, self.ui) = (Rc::new(shaper), ui);
        if let Some(t) = &mut self.target {
            t.buffer.invalidate();
        }
        self.labels.clear();
        Ok(())
    }

    pub fn layout(&self, text: &[u16]) -> Result<IDWriteTextLayout> {
        self.shaper.layout(text)
    }

    /// One line of interface text, as high as a tab.
    pub fn ui_layout(&self, s: &str) -> Option<IDWriteTextLayout> {
        let t: Vec<u16> = s.encode_utf16().collect();
        unsafe { self.shaper.dw.CreateTextLayout(&t, &self.ui, 1.0e6, UI_LINE) }.ok()
    }

    /// Interface text wrapped to `width`, with the size it takes.
    pub fn wrapped(&self, s: &str, width: f32) -> Option<(IDWriteTextLayout, (f32, f32))> {
        if !width.is_finite() || width <= 0.0 {
            return None;
        }
        let t: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            let l = self.shaper.dw.CreateTextLayout(&t, &self.ui, width, 1.0e4).ok()?;
            // Paths have few places to break at.
            l.SetWordWrapping(DWRITE_WORD_WRAPPING_CHARACTER).ok()?;
            l.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR).ok()?;
            let mut m = DWRITE_TEXT_METRICS::default();
            l.GetMetrics(&mut m).ok()?;
            Some((l, (m.widthIncludingTrailingWhitespace, m.height)))
        }
    }

    pub fn line(&self, text: Vec<u16>) -> Line {
        Line::new(self.shaper.clone(), text)
    }

    pub fn resize(&mut self, w: u32, h: u32) {
        // Even a successful Resize to the *same* size invalidates the pixels.
        if let Some(t) = &mut self.target {
            t.buffer.invalidate();
            if !t.resize(&pixels((w, h))) {
                self.target = None;
                if self.on_card {
                    self.leave_card();
                }
            }
        }
    }

    /// Drops the render target; the next frame makes a new one.
    #[cfg(feature = "bench")]
    pub fn release_target(&mut self) {
        self.target = None;
    }

    /// Draws with the graphics card from the next frame, or no longer does.
    #[cfg(feature = "bench")]
    pub fn set_card(&mut self, on: bool) {
        (self.on_card, self.target) = (on, None);
    }

    #[cfg(test)]
    pub fn pixel_size(&self) -> Option<(u32, u32)> {
        let s = unsafe { self.target.as_ref()?.rt.GetPixelSize() };
        Some((s.width, s.height))
    }

    /// Starts getting a target on the graphics card ready, if that is due.
    pub fn prepare_card(&mut self, size: (u32, u32), dpi: f32, now: Instant) {
        self.card.start(self.hwnd, size, dpi, self.font_size, now);
    }

    /// Takes over the prepared target, if there is one. What is on screen stays until
    /// the next frame, which should be drawn at once.
    pub fn switch(&mut self, size: (u32, u32)) -> bool {
        let Some(set) = self.card.take() else { return false };
        self.switch_to(set, size)
    }

    fn switch_to(&mut self, set: crate::card::Set, size: (u32, u32)) -> bool {
        let want = pixels(size);
        if unsafe { set.target.rt.GetPixelSize() } != want && !set.target.resize(&want) {
            self.card.failed();
            return false;
        }
        // The background warm-up never draws on this window target.
        self.target = Some(set.target);
        self.d2d = set.factory;
        self.on_card = true;
        self.card.active();
        true
    }

    fn leave_card(&mut self) {
        (self.on_card, self.target) = (false, None);
        self.card.lost();
    }

    pub(crate) fn has_frame(&self, dpi: f32) -> bool {
        self.target.as_ref().is_some_and(|t| t.buffer.ready(dpi))
    }

    /// Draws one frame. If the graphics card is lost, it is drawn again in software at
    /// once; a lost software target is rebuilt on the next frame.
    pub fn frame(&mut self, size: (u32, u32), dpi: f32, draw: impl Fn(&Canvas)) -> bool {
        unsafe {
            loop {
                if self.target.is_none() {
                    let kind = if self.on_card { self.card.kind } else { self.base };
                    match target(&self.d2d, self.hwnd, kind, size) {
                        Ok(t) => self.target = Some(t),
                        Err(_e) if self.on_card => {
                            #[cfg(feature = "bench")]
                            {
                                self.card.log.error = Some(_e.code().0);
                            }
                            self.leave_card();
                            continue;
                        }
                        Err(_) => return false,
                    }
                    #[cfg(feature = "bench")]
                    if let Some(t) = &self.target {
                        crate::boot::mark(crate::boot::At::Target);
                        crate::boot::drawn_by(&t.rt);
                    }
                }
                let Target { rt: t, brush, buffer, .. } = self.target.as_mut().unwrap();
                t.SetDpi(dpi, dpi);
                t.BeginDraw();
                crate::window::trace::mark(if self.on_card { "顯示卡起繪" } else { "軟體起繪" });
                let canvas = Canvas {
                    rt: t.cast().unwrap(), brush, dw: &self.shaper.dw, ui: &self.ui,
                    retained: buffer.ready(dpi), marks_complete: Cell::new(true),
                    labels: RefCell::new(&mut self.labels), used: Cell::new(0), faint: OnceCell::new(),
                };
                draw(&canvas);
                #[cfg(feature = "bench")]
                let start = Instant::now();
                let used = canvas.used.get();
                let marks_complete = canvas.marks_complete.get();
                drop(canvas);
                #[cfg(feature = "bench")]
                let released = Instant::now();
                self.labels.truncate(used);
                #[cfg(feature = "bench")]
                let trimmed = Instant::now();
                let end = t.EndDraw(None, None);
                #[cfg(feature = "bench")]
                {
                    let finished = Instant::now();
                    let kind = if self.on_card { self.card.kind } else { self.base };
                    let target = match kind {
                        D2D1_RENDER_TARGET_TYPE_HARDWARE => "顯示卡",
                        D2D1_RENDER_TARGET_TYPE_SOFTWARE => "軟體",
                        _ => "預設",
                    };
                    crate::process_usage::Submission {
                        target,
                        released: released - start,
                        trimmed: trimmed - released,
                        elapsed: finished - trimmed,
                        error: end.as_ref().err().map(|e| e.code().0),
                    }.record();
                }
                if end.is_ok() {
                    if !marks_complete {
                        buffer.invalidate();
                        return false;
                    }
                    if !matches!(buffer, BackBuffer::Discard) {
                        *buffer = BackBuffer::Ready(dpi);
                    }
                    return true;
                }
                if !self.on_card {
                    self.target = None;
                    return false;
                }
                self.leave_card();
            }
        }
    }
}

fn pixels((w, h): (u32, u32)) -> D2D_SIZE_U {
    D2D_SIZE_U { width: w.max(1), height: h.max(1) }
}

enum BackBuffer {
    Discard,
    Empty,
    /// DPI of the last successful frame on this target.
    Ready(f32),
}

impl BackBuffer {
    fn ready(&self, dpi: f32) -> bool {
        matches!(self, Self::Ready(previous) if *previous == dpi)
    }

    fn invalidate(&mut self) {
        if matches!(self, Self::Ready(_)) {
            *self = Self::Empty;
        }
    }
}

/// The pixel guarantee belongs to the particular target that was
/// created. A replacement cannot inherit it from another device.
pub struct Target {
    pub rt: ID2D1HwndRenderTarget,
    pub brush: ID2D1SolidColorBrush,
    buffer: BackBuffer,
    #[cfg(test)]
    fail_resize: bool,
}

impl Target {
    fn resize(&self, want: &D2D_SIZE_U) -> bool {
        #[cfg(test)]
        if self.fail_resize {
            return false;
        }
        // SAFETY: the target is live and the call reads only this pixel size.
        unsafe { self.rt.Resize(want) }.is_ok()
    }
}

#[cfg(test)]
impl Target {
    pub fn preserves_pixels(&self) -> bool {
        !matches!(self.buffer, BackBuffer::Discard)
    }
}

/// Prefer preserved pixels, but never require them of the driver.
pub fn target(
    d2d: &ID2D1Factory,
    hwnd: HWND,
    r#type: D2D1_RENDER_TARGET_TYPE,
    size: (u32, u32),
) -> Result<Target> {
    make_target(d2d, hwnd, r#type, size, true)
        .or_else(|_| make_target(d2d, hwnd, r#type, size, false))
}

fn make_target(
    d2d: &ID2D1Factory,
    hwnd: HWND,
    r#type: D2D1_RENDER_TARGET_TYPE,
    size: (u32, u32),
    retain: bool,
) -> Result<Target> {
    let kind = D2D1_RENDER_TARGET_PROPERTIES {
        r#type,
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_UNKNOWN, alphaMode: D2D1_ALPHA_MODE_UNKNOWN },
        ..Default::default()
    };
    let options = if retain { D2D1_PRESENT_OPTIONS_RETAIN_CONTENTS } else { D2D1_PRESENT_OPTIONS_NONE };
    let window = D2D1_HWND_RENDER_TARGET_PROPERTIES {
        hwnd,
        pixelSize: pixels(size),
        // Do not wait for vertical sync: a key press shows as soon as it is drawn.
        presentOptions: D2D1_PRESENT_OPTIONS_IMMEDIATELY | options,
    };
    unsafe {
        let t = d2d.CreateHwndRenderTarget(&kind, &window)?;
        let b = t.CreateSolidColorBrush(&rgb(0), None)?;
        Ok(Target {
            rt: t, brush: b, buffer: if retain { BackBuffer::Empty } else { BackBuffer::Discard },
            #[cfg(test)]
            fail_resize: false,
        })
    }
}

/// The status line and the background render target must use the same format.
pub(crate) fn ui_format(dw: &IDWriteFactory) -> Result<IDWriteTextFormat> {
    // SAFETY: the factory is live and both strings are static and nul-terminated.
    unsafe {
        let ui = dw.CreateTextFormat(
            w!("Microsoft JhengHei UI"), None, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL, 12.0, w!("zh-TW"),
        )?;
        ui.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        ui.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        Ok(ui)
    }
}

pub(crate) fn body_format(dw: &IDWriteFactory, font_size: f32) -> Result<IDWriteTextFormat> {
    // SAFETY: same lifetime requirements as ui_format.
    unsafe {
        dw.CreateTextFormat(
            w!("Consolas"), None, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL, font_size, w!("zh-TW"),
        )
    }
}

/// The text formats for a font size, with the widths that go with them.
fn fonts(dw: IDWriteFactory, font_size: f32) -> Result<(Shaper, IDWriteTextFormat)> {
    unsafe {
        let text = body_format(&dw, font_size)?;
        text.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        // One fixed height, so rows with Chinese do not jump.
        let line_height = (font_size * 1.4).round();
        text.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, line_height, line_height * 0.78)?;
        let ui = ui_format(&dw)?;
        #[cfg(feature = "bench")]
        crate::boot::mark(crate::boot::At::Formats);
        let mut shaper = Shaper { dw, text, line_height, char_width: 8.0, widths: Default::default() };
        shaper.char_width = width(&shaper.layout(&[b'0' as u16; 10])?) / 10.0;
        #[cfg(feature = "bench")]
        crate::boot::mark(crate::boot::At::Measured);
        shaper.text.SetIncrementalTabStop(shaper.char_width * 4.0)?;
        Ok((shaper, ui))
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
    cluster_metrics(&v, n)
}

fn cluster_metrics(metrics: &[DWRITE_CLUSTER_METRICS], n: u32) -> Vec<(usize, usize, f32, f32)> {
    let Some(v) = metrics.get(..n as usize) else { return vec![] };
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
fn hit_position(l: &IDWriteTextLayout, unit: usize) -> Option<(f32, DWRITE_HIT_TEST_METRICS)> {
    let (mut x, mut y, mut m) = (0.0, 0.0, DWRITE_HIT_TEST_METRICS::default());
    // SAFETY: the layout is live and the three outputs are local to this call.
    unsafe { l.HitTestTextPosition(unit as u32, false, &mut x, &mut y, &mut m) }.ok()?;
    Some((x, m))
}

/// Logical neighbours may occupy several disjoint visual ranges. Use the
/// same layout that draws the text, including its resolved reading order.
fn highlight(
    layout: &IDWriteTextLayout,
    start: usize,
    len: usize,
    fill: &mut impl FnMut(f32, f32),
) -> Option<()> {
    let (start, len) = (u32::try_from(start).ok()?, u32::try_from(len).ok()?);
    let hit = |out: &mut [DWRITE_HIT_TEST_METRICS], count: &mut u32| {
        // SAFETY: the binding supplies the slice length. Both outputs stay
        // live for the call and only the reported entries are read.
        unsafe { layout.HitTestTextRange(start, len, 0.0, 0.0, Some(out), count) }
    };
    let mut small = [DWRITE_HIT_TEST_METRICS::default(); 8];
    let mut extra = Vec::new();
    let mut count = 0;
    let ranges = match hit(&mut small, &mut count) {
        Ok(()) => &small[..],
        Err(e) if e.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult()
            && count as usize > small.len() && count <= len => {
            extra.try_reserve_exact(count as usize).ok()?;
            extra.resize(count as usize, DWRITE_HIT_TEST_METRICS::default());
            hit(&mut extra, &mut count).ok()?;
            &extra[..]
        }
        Err(_) => return None,
    };
    for m in ranges.get(..count as usize)? {
        if !m.left.is_finite() || !m.width.is_finite() || m.width < 0.0 {
            return None;
        }
        if m.width > 0.0 {
            fill(m.left, m.width);
        }
    }
    Some(())
}
fn locate(l: &IDWriteTextLayout, unit: usize) -> (f32, usize, usize) {
    if let Some((x, m)) = hit_position(l, unit) {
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
fn cluster(l: &IDWriteTextLayout, unit: usize) -> (usize, usize) {
    let (_, a, n) = locate(l, unit);
    (a, n)
}
/// The caret position nearest to `x`.
fn unit_at(l: &IDWriteTextLayout, x: f32) -> usize {
    let (mut trailing, mut inside) = Default::default();
    let mut m = DWRITE_HIT_TEST_METRICS::default();
    if unsafe { l.HitTestPoint(x, 1.0, &mut trailing, &mut inside, &mut m) }.is_ok() {
        return m.textPosition as usize + if trailing.as_bool() { m.length as usize } else { 0 };
    }
    clusters(l).iter().take_while(|c| c.2 + c.3 / 2.0 <= x).last().map_or(0, |c| c.0 + c.1)
}

// Stands in for a failing DirectWrite: text holding this unit is not laid out.
#[cfg(test)]
thread_local!(static FAIL_LAYOUT: Cell<Option<u16>> = const { Cell::new(None) });

/// What laying out rows needs. Another font size makes another one, and new widths.
struct Shaper {
    dw: IDWriteFactory,
    text: IDWriteTextFormat,
    line_height: f32,
    char_width: f32,
    /// Advance of each character seen in a simple piece.
    widths: RefCell<HashMap<u16, f32>>,
}
impl Shaper {
    fn layout(&self, text: &[u16]) -> Result<IDWriteTextLayout> {
        #[cfg(test)]
        if FAIL_LAYOUT.get().is_some_and(|unit| text.contains(&unit)) {
            return Err(windows::Win32::Foundation::E_OUTOFMEMORY.into());
        }
        unsafe { self.dw.CreateTextLayout(text, &self.text, 1.0e6, self.line_height) }
    }

    /// Width of a simple piece without laying it out: unknown characters are measured
    /// together, once. `None` if they do not come back as one cluster each.
    fn sum(&self, text: &[u16]) -> Option<f32> {
        let mut widths = self.widths.borrow_mut();
        if let Some(w) = text.iter().try_fold(0.0f32, |x, u| widths.get(u).map(|w| x + *w)) {
            return Some(w);
        }
        let mut new: Vec<u16> = text.iter().filter(|u| !widths.contains_key(u)).copied().collect();
        new.sort_unstable();
        new.dedup();
        let found = clusters(&self.layout(&new).ok()?);
        if found.len() != new.len() || found.iter().any(|c| c.1 != 1) {
            return None;
        }
        widths.extend(new.iter().zip(&found).map(|(&u, c)| (u, c.3)));
        Some(text.iter().map(|u| widths[u]).sum())
    }

    /// A guess for text that DirectWrite would not lay out.
    fn estimate(&self, text: &[u16]) -> f32 {
        let widths = self.widths.borrow();
        text.iter().map(|u| widths.get(u).copied().unwrap_or(self.char_width)).sum()
    }
}

#[derive(Default)]
struct PieceCache {
    layout: OnceCell<Option<IDWriteTextLayout>>,
    bounded: OnceCell<bool>,
    // Only a successful sum of simple character widths. Never an estimate
    // or a subtraction of two rounded positions from another line.
    advance: Cell<Option<f32>>,
}

/// Even without a layout there is never a caret inside a surrogate pair.
fn fallback_cluster(text: &[u16], unit: usize) -> (usize, usize) {
    let at = unit.min(text.len());
    let pair = |i: usize| matches!(text.get(i), Some(0xd800..=0xdbff))
        && matches!(text.get(i + 1), Some(0xdc00..=0xdfff));
    if at > 0 && pair(at - 1) { (at - 1, 2) } else if pair(at) { (at, 2) } else { (at, 1) }
}

/// The shown text of a row. A long one is laid out piece by piece, only where needed.
pub struct Line {
    shaper: Rc<Shaper>,
    text: Vec<u16>,
    pieces: Vec<Piece>,
    cache: Vec<PieceCache>,
    /// X of the pieces measured so far, then of the end of the last of them.
    starts: RefCell<Vec<f32>>,
    selection_failed: Cell<bool>,
    /// What is drawn differently; empty unless the view sets it.
    pub marks: Marks,
}
impl Line {
    /// A row DirectWrite cannot lay out is still a row: see `layout_failed`.
    fn new(shaper: Rc<Shaper>, text: Vec<u16>) -> Line {
        let pieces = pieces::for_display(&text);
        let cache: Vec<_> = pieces.iter().map(|_| PieceCache::default()).collect();
        if pieces.len() == 1 {
            let _ = cache[0].layout.set(shaper.layout(&text).ok());
        }
        Line {
            shaper, text, pieces, cache, starts: RefCell::new(vec![0.0]),
            selection_failed: Cell::new(false), marks: Marks::default(),
        }
    }

    /// A narrow repaint needs a bound on the ink of every row, including
    /// neighbours outside the clip. Never shape extra pieces to get one.
    pub fn stays_near_row(&self) -> bool {
        self.text.is_empty() || (self.pieces.len() == 1 && self.pieces[0].simple && self.bounded(0))
    }

    pub fn stays_near_segmented_row(&self, x: f32, bounds: (f32, f32)) -> bool {
        let (from, to) = self.visible_range(x, bounds);
        self.pieces.len() > 1 && self.pieces.iter().all(|p| p.simple)
            && self.visible_pieces(from, to).all(|k| self.bounded(k))
    }

    fn bounded(&self, k: usize) -> bool {
        *self.cache[k].bounded.get_or_init(|| {
            let Some(layout) = self.layout(k) else { return false };
            // SAFETY: the immutable layout has a box exactly one line high.
            let Ok(m) = (unsafe { layout.GetOverhangMetrics() }) else { return false };
            let limit = self.shaper.line_height * 0.5;
            [m.top, m.bottom].iter().all(|d| d.is_finite() && *d <= limit)
        })
    }

    /// Only lend immutable layouts and their simple advances. Each row
    /// adds those widths to its own prefix. Selection and composition
    /// belong to the view and do not enter the cache.
    pub fn reuse(&self, old: &Line) {
        if self.pieces.len() < 2 || std::ptr::eq(self, old) || !Rc::ptr_eq(&self.shaper, &old.shaper) {
            return;
        }
        for (k, (p, q)) in self.pieces.iter().zip(&old.pieces).enumerate() {
            let (here, prior) = (&self.cache[k], &old.cache[k]);
            if !p.simple || !q.simple || here.layout.get().is_some() {
                continue;
            }
            // Horizontally scrolled-off pieces can have a measured
            // advance without ever needing a layout. Skip failed layouts.
            let advance = prior.advance.get();
            let layout = match prior.layout.get() {
                Some(Some(layout)) => Some(layout),
                None if advance.is_some() => None,
                _ => continue,
            };
            if self.text[p.start..p.end] != old.text[q.start..q.end] {
                continue;
            }
            if advance.is_some() {
                here.advance.set(advance);
            }
            if let Some(layout) = layout {
                let _ = here.layout.set(Some(layout.clone()));
                #[cfg(feature = "bench")]
                crate::key_timing::record_piece(p.end - p.start, true);
            }
        }
    }

    fn layout(&self, k: usize) -> Option<&IDWriteTextLayout> {
        let p = self.pieces[k];
        self.cache[k].layout.get_or_init(|| {
            #[cfg(feature = "bench")]
            crate::key_timing::record_piece(p.end - p.start, false);
            self.shaper.layout(&self.text[p.start..p.end]).ok()
        }).as_ref()
    }

    pub fn layout_failed(&self) -> bool {
        self.selection_failed.get() || self.cache.iter().any(|entry| matches!(entry.layout.get(), Some(None)))
    }

    /// The row supplies ordered, clipped UTF-16 positions. Segmentation
    /// excludes reordered rows, so it never requires shaping hidden pieces.
    pub fn selection(&self, from: usize, to: usize, eol: f32, mut fill: impl FnMut(f32, f32)) {
        if self.pieces.len() > 1 || self.pieces[0].simple {
            let x = self.x_of(from);
            let width = self.x_of(to) - x + eol;
            if width > 0.0 {
                fill(x, width);
            }
            return;
        }
        if from < to && self.layout(0).and_then(|l| highlight(l, from, to - from, &mut fill)).is_none() {
            self.selection_failed.set(true);
            return;
        }
        // The paragraph break follows the visual row, even if the last
        // logical character is inside a right-to-left run.
        if eol > 0.0 {
            fill(self.start(1), eol);
        }
    }

    /// X of piece `k`, or of the end of the row if there are `k` pieces.
    fn start(&self, k: usize) -> f32 {
        let mut starts = self.starts.borrow_mut();
        while starts.len() <= k {
            let j = starts.len() - 1;
            let p = self.pieces[j];
            let t = &self.text[p.start..p.end];
            let advance = &self.cache[j].advance;
            let simple = advance.get().or_else(|| {
                let w = if p.simple { self.shaper.sum(t) } else { None };
                advance.set(w);
                w
            });
            let w = simple.unwrap_or_else(|| self.layout(j).map_or_else(|| self.shaper.estimate(t), width));
            let next = starts[j] + w;
            starts.push(next);
        }
        starts[k]
    }

    /// The piece holding a text position; the last one for the end of the row.
    fn piece(&self, unit: usize) -> usize {
        self.pieces.partition_point(|p| p.start <= unit) - 1
    }

    /// X of a text position. That of the end is the width of the row.
    pub fn x_of(&self, unit: usize) -> f32 {
        let unit = unit.min(self.text.len());
        if self.pieces.len() > 1 && unit >= self.text.len() {
            return self.start(self.pieces.len());
        }
        let k = self.piece(unit);
        let (x, from) = (self.start(k), self.pieces[k].start);
        // Where pieces meet is known without laying anything out.
        if self.pieces.len() > 1 && unit == from {
            return x;
        }
        x + self.layout(k).map_or_else(|| {
            let edge = fallback_cluster(&self.text, unit).0.max(from);
            self.shaper.estimate(&self.text[from..edge])
        }, |l| x_of(l, unit - from))
    }

    /// The cluster (start, length) at a text position.
    pub fn cluster(&self, unit: usize) -> (usize, usize) {
        let unit = unit.min(self.text.len());
        let k = self.piece(unit);
        let from = self.pieces[k].start;
        self.layout(k).map_or_else(|| fallback_cluster(&self.text, unit), |l| {
            let (s, n) = cluster(l, unit - from);
            (from + s, n)
        })
    }

    /// The caret position nearest to `x`.
    pub fn unit_at(&self, x: f32) -> usize {
        let mut k = 0;
        while k + 1 < self.pieces.len() && self.start(k + 1) <= x {
            k += 1;
        }
        let (p, x) = (self.pieces[k], x - self.start(k));
        match self.layout(k) {
            Some(l) => p.start + unit_at(l, x),
            None => {
                // Estimate each advance once, in the same order as x_of.
                let widths = self.shaper.widths.borrow();
                let mut end = 0.0;
                let mut unit = p.start;
                while unit < p.end {
                    let next = unit + fallback_cluster(&self.text, unit).1;
                    let start = end;
                    for u in &self.text[unit..next] {
                        end += widths.get(u).copied().unwrap_or(self.shaper.char_width);
                    }
                    if x.is_nan() || x < start + (end - start) * 0.5 {
                        break;
                    }
                    unit = next;
                }
                unit
            }
        }
    }

    fn visible_range(&self, x: f32, (left, right): (f32, f32)) -> (f32, f32) {
        // Glyphs may reach a little outside their advance.
        let spare = self.shaper.line_height;
        (left - x - spare, right - x + spare)
    }

    fn visible_pieces(&self, from: f32, to: f32) -> impl Iterator<Item = usize> + '_ {
        let whole = self.pieces.len() == 1;
        (0..self.pieces.len())
            .take_while(move |&k| whole || self.start(k) < to)
            .filter(move |&k| whole || self.start(k + 1) > from)
    }

    /// Layouts, with their x, of the pieces that reach into `from..to`. A whole row always does.
    fn shown(&self, from: f32, to: f32) -> impl Iterator<Item = (Piece, f32, &IDWriteTextLayout)> {
        self.visible_pieces(from, to).filter_map(move |k| Some((self.pieces[k], self.start(k), self.layout(k)?)))
    }

    #[cfg(any(test, feature = "bench"))]
    pub(crate) fn laid_out(&self) -> usize {
        self.cache.iter().filter(|entry| entry.layout.get().is_some()).count()
    }
}

// DirectWrite layouts are independent of the Direct2D target. Keep only
// short, single-line UI labels from the last frame, once per window.
const LABELS: usize = 256;
pub(crate) const LABEL_BYTES: usize = 512;
struct Label {
    text: String,
    size: (f32, f32),
    layout: IDWriteTextLayout,
}

pub struct Canvas<'a> {
    rt: ID2D1RenderTarget,
    pub retained: bool,
    marks_complete: Cell<bool>,
    brush: &'a ID2D1SolidColorBrush,
    dw: &'a IDWriteFactory,
    ui: &'a IDWriteTextFormat,
    labels: RefCell<&'a mut Vec<Label>>,
    used: Cell<usize>,
    /// For stand-ins and look-alike spaces, made when a row first needs it.
    faint: OnceCell<Option<ID2D1SolidColorBrush>>,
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
    pub fn stroke(&self, from: (f32, f32), to: (f32, f32), c: D2D1_COLOR_F, width: f32) {
        let at = |p: (f32, f32)| Vector2 { X: p.0, Y: p.1 };
        unsafe {
            self.brush.SetColor(&c);
            self.rt.DrawLine(at(from), at(to), self.brush, width, None);
        }
    }
    pub fn dot(&self, x: f32, y: f32, radius: f32, c: D2D1_COLOR_F) {
        let e = D2D1_ELLIPSE { point: Vector2 { X: x, Y: y }, radiusX: radius, radiusY: radius };
        unsafe {
            self.brush.SetColor(&c);
            self.rt.FillEllipse(&e, self.brush);
        }
    }
    pub fn layout(&self, x: f32, y: f32, l: &IDWriteTextLayout, c: D2D1_COLOR_F) {
        unsafe { self.brush.SetColor(&c) };
        self.draw_layout(x, y, l);
    }
    fn draw_layout(&self, x: f32, y: f32, l: &IDWriteTextLayout) {
        unsafe { self.rt.DrawTextLayout(Vector2 { X: x, Y: y }, l, self.brush, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT) };
    }
    /// Draws a row starting at `x`, as far as it shows between `left` and `right`.
    pub fn line(&self, x: f32, y: f32, l: &Line, c: D2D1_COLOR_F, bounds: (f32, f32)) {
        let (from, to) = l.visible_range(x, bounds);
        let marks = &l.marks;
        unsafe { self.brush.SetColor(&c) };
        for (p, at, piece) in l.shown(from, to) {
            let first = marks.stand_ins.partition_point(|r| r.end <= p.start);
            let spaces = marks.spaces.partition_point(|&i| i < p.start);
            let stand_ins = marks.stand_ins[first..].iter().take_while(|r| r.start < p.end);
            let mut spaces = marks.spaces[spaces..].iter().take_while(|&&i| i < p.end).peekable();
            let mut runs = stand_ins.peekable();
            let marked = runs.peek().is_some();
            let faint = (marked || spaces.peek().is_some())
                .then(|| self.faint.get_or_init(|| unsafe { self.rt.CreateSolidColorBrush(&rgb(COLOR.faint), None) }.ok()).as_ref())
                .flatten();
            // Drawing effects retain the target's brush. Keep them on a temporary
            // layout only for visible pieces with stand-ins. Even a failed effect
            // leaves the shared layout intact and usable on the next device.
            let decorated = faint.filter(|_| marked).and_then(|brush| {
                let local = l.shaper.layout(&l.text[p.start..p.end]).ok()?;
                for r in runs {
                    let (start, end) = (r.start.max(p.start), r.end.min(p.end));
                    if start >= end {
                        continue;
                    }
                    let range = DWRITE_TEXT_RANGE {
                        startPosition: (start - p.start) as u32,
                        length: (end - start) as u32,
                    };
                    // SAFETY: this layout and its brush are local to the current draw.
                    unsafe { local.SetDrawingEffect(brush, range) }.ok()?;
                }
                Some(local)
            });
            if (marked && decorated.is_none()) || (spaces.peek().is_some() && faint.is_none()) {
                self.marks_complete.set(false);
            }
            self.draw_layout(x + at, y, decorated.as_ref().unwrap_or(piece));
            if let Some(brush) = faint {
                for &i in spaces {
                    // The next character's leading edge can be at the far
                    // end of a right-to-left run, or in another piece.
                    let Some((_, hit)) = hit_position(piece, i - p.start) else {
                        self.marks_complete.set(false);
                        continue;
                    };
                    let mid = x + at + hit.left + hit.width / 2.0;
                    let point = Vector2 { X: mid, Y: y + l.shaper.line_height / 2.0 };
                    // SAFETY: a live brush of this target.
                    unsafe { self.rt.FillEllipse(&D2D1_ELLIPSE { point, radiusX: 1.2, radiusY: 1.2 }, brush) };
                }
            }
        }
    }
    /// The slot is only a hint. Check the exact text and rectangle even
    /// when a find bar, a wrapped line or a status message comes and goes.
    fn label(&self, s: &str, size: (f32, f32)) -> Option<IDWriteTextLayout> {
        let slot = self.used.get();
        if slot >= LABELS || s.len() > LABEL_BYTES { return None }
        let mut labels = self.labels.borrow_mut();
        let same = labels.get(slot).is_some_and(|l| l.text == s && l.size == size);
        if !same {
            let t: Vec<u16> = s.encode_utf16().collect();
            // SAFETY: DirectWrite copies this slice, using its exact length.
            let layout = unsafe { self.dw.CreateTextLayout(&t, self.ui, size.0, size.1) }.ok()?;
            let next = Label { text: s.to_owned(), size, layout };
            match labels.get_mut(slot) {
                Some(old) => *old = next,
                None => labels.push(next),
            }
        }
        #[cfg(feature = "bench")]
        crate::window::trace::label(Some(same));
        self.used.set(slot + 1);
        Some(labels[slot].layout.clone())
    }

    /// Preserve the slots used for line numbers above the status labels.
    /// A prior layout failure may have left fewer slots than numbers.
    pub fn keep_numbers(&self, count: usize) {
        self.used.set(count.min(self.labels.borrow().len()));
    }

    pub fn text(&self, s: &str, x: f32, y: f32, w: f32, h: f32, c: D2D1_COLOR_F) {
        if s.is_empty() || !(w > 0.0 && h > 0.0 && [x, y, x + w, y + h].into_iter().all(f32::is_finite)) {
            return;
        }
        #[cfg(feature = "bench")]
        let started = Instant::now();
        let layout = self.label(s, (w, h));
        #[cfg(feature = "bench")]
        crate::window::trace::layout_time(started);
        // SAFETY: all resources are live for this frame. Preserve DrawText's
        // natural measurements and clipping, also on a software redraw.
        unsafe {
            self.brush.SetColor(&c);
            if let Some(layout) = layout {
                self.rt.DrawTextLayout(Vector2 { X: x, Y: y }, &layout, self.brush, D2D1_DRAW_TEXT_OPTIONS_CLIP);
                return;
            }
            #[cfg(feature = "bench")]
            crate::window::trace::label(None);
            let t: Vec<u16> = s.encode_utf16().collect();
            self.rt.DrawText(
                &t,
                self.ui,
                &D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h },
                self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }
    pub fn clip(&self, x: f32, y: f32, w: f32, h: f32, f: impl FnOnce()) {
        // The window can shrink past the gutter during a tab drag.
        let r = D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h };
        if !(r.right > x && r.bottom > y && [x, y, r.right, r.bottom].into_iter().all(f32::is_finite)) {
            return;
        }
        unsafe {
            self.rt.PushAxisAlignedClip(&r, D2D1_ANTIALIAS_MODE_ALIASED);
            f();
            self.rt.PopAxisAlignedClip();
        }
    }
}

/// A hidden window to draw into.
#[cfg(test)]
pub fn test_window(w: i32, h: i32) -> HWND {
    use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, WINDOW_EX_STYLE, WS_POPUP};
    let (ex, class) = (WINDOW_EX_STYLE(0), w!("STATIC"));
    unsafe { CreateWindowExW(ex, class, None, WS_POPUP, 0, 0, w, h, None, None, None, None) }.unwrap()
}

/// Keep the owner alive until the target is dropped, also on test failure.
#[cfg(test)]
pub(crate) fn owned_test_window(w: i32, h: i32) -> (HWND, impl Drop) {
    struct Window(HWND);
    impl Drop for Window {
        fn drop(&mut self) {
            // SAFETY: the test owns this STATIC window on its creating thread.
            let result = unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyWindow(self.0) };
            if !std::thread::panicking() {
                result.unwrap();
            }
        }
    }
    let hwnd = test_window(w, h);
    (hwnd, Window(hwnd))
}

#[cfg(test)]
mod retained;

#[cfg(test)]
mod tests {
    use super::*;
    use fastedit_core::pieces::WHOLE;

    fn gfx() -> Gfx {
        Gfx::new(HWND::default(), 15.0).unwrap()
    }

    #[test]
    fn selected_runs_cover_exactly_the_selected_character_centres() {
        let many = "abc אבגד ".repeat(24);
        for size in [12.0, 17.5, 30.0] {
            let g = Gfx::new(HWND::default(), size).unwrap();
            for (text, from, to) in [
                ("abc אבגד xyz", 2, 5), ("אבגד", 1, 3), ("中 אבגד", 2, 6),
                (many.as_str(), 2, many.encode_utf16().count() - 4),
            ] {
                let line = g.line(text.encode_utf16().collect());
                let mut spans = vec![];
                line.selection(from, to, 0.0, |x, w| spans.push((x, x + w)));
                assert!(!line.layout_failed());
                let layout = line.layout(0).unwrap();
                for unit in 0..line.text.len() {
                    let (_, m) = hit_position(layout, unit).unwrap();
                    let x = m.left + m.width / 2.0;
                    let painted = spans.iter().filter(|&&(a, b)| a <= x && x < b).count();
                    assert_eq!(painted, usize::from((from..to).contains(&unit)), "{size} {text} {unit}");
                }
                let end = line.text.len();
                let mut newline = vec![];
                line.selection(end, end, 5.0, |x, w| newline.push((x, w)));
                assert_eq!(newline, [(width(layout), 5.0)]);
            }
        }
    }

    #[test]
    fn an_oversized_glyph_excludes_even_a_simple_row_from_a_narrow_repaint() {
        let g = gfx();
        let line = g.line(vec![b'W' as u16]);
        assert!(line.pieces.len() == 1 && line.pieces[0].simple);
        let layout = line.layout(0).unwrap();
        // SAFETY: test-only layout, before its first use or measurement.
        // One valid character in a box that stays exactly one line high.
        let m = unsafe {
            layout.SetFontSize(160.0, DWRITE_TEXT_RANGE { startPosition: 0, length: 1 }).unwrap();
            layout.GetOverhangMetrics().unwrap()
        };
        assert!(m.top.max(m.bottom) > g.line_height * 0.5);
        assert!(!line.stays_near_row());
    }

    #[test]
    fn narrow_repaint_checks_exactly_the_visible_pieces_including_overhang() {
        let g = gfx();
        let line = g.line(repeat("W"));
        let k = line.pieces.len() - 1;
        let x = line.start(k);
        assert!(line.stays_near_segmented_row(0.0, (0.0, 500.0)));
        assert!(line.cache[k].layout.get().is_none());
        let layout = line.layout(k).unwrap();
        // SAFETY: private test layout with at least one character,
        // before the overhang of this piece is measured.
        unsafe { layout.SetFontSize(160.0, DWRITE_TEXT_RANGE { startPosition: 0, length: 1 }).unwrap() };
        assert!(!line.stays_near_segmented_row(-x, (0.0, 500.0)));
        assert!(line.stays_near_segmented_row(0.0, (0.0, 500.0)));
    }

    fn repeat(s: &str) -> Vec<u16> {
        s.encode_utf16().cycle().take(2048).collect()
    }
    /// Rows of about 2,048 units; never ending inside a surrogate pair.
    fn rows() -> Vec<Vec<u16>> {
        let parts = ["a", "W", " ", ".", "中", "文", "，", "\t", "é", "e\u{301}", "😀", "\u{2400}", "\u{2421}", "\u{2424}"];
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let mut rows: Vec<Vec<u16>> = [
            "0123456789 abcdefghij, WMil. ",
            "交易編號=123 處理完成 elapsed=45ms ",
            "id\t金額\t12345\t完成 ok\t",
            "ok 😀 e\u{301} 葛\u{E0100} ❤\u{FE0F} 👨\u{200D}👩 done ",
            "abc אבגד 123 العربية xyz ",
            "a\u{2400}b\u{2401}\u{241B}[0m\u{2421}\u{2424} ",
        ]
        .into_iter()
        .map(|s| {
            let n = s.encode_utf16().count();
            s.repeat(2048 / n).encode_utf16().collect()
        })
        .collect();
        for kinds in [7, parts.len()] {
            let mut s = String::new();
            while s.encode_utf16().count() < 2048 {
                s.push_str(parts[next(kinds)]);
            }
            rows.push(s.encode_utf16().collect());
        }
        rows
    }

    #[test]
    fn label_reuse_requires_equal_text_size_and_format_and_is_bounded() {
        let (hwnd, _window) = owned_test_window(480, 120);
        let mut g = gfx();
        g.hwnd = hwnd;
        let draw = |g: &mut Gfx, text: &str, w: f32, h: f32| {
            assert!(g.frame((480, 120), 96.0, |c| {
                c.clear(rgb(0xFFFFFF));
                c.text("24", 0.0, 0.0, 40.0, 18.0, rgb(0));
                c.text(text, 0.0, 48.0, w, h, rgb(0));
            }));
        };
        draw(&mut g, "正在建立本機副本 3%", 240.0, 22.0);
        let line = g.labels[0].layout.clone();
        let initial = g.labels[1].layout.clone();
        for _ in 0..100 {
            draw(&mut g, "正在建立本機副本 3%", 240.0, 22.0);
            assert_eq!(g.labels.len(), 2);
            assert_eq!(g.labels[0].layout, line);
            assert_eq!(g.labels[1].layout, initial);
        }
        draw(&mut g, "正在建立本機副本 4%", 240.0, 22.0);
        assert_eq!(g.labels[0].layout, line);
        assert_ne!(g.labels[1].layout, initial);
        let next = g.labels[1].layout.clone();
        draw(&mut g, "正在建立本機副本 4%", 230.0, 22.0);
        assert_ne!(g.labels[1].layout, next);
        let narrow = g.labels[1].layout.clone();
        draw(&mut g, "正在建立本機副本 4%", 230.0, 24.0);
        assert_ne!(g.labels[1].layout, narrow);
        draw(&mut g, &"a".repeat(LABEL_BYTES + 1), 230.0, 24.0);
        assert_eq!(g.labels.len(), 1);
        g.set_font_size(18.0).unwrap();
        assert!(g.labels.is_empty());
        draw(&mut g, "", 0.0, 0.0);
        assert_ne!(g.labels[0].layout, line);
        assert!(g.frame((480, 120), 144.0, |c| {
            for n in 0..LABELS + 8 {
                c.text(&n.to_string(), 0.0, 0.0, 40.0, 18.0, rgb(0));
            }
        }));
        assert_eq!(g.labels.len(), LABELS);
        assert!(g.frame((480, 120), 96.0, |c| c.clear(rgb(0xFFFFFF))));
        assert!(g.labels.is_empty());
    }

    #[test]
    fn another_font_size_keeps_the_target() {
        let (hwnd, _window) = owned_test_window(200, 100);
        let mut g = gfx();
        g.hwnd = hwnd;
        let draw = |g: &mut Gfx| assert!(g.frame((200, 100), 96.0, |c| c.clear(rgb(0xFFFFFF))));
        draw(&mut g);
        let kept = |g: &Gfx| (g.d2d.as_raw(), g.target.as_ref().unwrap().rt.as_raw());
        let (was, height) = (kept(&g), g.line_height);
        g.set_font_size(20.0).unwrap();
        draw(&mut g);
        assert_eq!(kept(&g), was);
        assert!(g.line_height > height && g.font_size == 20.0);
    }

    #[cfg(feature = "bench")]
    #[test]
    fn failing_to_create_the_card_target_records_the_error_before_fallback() {
        // Neither target can draw to a null window.
        let mut g = gfx();
        g.card.kind = D2D1_RENDER_TARGET_TYPE_DEFAULT;
        g.on_card = true;
        g.card.active();
        assert!(!g.frame((200, 100), 96.0, |_| panic!("unexpected target")));
        assert!(!g.on_card);
        assert!(g.card.log.error.is_some_and(|e| e < 0));
    }

    #[test]
    fn a_frame_lost_on_the_card_is_drawn_again_in_software() {
        let (hwnd, _window) = owned_test_window(200, 100);
        let mut g = gfx();
        g.hwnd = hwnd;
        // Stands for having moved to the card.
        g.card.kind = D2D1_RENDER_TARGET_TYPE_DEFAULT;
        g.on_card = true;
        g.card.active();
        assert!(g.frame((200, 100), 96.0, |c| {
            assert!(!c.retained);
            c.clear(rgb(0xFFFFFF));
        }));
        assert!(g.on_card);
        let preserves = g.target.as_ref().unwrap().preserves_pixels();
        let drawn = std::cell::Cell::new(0);
        assert!(g.frame((200, 100), 96.0, |c| {
            assert_eq!(c.retained, drawn.get() == 0 && preserves);
            drawn.set(drawn.get() + 1);
            c.text("副本", 0.0, 0.0, 100.0, 22.0, rgb(0));
            // A clip left open makes EndDraw fail, as a lost device does.
            if drawn.get() == 1 {
                let r = D2D_RECT_F { left: 0.0, top: 0.0, right: 1.0, bottom: 1.0 };
                unsafe { c.rt.PushAxisAlignedClip(&r, D2D1_ANTIALIAS_MODE_ALIASED) };
            }
        }));
        assert_eq!(drawn.get(), 2);
        assert_eq!(g.labels.len(), 1);
        assert_eq!(g.labels[0].text, "副本");
        assert!(!g.on_card && g.target.is_some());
        assert!(g.frame((200, 100), 96.0, |c| {
            assert!(c.retained);
            c.clear(rgb(0xFFFFFF));
        }));
    }

    #[test]
    fn pieces_match_one_layout() {
        let g = gfx();
        let mut cut = 0;
        for (row, text) in rows().into_iter().enumerate() {
            assert!(text.len() > WHOLE);
            let whole = g.layout(&text).unwrap();
            let line = g.line(text.clone());
            cut += (line.pieces.len() > 1) as usize;
            let mut at: Vec<usize> = clusters(&whole).iter().map(|c| c.0).collect();
            assert!(!at.is_empty());
            at.push(text.len());
            for u in at {
                let (got, want) = (line.x_of(u), x_of(&whole, u));
                assert!((got - want).abs() <= 0.5, "row {row} unit {u}: x {got}, whole {want}");
                if u < text.len() {
                    assert_eq!(line.cluster(u), cluster(&whole, u), "row {row} unit {u}");
                }
            }
        }
        // All but the right-to-left row.
        assert!(cut >= 6, "only {cut} rows were cut");
    }

    #[test]
    fn hits_match_one_layout() {
        let g = gfx();
        for (row, text) in rows().into_iter().enumerate() {
            let whole = g.layout(&text).unwrap();
            let line = g.line(text.clone());
            let end = width(&whole);
            let mut xs = vec![-10.0, end + 100.0];
            for k in 0..line.pieces.len() {
                let (a, b) = (line.start(k), line.start(k + 1));
                for d in [-9.0, -3.0, -1.0, 1.0, 3.0, 9.0] {
                    xs.push(a + d);
                }
                xs.extend((1..8).map(|i| a + (b - a) * i as f32 / 8.0 + 0.3));
            }
            for x in xs {
                let (got, want) = (line.unit_at(x), unit_at(&whole, x));
                if got != want {
                    let middle = (x_of(&whole, got) + x_of(&whole, want)) / 2.0;
                    assert!((x - middle).abs() <= 0.5, "row {row} at {x}: unit {got}, whole {want}");
                }
            }
        }
    }

    #[test]
    fn reuse_checks_each_piece_and_never_crosses_font_sizes() {
        let mut g = gfx();
        let text = repeat("紀錄 id=004 code=closed 2026/01/01 ok ");
        let old = g.line(text.clone());
        let drawn = old.shown(0.0, 5600.0).count();
        assert!(drawn >= 3 && drawn < old.pieces.len());
        let mut changed = text;
        changed.insert(0, b'x' as u16);
        changed.pop();
        changed[250] = b'?' as u16;
        let new = g.line(changed.clone());
        new.reuse(&old);
        assert!(new.laid_out() > 0 && new.laid_out() < drawn);
        for (k, slot) in new.cache.iter().enumerate() {
            let Some(Some(l)) = slot.layout.get() else { continue };
            let (p, q) = (old.pieces[k], new.pieces[k]);
            assert_eq!(old.text[p.start..p.end], new.text[q.start..q.end]);
            assert_eq!(l.as_raw(), old.layout(k).unwrap().as_raw());
        }
        let all = g.layout(&changed).unwrap();
        for i in 0..=changed.len() {
            assert!((new.x_of(i) - x_of(&all, i)).abs() <= 0.5);
        }
        g.set_font_size(18.0).unwrap();
        let zoomed = g.line(changed);
        zoomed.reuse(&new);
        assert_eq!(zoomed.laid_out(), 0);
        assert!(zoomed.cache.iter().all(|entry| entry.advance.get().is_none()));
    }

    #[test]
    fn reused_widths_match_a_fresh_line_after_the_prefix_changes_width() {
        let g = gfx();
        let mut text = repeat("abc 速度 1234    ");
        text.pop();
        let old = g.line(text.clone());
        let drawn = old.shown(0.0, 8000.0).count();
        assert!(drawn > 3);
        text.insert(0, '寬' as u16);
        let new = g.line(text.clone());
        let fresh = g.line(text.clone());
        new.reuse(&old);
        assert_eq!(new.laid_out(), drawn - 1);
        assert!(new.cache[0].advance.get().is_none());
        for (k, entry) in new.cache.iter().enumerate().take(drawn).skip(1) {
            assert!(entry.advance.get().is_some());
            assert_eq!(entry.advance.get(), old.cache[k].advance.get());
        }
        assert!(old.start(1) < new.start(1));
        for u in 0..=text.len() {
            let x = fresh.x_of(u);
            assert_eq!(new.x_of(u), x);
            if u < text.len() {
                assert_eq!(new.cluster(u), fresh.cluster(u));
            }
            for px in [x - 1.0, x, x + 1.0] {
                assert_eq!(new.unit_at(px), fresh.unit_at(px));
            }
        }
        for (from, to) in [(0.0, 1200.0), (5000.0, 6000.0), (9500.0, 12_000.0)] {
            let xs = |line: &Line| line.shown(from, to).map(|(_, at, _)| at).collect::<Vec<_>>();
            assert_eq!(xs(&new), xs(&fresh));
        }
    }

    #[test]
    fn widths_left_of_the_viewport_do_not_need_a_layout_to_be_reused() {
        let g = gfx();
        let mut text = repeat("abc 紀錄 1234    ");
        let old = g.line(text.clone());
        let left = old.x_of(text.len()) - 1100.0;
        assert!(old.shown(left, left + 900.0).count() > 0);
        assert!(old.cache[0].layout.get().is_none());
        text[300] = '新' as u16;
        text[1950] = '字' as u16;
        let new = g.line(text.clone());
        let fresh = g.line(text);
        new.reuse(&old);
        assert!(new.cache[0].advance.get().is_some());
        assert!(new.cache[new.piece(300)].advance.get().is_none());
        assert!(new.cache[new.piece(1950)].advance.get().is_none());
        let positions = |line: &Line| line.shown(left, left + 900.0).map(|(_, x, _)| x).collect::<Vec<_>>();
        assert_eq!(positions(&new), positions(&fresh));
        assert_eq!(new.x_of(1950), fresh.x_of(1950));
        assert_eq!(new.unit_at(left), fresh.unit_at(left));
        assert!(new.cache[0].layout.get().is_none());
    }

    #[test]
    fn reuse_ignores_failed_and_already_populated_slots() {
        let g = gfx();
        let text = repeat("abc");
        let old = g.line(text.clone());
        old.cache[0].layout.set(None).unwrap();
        assert!(old.start(1) > 0.0 && old.cache[0].advance.get().is_some());
        let _ = old.layout(1).unwrap();
        let _ = old.layout(2).unwrap();
        let line = g.line(text[..900].to_vec());
        let first = line.layout(1).unwrap().as_raw();
        line.reuse(&old);
        assert!(line.cache[0].layout.get().is_none());
        assert!(line.cache[0].advance.get().is_none());
        assert_eq!(line.layout(1).unwrap().as_raw(), first);
        assert_eq!(line.layout(2).unwrap().as_raw(), old.layout(2).unwrap().as_raw());
    }

    #[test]
    fn far_right_lays_out_only_what_shows() {
        let g = gfx();
        for s in ["0123456789 abcdefghij ", "交易編號=123 處理完成 elapsed=45ms "] {
            let line = g.line(repeat(s));
            assert!(line.pieces.len() > 4);
            let end = line.x_of(line.text.len());
            assert!(end > 10_000.0);
            assert_eq!(line.laid_out(), 0);
            let shown: Vec<f32> = line.shown(end - 1000.0, end + 20.0).map(|p| p.1).collect();
            assert!(!shown.is_empty() && shown[0] > 0.0);
            assert_eq!(line.laid_out(), shown.len());
            assert!(shown.len() <= 2, "{} pieces for 1,000 DIP", shown.len());
            assert!(line.cache[0].layout.get().is_none());
        }
    }
}
