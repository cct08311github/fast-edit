//! The shapes reach the screen: drawn into a bitmap, and again on a new device.
#![cfg(windows)]
use fast_ui::d2d::Renderer;
use fast_ui::paint::{Font, Measure, Painter, Rect, Shape};
use fast_ui::theme::{DARK, LIGHT};

#[path = "../examples/gallery/offscreen.rs"]
mod offscreen;
#[allow(dead_code)]
#[path = "../examples/gallery/scene.rs"]
mod scene;

fn draw(renderer: &Renderer, shapes: &[Shape], size: (u32, u32), dpi: f32) -> Vec<u8> {
    let mut drawn = Ok(());
    let image = offscreen::render(size, dpi, |t| drawn = renderer.draw(t, shapes)).unwrap();
    drawn.unwrap();
    offscreen::pixels(&image).unwrap().0
}

#[test]
fn the_sheet_draws_and_draws_again_on_a_new_device() {
    offscreen::com().unwrap();
    let renderer = Renderer::new().unwrap();
    for (theme, scale) in [(LIGHT, 1.0), (DARK, 1.5)] {
        let mut p = Painter::new(theme, scale, &renderer);
        let (w, h) = scene::sheet(&mut p);
        let shapes = p.finish();
        let size = ((w * scale) as u32, (h * scale) as u32);
        let first = draw(&renderer, &shapes, size, 96.0 * scale);
        // Blue, green, red: the corner is the background.
        let bg = theme.bg.to_le_bytes();
        assert_eq!(first[..3], bg[..3]);
        assert!(first.chunks(4).any(|p| p[..3] != bg[..3]));
        // Every render makes its own factory and device.
        assert_eq!(draw(&renderer, &shapes, size, 96.0 * scale), first);
    }
}

#[test]
fn unbalanced_clips_are_forgiven() {
    offscreen::com().unwrap();
    let renderer = Renderer::new().unwrap();
    let r = Rect::new(0.0, 0.0, 4.0, 4.0);
    let fill = Shape::Fill { rect: r, radius: 0.0, color: 0xFF0000, mark: false };
    let out = draw(&renderer, &[Shape::Unclip, Shape::Clip(r), fill], (4, 4), 96.0);
    assert_eq!(out[..3], [0, 0, 255]);
}

#[test]
fn text_is_measured() {
    let renderer = Renderer::new().unwrap();
    let (one, line) = renderer.measure("中", Font::Body, None);
    assert!(one > 8.0 && line == Font::Body.line());
    assert!(renderer.measure("中中中中", Font::Body, None).0 > 3.0 * one);
    let (w, h) = renderer.measure(&"中".repeat(40), Font::Body, Some(100.0));
    assert!(w <= 100.0 && h >= 4.0 * line);
    assert_eq!(renderer.measure("", Font::Body, None).0, 0.0);
    // Far more different texts than are kept.
    for i in 0..2000 {
        renderer.measure(&i.to_string(), Font::Small, None);
    }
    let _ = fast_ui::d2d::system_theme();
}
