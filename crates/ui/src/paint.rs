//! A frame as a list of shapes. Widgets write it, `d2d` draws it, tests read it.
//! Edges and line widths are put on whole device pixels here.
use crate::icons::{self, Icon};
use crate::theme::{Theme, FOCUS};
use std::fmt;
use std::ops::Range;

/// The most characters one piece of text keeps; far more than any window shows.
const MOST_CHARS: usize = 2048;

/// A rectangle in DIPs.
#[derive(Clone, Copy, PartialEq, Default, Debug)]
#[allow(missing_docs)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    /// From the top left corner and the size; a negative size becomes zero.
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w: w.max(0.0), h: h.max(0.0) }
    }
    /// X of the right edge.
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    /// Y of the bottom edge.
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
    /// Whether a point is inside; the right and bottom edges are not.
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }
    /// Whether it can be drawn: finite, also at its far edges, and not inside out.
    pub(crate) fn is_drawable(&self) -> bool {
        self.is_finite() && self.w >= 0.0 && self.h >= 0.0 && self.right().is_finite() && self.bottom().is_finite()
    }

    pub(crate) fn is_finite(&self) -> bool {
        [self.x, self.y, self.w, self.h].iter().all(|v| v.is_finite())
    }
    /// Shrunk by `d` on every side, or grown if `d` is negative.
    pub fn inset(&self, d: f32) -> Rect {
        Rect::new(self.x + d, self.y + d, self.w - 2.0 * d, self.h - 2.0 * d)
    }
}

/// The few text styles there are.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum Font {
    /// Secondary text, shortcuts and tooltips.
    Small,
    /// Ordinary text.
    Body,
    /// Headings.
    Title,
    /// Body size with every character as wide as the next: codes and passwords.
    Mono,
}

impl Font {
    /// Size in DIPs.
    pub fn size(self) -> f32 {
        match self {
            Font::Small => fast_look::SMALL,
            Font::Body | Font::Mono => fast_look::TEXT,
            Font::Title => fast_look::TITLE,
        }
    }
    /// Line height in DIPs, roomy enough for Chinese.
    pub fn line(self) -> f32 {
        match self {
            Font::Small => 18.0,
            Font::Body | Font::Mono => 20.0,
            Font::Title => 24.0,
        }
    }
}

/// Where text sits across its rectangle.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[allow(missing_docs)]
#[non_exhaustive]
pub enum Align {
    Start,
    Center,
    End,
}

/// A run of text. One line is centred down its rectangle and ends in an ellipsis if it
/// does not fit; wrapped text starts at the top.
///
/// Text from outside is made safe to show here, once: characters that reorder their
/// neighbours and control characters become visible marks, and what is longer than any
/// window shows is cut off with an ellipsis.
#[derive(Clone, PartialEq)]
pub struct Text {
    rect: Rect,
    text: String,
    font: Font,
    color: u32,
    align: Align,
    wrap: bool,
    sensitive: bool,
    marked: Vec<Range<usize>>,
    /// From which byte of the source a shift applies, and by how much.
    shifts: Vec<(usize, isize)>,
    /// How many bytes of the source are kept.
    kept: usize,
}

/// What stands for a character that must not reach the screen as it is; `None` if
/// nothing does.
fn shown(c: char, next: Option<char>, wrap: bool) -> Option<char> {
    Some(match c {
        '\n' if wrap => c,
        // Of a Windows line end, the line feed says it all.
        '\r' if wrap && next == Some('\n') => return None,
        '\n' | '\u{2028}' | '\u{2029}' => '\u{23CE}',
        // Bidirectional controls.
        '\u{202A}'..='\u{202E}'
        | '\u{206A}'..='\u{206F}'
        | '\u{2066}'..='\u{2069}'
        | '\u{200E}'
        | '\u{200F}'
        | '\u{061C}' => '\u{FFFD}',
        // The control pictures.
        '\0'..='\u{1F}' => char::from_u32(0x2400 + c as u32).unwrap_or('\u{FFFD}'),
        '\u{7F}' => '\u{2421}',
        '\u{80}'..='\u{9F}' => '\u{FFFD}',
        _ => c,
    })
}

