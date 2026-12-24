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

/// Fails a test that hands a secret to the measurement that may remember it.
pub(crate) struct NoMemory;

impl Measure for NoMemory {
    fn measure(&self, text: &str, _: Font, _: Option<f32>) -> (f32, f32) {
        assert!(!text.contains('秘'), "a secret was measured to be remembered");
        (10.0, 18.0)
    }
    fn measure_sensitive(&self, text: &str, font: Font, wrap: Option<f32>) -> (f32, f32) {
        Fake.measure(text, font, wrap)
    }
}
