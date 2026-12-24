//! The shapes reach the screen: drawn into a bitmap, and again on a new device.
#![cfg(windows)]
use fast_ui::d2d::Renderer;
use fast_ui::icons::Icon;
use fast_ui::paint::{Font, Measure, Painter, Rect, Shape, Text};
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
    let fill = Shape::Fill { rect: r, radius: 0.0, color: 0xFF0000 };
    let out = draw(&renderer, &[Shape::Unclip, Shape::Clip(r), fill], (4, 4), 96.0);
    assert_eq!(out[..3], [0, 0, 255]);
}

/// The blue, green and red at a pixel.
fn pixel(image: &[u8], width: usize, x: usize, y: usize) -> [u8; 3] {
    let at = 4 * (y * width + x);
    [image[at], image[at + 1], image[at + 2]]
}

fn filled(x: f32, y: f32, w: f32, h: f32, color: u32) -> Shape {
    Shape::Fill { rect: Rect::new(x, y, w, h), radius: 0.0, color }
}

#[test]
fn colours_places_and_clips_are_exact() {
    offscreen::com().unwrap();
    let renderer = Renderer::new().unwrap();
    let shapes = [
        filled(0.0, 0.0, 20.0, 20.0, 0xFFFFFF),
        filled(2.0, 3.0, 4.0, 5.0, 0x123456),
        Shape::Clip(Rect::new(10.0, 10.0, 4.0, 4.0)),
        filled(0.0, 0.0, 20.0, 20.0, 0xFF0000),
        Shape::Unclip,
    ];
    let out = draw(&renderer, &shapes, (20, 20), 96.0);
    for (x, y, bgr) in [
        (2, 3, [0x56, 0x34, 0x12]),
        (5, 7, [0x56, 0x34, 0x12]),
        (6, 3, [255, 255, 255]),
        (2, 8, [255, 255, 255]),
        (10, 10, [0, 0, 255]),
        (13, 13, [0, 0, 255]),
        (14, 10, [255, 255, 255]),
        (10, 14, [255, 255, 255]),
    ] {
        assert_eq!(pixel(&out, 20, x, y), bgr, "at {x},{y}");
    }
    // A ring is round: ink at the ends of its axes, none at the corner of its box.
    let ring = [filled(0.0, 0.0, 16.0, 16.0, 0xFFFFFF), Shape::Icon { x: 0.0, y: 0.0, icon: Icon::Info, color: 0 }];
    let out = draw(&renderer, &ring, (16, 16), 96.0);
    assert!(pixel(&out, 16, 8, 1)[0] < 160 && pixel(&out, 16, 1, 8)[0] < 160);
    assert_eq!(pixel(&out, 16, 2, 2), [255, 255, 255]);
}

#[test]
fn shapes_that_cannot_be_drawn_are_left_out() {
    offscreen::com().unwrap();
    let renderer = Renderer::new().unwrap();
    let bad = Rect { x: 0.0, y: 0.0, w: -1.0, h: f32::NAN };
    let shapes = [
        Shape::Fill { rect: bad, radius: 3.0, color: 0 },
        Shape::Frame { rect: bad, radius: 3.0, color: 0, width: 1.0 },
        Shape::Text(Text::new(bad, "字", Font::Body, 0)),
        Shape::Clip(bad),
        filled(0.0, 0.0, 8.0, 8.0, 0x00FF00),
        Shape::Unclip,
        filled(0.0, 0.0, 8.0, 8.0, 0xFF0000),
    ];
    // The fill inside the unusable clip stays out; the one after it is drawn.
    let out = draw(&renderer, &shapes, (8, 8), 96.0);
    assert_eq!(pixel(&out, 8, 4, 4), [0, 0, 255]);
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
    renderer.clear_cache();
    assert_eq!(renderer.measure_sensitive("中", Font::Body, None).0, one);
    assert!(renderer.measure("iiii", Font::Mono, None).0 == renderer.measure("MMMM", Font::Mono, None).0);
    let _ = (fast_ui::d2d::system_theme(), fast_ui::d2d::wheel_step(), fast_ui::d2d::notification_time());
}