impl Text {
    fn build(rect: Rect, source: &str, font: Font, color: u32, wrap: bool) -> Text {
        let mut text = String::new();
        let (mut shifts, mut shift, mut kept, mut count) = (vec![], 0isize, 0, 0);
        let mut chars = source.chars().peekable();
        while let Some(c) = chars.next() {
            if count == MOST_CHARS - 1 && chars.peek().is_some() {
                text.push('\u{2026}');
                break;
            }
            let out = shown(c, chars.peek().copied(), wrap);
            kept += c.len_utf8();
            let change = out.map_or(0, char::len_utf8) as isize - c.len_utf8() as isize;
            if change != 0 {
                shift += change;
                shifts.push((kept, shift));
            }
            text.extend(out);
            count += 1;
        }
        let align = Align::Start;
        Text { rect, text, font, color, align, wrap, sensitive: false, marked: vec![], shifts, kept }
    }
    /// One left aligned line.
    pub fn new(rect: Rect, text: &str, font: Font, color: u32) -> Text {
        Text::build(rect, text, font, color, false)
    }
    /// Text that may take several lines; its line feeds are kept.
    pub fn wrapped(rect: Rect, text: &str, font: Font, color: u32) -> Text {
        Text::build(rect, text, font, color, true)
    }
    /// Centres it across.
    pub fn centered(mut self) -> Text {
        self.align = Align::Center;
        self
    }
    /// Puts it against the right edge.
    pub fn end(mut self) -> Text {
        self.align = Align::End;
        self
    }
    /// Keeps the renderer from remembering it.
    pub fn sensitive(mut self) -> Text {
        self.sensitive = true;
        self
    }
    /// Marks byte ranges of the text as it was given; a range that does not lie on
    /// character boundaries of what is kept is left out.
    pub fn marked(mut self, ranges: &[Range<usize>]) -> Text {
        let moved = |at: usize| {
            let shift = self.shifts.iter().rev().find(|s| s.0 <= at).map_or(0, |s| s.1);
            at.checked_add_signed(shift).filter(|&at| self.text.is_char_boundary(at))
        };
        let fit = |r: &Range<usize>| {
            let (start, end) = (moved(r.start)?, moved(r.end)?);
            (r.start < r.end && r.end <= self.kept && start < end).then_some(start..end)
        };
        self.marked = ranges.iter().filter_map(fit).collect();
        self
    }

    /// Where it goes.
    pub fn rect(&self) -> Rect {
        self.rect
    }
    /// What is shown.
    pub fn text(&self) -> &str {
        &self.text
    }
    /// Its style.
    pub fn font(&self) -> Font {
        self.font
    }
    /// Its colour.
    pub fn color(&self) -> u32 {
        self.color
    }
    /// Where it sits across.
    pub fn align(&self) -> Align {
        self.align
    }
    /// Whether it continues on further lines.
    pub fn wraps(&self) -> bool {
        self.wrap
    }
    /// Whether it must not be remembered.
    pub fn is_sensitive(&self) -> bool {
        self.sensitive
    }
    /// Byte ranges of [`Text::text`] to make stand out.
    pub fn marks(&self) -> &[Range<usize>] {
        &self.marked
    }
}

/// The content stays out: it may be someone's.
impl fmt::Debug for Text {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_struct("Text").field("rect", &self.rect).field("font", &self.font).finish_non_exhaustive()
    }
}

