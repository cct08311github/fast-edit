//! A frame as a list of shapes. Widgets write it, `d2d` draws it, tests read it.
//! Edges and line widths are put on whole device pixels here.
use crate::icons::{self, Icon};
use crate::theme::Theme;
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
    /// Also check directly populated fields before using them as device coordinates.
    pub(crate) fn valid(&self) -> bool {
        self.w >= 0.0 && self.h >= 0.0 && [self.x, self.y, self.right(), self.bottom()].into_iter().all(f32::is_finite)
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
    /// Shrunk by `d` on every side, or grown if `d` is negative.
    pub fn inset(&self, d: f32) -> Rect {
        Rect::new(self.x + d, self.y + d, self.w - 2.0 * d, self.h - 2.0 * d)
    }
}

/// The few text sizes there are.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Font {
    /// Secondary text, shortcuts and tooltips.
    Small,
    /// Ordinary text.
    Body,
    /// Headings.
    Title,
}

impl Font {
    /// Size in DIPs.
    pub fn size(self) -> f32 {
        match self {
            Font::Small => 12.0,
            Font::Body => 13.0,
            Font::Title => 16.0,
        }
    }
    /// Line height in DIPs, roomy enough for Chinese.
    pub fn line(self) -> f32 {
        match self {
            Font::Small => 18.0,
            Font::Body => 20.0,
            Font::Title => 24.0,
        }
    }
}

/// Where text sits across its rectangle.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[allow(missing_docs)]
pub enum Align {
    Start,
    Center,
    End,
}

/// A run of text. One line is centred down its rectangle and ends in an ellipsis if it
/// does not fit; wrapped text starts at the top.
#[derive(Clone, PartialEq, Debug)]
pub struct Text {
    /// Where it goes.
    pub rect: Rect,
    /// What it says.
    pub text: String,
    /// Its size.
    pub font: Font,
    /// Its colour.
    pub color: u32,
    /// Where it sits across.
    pub align: Align,
    /// Whether it continues on further lines.
    pub wrap: bool,
    /// Byte ranges to make stand out, on character boundaries.
    pub marked: Vec<Range<usize>>,
}

