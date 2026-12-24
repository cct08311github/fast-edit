//! The stand-in for text measuring that the tests use: Chinese characters as wide as
//! the size, ASCII about half, lines as high as the font's.
use super::paint::{Font, Measure};

pub(crate) struct Fake;

impl Measure for Fake {
    fn measure(&self, text: &str, font: Font, wrap: Option<f32>) -> (f32, f32) {
        let w: f32 = text.chars().map(|c| if c.is_ascii() { font.size() * 0.55 } else { font.size() }).sum();
        let lines = wrap.map_or(1.0, |room| (w / room.max(1.0)).ceil().max(1.0));
        (wrap.map_or(w, |room| w.min(room)), lines * font.line())
    }
}