/// One thing to draw.
#[derive(Clone, PartialEq, Debug)]
#[non_exhaustive]
pub enum Shape {
    /// A filled rectangle, with rounded corners if `radius` is above zero.
    Fill {
        /// Where.
        rect: Rect,
        /// Corner radius.
        radius: f32,
        /// Colour.
        color: u32,
    },
    /// An outline lying just inside `rect`.
    Frame {
        /// Its outer edge.
        rect: Rect,
        /// Corner radius.
        radius: f32,
        /// Colour.
        color: u32,
        /// Line width.
        width: f32,
    },
    /// An icon with its top left corner at x, y.
    Icon {
        /// Left edge.
        x: f32,
        /// Top edge.
        y: f32,
        /// Which one.
        icon: Icon,
        /// Colour.
        color: u32,
    },
    /// Text.
    Text(Text),
    /// Drawing from here on stays inside the rectangle, until the matching `Unclip`.
    Clip(Rect),
    /// Ends the last `Clip`.
    Unclip,
}

/// Tells how much room text takes. `d2d::Renderer` implements it.
pub trait Measure {
    /// Width and height of `text` on one line, or wrapped to `wrap` if given.
    fn measure(&self, text: &str, font: Font, wrap: Option<f32>) -> (f32, f32);
    /// The same for text that must not be remembered.
    fn measure_sensitive(&self, text: &str, font: Font, wrap: Option<f32>) -> (f32, f32) {
        self.measure(text, font, wrap)
    }
}

/// Collects the shapes of one frame.
pub struct Painter<'a> {
    /// The colours to draw with.
    pub theme: Theme,
    scale: f32,
    measure: &'a dyn Measure,
    shapes: Vec<Shape>,
    /// Which shapes tell something by themselves, and so need 3:1 against what is behind.
    #[cfg(test)]
    pub(crate) marks: Vec<usize>,
}