impl Text {
    /// One left aligned line.
    pub fn new(rect: Rect, text: &str, font: Font, color: u32) -> Text {
        let text = text.char_indices().nth(MOST_CHARS).map_or(text, |(at, _)| &text[..at]).to_string();
        Text { rect, text, font, color, align: Align::Start, wrap: false, marked: vec![] }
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
    /// Lets it take several lines.
    pub fn wrapped(mut self) -> Text {
        self.wrap = true;
        self
    }
    /// Marks byte ranges; those that do not fit the kept text are left out.
    pub fn marked(mut self, ranges: &[Range<usize>]) -> Text {
        let t = &self.text;
        let fits = |r: &&Range<usize>| r.start < r.end && t.is_char_boundary(r.start) && t.is_char_boundary(r.end);
        self.marked = ranges.iter().filter(fits).cloned().collect();
        self
    }
}

/// One thing to draw.
#[derive(Clone, PartialEq, Debug)]
pub enum Shape {
    /// A filled rectangle, with rounded corners if `radius` is above zero.
    Fill {
        /// Where.
        rect: Rect,
        /// Corner radius.
        radius: f32,
        /// Colour.
        color: u32,
        /// Whether it tells something by itself, and so needs 3:1 against what is behind.
        mark: bool,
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

    /// Unwrapped width including bold matches. Simple renderers may use
    /// their normal width; the list also clips the title before the detail.
    fn text_width(&self, text: &Text) -> f32 {
        self.measure(&text.text, text.font, None).0
    }
}

/// Collects the shapes of one frame.
pub struct Painter<'a> {
    /// The colours to draw with.
    pub theme: Theme,
    scale: f32,
    measure: &'a dyn Measure,
    shapes: Vec<Shape>,
}

impl<'a> Painter<'a> {
    /// `scale` is device pixels per DIP: the window's DPI divided by 96.
    pub fn new(theme: Theme, scale: f32, measure: &'a dyn Measure) -> Painter<'a> {
        let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        Painter { theme, scale, measure, shapes: vec![] }
    }

    /// The shapes collected, in drawing order.
    pub fn finish(self) -> Vec<Shape> {
        self.shapes
    }

    /// See [`Measure::measure`].
    pub fn measure(&self, text: &str, font: Font, wrap: Option<f32>) -> (f32, f32) {
        self.measure.measure(text, font, wrap)
    }

    pub(crate) fn text_width(&self, text: &Text) -> f32 {
        self.measure.text_width(text)
    }

    fn at(&self, v: f32) -> f32 {
        (v * self.scale).round() / self.scale
    }

    /// Moves every edge to the nearest device pixel.
    pub fn snap(&self, r: Rect) -> Rect {
        let (x, y) = (self.at(r.x), self.at(r.y));
        Rect::new(x, y, self.at(r.right()) - x, self.at(r.bottom()) - y)
    }

    /// Whole device pixels contained in the given bounds, even at fractional DPI.
    pub(crate) fn inside(&self, r: Rect) -> Rect {
        // A snapped edge converted back from DIPs may straddle its pixel by
        // a rounding error (e.g. 31 / 1.75 * 1.75). Leave genuine fractions alone.
        let pixels = |v: f32| {
            let px = v * self.scale;
            if (px - px.round()).abs() < 0.001 { px.round() } else { px }
        };
        let start = |v| pixels(v).ceil() / self.scale;
        let end = |v| pixels(v).floor() / self.scale;
        let (x, y) = (start(r.x), start(r.y));
        Rect::new(x, y, end(r.right()) - x, end(r.bottom()) - y)
    }

    /// A line width of `dips` as whole device pixels, never none.
    pub fn line_width(&self, dips: f32) -> f32 {
        // The small addition keeps 1.999999 from becoming one pixel.
        (dips * self.scale + 0.001).floor().max(1.0) / self.scale
    }

    fn push_fill(&mut self, rect: Rect, radius: f32, color: u32, mark: bool) {
        let rect = self.snap(rect);
        self.shapes.push(Shape::Fill { rect, radius, color, mark });
    }

    /// A background.
    pub fn fill(&mut self, rect: Rect, radius: f32, color: u32) {
        self.push_fill(rect, radius, color, false);
    }

    /// A filled shape that carries meaning, such as a thumb or a selection bar.
    pub fn mark(&mut self, rect: Rect, radius: f32, color: u32) {
        self.push_fill(rect, radius, color, true);
    }

    /// A decorative separator one DIP thick, rounded down to whole pixels.
    pub fn hairline(&mut self, x: f32, y: f32, w: f32) {
        let h = self.line_width(1.0);
        let rect = Rect { h, ..self.snap(Rect::new(x, y, w, 0.0)) };
        self.shapes.push(Shape::Fill { rect, radius: 0.0, color: self.theme.line, mark: false });
    }

    /// An outline of `width` DIPs just inside `rect`.
    pub fn frame(&mut self, rect: Rect, radius: f32, width: f32, color: u32) {
        let (rect, width) = (self.snap(rect), self.line_width(width));
        self.shapes.push(Shape::Frame { rect, radius, color, width });
    }

    /// The keyboard focus ring: 2 DIPs, one clear of the control.
    pub fn focus_ring(&mut self, rect: Rect, radius: f32) {
        self.frame(rect.inset(-3.0), radius + 3.0, 2.0, self.theme.accent);
    }

    /// An icon centred in `rect`.
    pub fn icon(&mut self, rect: Rect, icon: Icon, color: u32) {
        let x = self.at(rect.x + (rect.w - icons::SIZE) / 2.0);
        let y = self.at(rect.y + (rect.h - icons::SIZE) / 2.0);
        self.shapes.push(Shape::Icon { x, y, icon, color });
    }

    /// Text, unless there is nothing to show or no room for it.
    pub fn text(&mut self, mut text: Text) {
        if !text.text.is_empty() && text.rect.w > 0.0 && text.rect.h > 0.0 {
            // Only the corner moves: a width rounded down would cut measured text.
            (text.rect.x, text.rect.y) = (self.at(text.rect.x), self.at(text.rect.y));
            self.shapes.push(Shape::Text(text));
        }
    }

    /// Keeps what `draw` adds inside `rect`.
    pub fn clip(&mut self, rect: Rect, draw: impl FnOnce(&mut Painter<'a>)) {
        let rect = self.snap(rect);
        self.shapes.push(Shape::Clip(rect));
        draw(self);
        self.shapes.push(Shape::Unclip);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::LIGHT;

    #[test]
    fn unusable_scales_fall_back_to_one() {
        let r = Rect::new(1.3, 2.8, 3.5, 4.9);
        let at_one = Painter::new(LIGHT, 1.0, &Fixed).snap(r);
        for scale in [0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let p = Painter::new(LIGHT, scale, &Fixed);
            assert_eq!(p.snap(r), at_one);
            assert_eq!(p.line_width(1.0), 1.0);
        }
    }

    struct Fixed;
    impl Measure for Fixed {
        fn measure(&self, _: &str, f: Font, _: Option<f32>) -> (f32, f32) {
            (0.0, f.line())
        }
    }

    #[test]
    fn edges_and_lines_fall_on_whole_pixels() {
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
            let mut p = Painter::new(LIGHT, scale, &Fixed);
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
    fn inside_preserves_aligned_edges_but_excludes_partial_pixels() {
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
            let p = Painter::new(LIGHT, scale, &Fixed);
            for px in -200..=200 {
                let v = px as f32 / scale;
                let aligned = p.snap(Rect::new(v, v, 64.0 / scale, 70.0 / scale));
                assert_eq!(p.inside(aligned), aligned, "{px} at {scale}");
            }
            let r = Rect::new(0.25 / scale, -0.75 / scale, 5.5 / scale, 9.0 / scale);
            let inside = p.inside(r);
            assert_eq!((inside.x, inside.y), (1.0 / scale, 0.0));
            assert!((inside.right() * scale - 5.0).abs() < 0.001);
            assert!((inside.bottom() * scale - 8.0).abs() < 0.001);
        }
    }

    #[test]
    fn long_and_empty_text() {
        let r = Rect::new(0.0, 0.0, 10.0, 20.0);
        let long = "字".repeat(1_000_000);
        let t = Text::new(r, &long, Font::Body, 0).marked(&[0..3, 1..3, 3..9_999_999]);
        assert_eq!(t.text.chars().count(), MOST_CHARS);
        assert_eq!(t.marked.len(), 1);
        assert_eq!(t.marked[0], 0..3);
        let emoji = Text::new(r, "甲📝乙", Font::Body, 0).marked(&[3..7, 4..7, 7..10]);
        assert_eq!(emoji.marked, [3..7, 7..10]);
        let mut p = Painter::new(LIGHT, 1.0, &Fixed);
        p.text(Text::new(r, "", Font::Body, 0));
        p.text(Text::new(Rect::new(0.0, 0.0, -5.0, 20.0), "a", Font::Body, 0));
        assert!(p.finish().is_empty());
    }
}