impl<'a> Painter<'a> {
    /// `scale` is device pixels per DIP: the window's DPI divided by 96.
    pub fn new(theme: Theme, scale: f32, measure: &'a dyn Measure) -> Painter<'a> {
        let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        Painter {
            theme,
            scale,
            measure,
            shapes: vec![],
            #[cfg(test)]
            marks: vec![],
        }
    }

    /// The shapes collected, in drawing order.
    pub fn finish(self) -> Vec<Shape> {
        self.shapes
    }

    /// See [`Measure::measure`].
    pub fn measure(&self, text: &str, font: Font, wrap: Option<f32>) -> (f32, f32) {
        self.measure.measure(text, font, wrap)
    }

    /// See [`Measure::measure_sensitive`].
    pub fn measure_sensitive(&self, text: &str, font: Font, wrap: Option<f32>) -> (f32, f32) {
        self.measure.measure_sensitive(text, font, wrap)
    }

    fn at(&self, v: f32) -> f32 {
        (v * self.scale).round() / self.scale
    }

    /// Moves every edge to the nearest device pixel.
    pub fn snap(&self, r: Rect) -> Rect {
        let (x, y) = (self.at(r.x), self.at(r.y));
        Rect::new(x, y, self.at(r.right()) - x, self.at(r.bottom()) - y)
    }

    /// The rectangle on whole pixels, if both it and they can be drawn. It is checked
    /// as given: snapping turns a size that is no number into none.
    fn placed(&self, r: Rect) -> Option<Rect> {
        let snapped = self.snap(r);
        (r.is_drawable() && snapped.is_drawable()).then_some(snapped)
    }

    /// A line width of `dips` as whole device pixels, never none.
    pub fn line_width(&self, dips: f32) -> f32 {
        // The small addition keeps 1.999999 from becoming one pixel.
        (dips * self.scale + 0.001).floor().max(1.0) / self.scale
    }

    /// A background.
    pub fn fill(&mut self, rect: Rect, radius: f32, color: u32) {
        if let Some(rect) = self.placed(rect) {
            let radius = if radius.is_finite() { radius } else { 0.0 };
            self.shapes.push(Shape::Fill { rect, radius, color });
        }
    }

    /// A filled shape that carries meaning, such as a thumb or a selection bar.
    pub fn mark(&mut self, rect: Rect, radius: f32, color: u32) {
        #[cfg(test)]
        let before = self.shapes.len();
        self.fill(rect, radius, color);
        #[cfg(test)]
        if self.shapes.len() > before {
            self.marks.push(before);
        }
    }

    /// A decorative separator one DIP thick, rounded down to whole pixels.
    pub fn hairline(&mut self, x: f32, y: f32, w: f32) {
        let h = self.line_width(1.0);
        let rect = Rect { h, ..self.snap(Rect::new(x, y, w, 0.0)) };
        if rect.is_drawable() && [x, y, w].iter().all(|v| v.is_finite()) && w >= 0.0 {
            self.shapes.push(Shape::Fill { rect, radius: 0.0, color: self.theme.line });
        }
    }

    /// An outline of `width` DIPs just inside `rect`.
    pub fn frame(&mut self, rect: Rect, radius: f32, width: f32, color: u32) {
        let (Some(rect), true) = (self.placed(rect), width.is_finite()) else { return };
        let width = self.line_width(width);
        {
            let radius = if radius.is_finite() { radius } else { 0.0 };
            self.shapes.push(Shape::Frame { rect, radius, color, width });
        }
    }

    /// The keyboard focus ring, one DIP clear of the control.
    pub fn focus_ring(&mut self, rect: Rect, radius: f32) {
        self.frame(rect.inset(-FOCUS - 1.0), radius + FOCUS + 1.0, FOCUS, self.theme.accent);
    }

    /// An icon centred in `rect`.
    pub fn icon(&mut self, rect: Rect, icon: Icon, color: u32) {
        let x = self.at(rect.x + (rect.w - icons::SIZE) / 2.0);
        let y = self.at(rect.y + (rect.h - icons::SIZE) / 2.0);
        if x.is_finite() && y.is_finite() {
            self.shapes.push(Shape::Icon { x, y, icon, color });
        }
    }

    /// Text, unless there is nothing to show or no room for it.
    pub fn text(&mut self, mut text: Text) {
        if !text.text.is_empty() && text.rect.is_drawable() && text.rect.w > 0.0 && text.rect.h > 0.0 {
            // Only the corner moves: a width rounded down would cut measured text.
            (text.rect.x, text.rect.y) = (self.at(text.rect.x), self.at(text.rect.y));
            if text.rect.is_drawable() {
                self.shapes.push(Shape::Text(text));
            }
        }
    }

    /// Keeps what `draw` adds inside `rect`. For a rectangle that cannot be drawn
    /// nothing is added and `draw` is not called.
    pub fn clip(&mut self, rect: Rect, draw: impl FnOnce(&mut Painter<'a>)) {
        let Some(rect) = self.placed(rect) else { return };
        self.shapes.push(Shape::Clip(rect));
        draw(self);
        self.shapes.push(Shape::Unclip);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::LIGHT;

    use crate::fake::Fake;
    #[test]
    fn edges_and_lines_fall_on_whole_pixels() {
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
            let mut p = Painter::new(LIGHT, scale, &Fake);
            p.fill(Rect::new(3.0, 5.0, 101.0, 27.0), 0.0, 0);
            p.frame(Rect::new(3.3, 5.7, 101.0, 27.0), 4.0, 1.0, 0);
            p.hairline(1.0, 9.3, 50.0);
            for shape in p.finish() {
                let (r, line) = match shape {
                    Shape::Fill { rect, .. } => (rect, None),
                    Shape::Frame { rect, width, .. } => (rect, Some(width)),
                    _ => unreachable!(),
                };
                for v in [r.x, r.y, r.right(), r.bottom()].into_iter().chain(line) {
                    assert!((v * scale - (v * scale).round()).abs() < 0.001, "{v} at {scale}");
                }
                assert!(line.is_none_or(|w| w * scale >= 0.999));
                assert!(r.h * scale >= 0.999);
            }
        }
    }

    #[test]
    fn long_and_empty_text() {
        let r = Rect::new(0.0, 0.0, 10.0, 20.0);
        let long = "字".repeat(1_000_000);
        let t = Text::new(r, &long, Font::Body, 0).marked(&[0..3, 1..3, 3..9_999_999]);
        assert_eq!(t.text.chars().count(), MOST_CHARS);
        assert!(t.text.ends_with("字…"));
        assert_eq!(t.marked, std::slice::from_ref(&(0..3)));
        let exact = "a".repeat(MOST_CHARS);
        assert_eq!(Text::new(r, &exact, Font::Body, 0).text, exact);
        let mut p = Painter::new(LIGHT, 1.0, &Fake);
        p.text(Text::new(r, "", Font::Body, 0));
        p.text(Text::new(Rect::new(0.0, 0.0, -5.0, 20.0), "a", Font::Body, 0));
        assert!(p.finish().is_empty());
    }

    #[test]
    fn outside_text_shows_what_it_holds() {
        let r = Rect::default();
        let name = "a\u{202E}gpj.exe\tx\r\ny\u{85}z\u{2066}\u{200F}\u{061C}";
        let one = Text::new(r, name, Font::Body, 0);
        assert_eq!(one.text, "a\u{FFFD}gpj.exe\u{2409}x\u{240D}\u{23CE}y\u{FFFD}z\u{FFFD}\u{FFFD}\u{FFFD}");
        let many = Text::wrapped(r, name, Font::Body, 0);
        assert!(many.text.contains("x\ny"));
        // Ranges of the source follow their characters.
        let at = |s: &str| name.find(s).map(|a| a..a + s.len()).unwrap();
        for t in [Text::new(r, name, Font::Body, 0), Text::wrapped(r, name, Font::Body, 0)] {
            let t = t.marked(&[at("gpj"), at("y"), at("z")]);
            let marked: Vec<&str> = t.marks().iter().map(|m| &t.text()[m.clone()]).collect();
            assert_eq!(marked, ["gpj", "y", "z"]);
        }
        // Inside a character: left out.
        let inside = name.find('\u{85}').unwrap() + 1;
        assert!(Text::new(r, name, Font::Body, 0)
            .marked(std::slice::from_ref(&(inside..inside + 1)))
            .marks()
            .is_empty());
        assert!(!format!("{:?}", Text::new(r, "密碼", Font::Body, 0)).contains('密'));
    }

    #[test]
    fn a_scale_that_is_no_number_is_one() {
        for scale in [0.0, -2.0, f32::NAN, f32::INFINITY] {
            let mut p = Painter::new(LIGHT, scale, &Fake);
            p.fill(Rect::new(1.0, 2.0, 3.0, 4.0), 0.0, 0);
            assert!(matches!(p.finish()[..], [Shape::Fill { rect, .. }] if rect == Rect::new(1.0, 2.0, 3.0, 4.0)));
        }
    }

    #[test]
    fn what_is_no_number_is_not_drawn() {
        let mut p = Painter::new(LIGHT, 1.5, &Fake);
        let good = Rect::new(0.0, 0.0, 10.0, 10.0);
        for n in [f32::NAN, f32::INFINITY, f32::MAX, -f32::MAX] {
            for bad in [Rect::new(n, 0.0, 5.0, 5.0), Rect { x: 0.0, y: 0.0, w: n, h: -1.0 }] {
                p.fill(bad, 2.0, 0);
                p.mark(bad, 2.0, 0);
                p.frame(bad, 2.0, 1.0, 0);
                p.icon(bad, Icon::Plus, 0);
                p.text(Text::new(bad, "a", Font::Body, 0));
                p.clip(bad, |p| p.fill(good, 0.0, 0));
                p.hairline(bad.x, bad.y, bad.w);
            }
        }
        p.frame(good, 0.0, f32::INFINITY, 0);
        for shape in p.finish() {
            // An icon centred in a huge but finite place is the one thing left.
            assert!(matches!(shape, Shape::Icon { x, y, .. } if x.is_finite() && y.is_finite()), "{shape:?}");
        }
    }

    #[test]
    fn deprecated_format_controls_show_too() {
        let t = Text::new(Rect::default(), "a\u{206A}\u{206F}", Font::Body, 0);
        assert_eq!(t.text, "a\u{FFFD}\u{FFFD}");
    }
}
