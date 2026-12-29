//! The shapes reach the screen: drawn into a bitmap, and again on a new device.
#![cfg(windows)]
use fast_ui::d2d::Renderer;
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
fn tiny_lists_and_toasts_still_draw() {
    use fast_ui::widgets::{List, Toast};
    offscreen::com().unwrap();
    let renderer = Renderer::new().unwrap();
    let items = scene::people();
    for size in [0.0, 1.0, 7.0, 25.0] {
        let bounds = Rect::new(0.0, 0.0, size, size);
        let mut p = Painter::new(DARK, 1.25, &renderer);
        let mut list = List::two_line("空清單").with_action("新增");
        list.set_rect(bounds);
        list.paint(&mut p, &items);
        list.update(&items);
        list.paint(&mut p, &items);
        let mut toast = Toast::default();
        toast.show("已刪除", Some("復原"), std::time::Instant::now());
        toast.place(bounds, &renderer);
        toast.paint(&mut p);
        assert_eq!(draw(&renderer, &p.finish(), (32, 32), 120.0).len(), 32 * 32 * 4);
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
fn a_failed_layout_pops_only_the_clips_it_pushed() {
    use windows::Win32::Graphics::Direct2D::{Common::D2D_RECT_F, D2D1_ANTIALIAS_MODE_ALIASED};

    offscreen::com().unwrap();
    let renderer = Renderer::new().unwrap();
    let inner = Rect::new(0.0, 0.0, 1.0, 1.0);
    let full = Rect::new(0.0, 0.0, 4.0, 4.0);
    let fill = |color| Shape::Fill { rect: full, radius: 0.0, color, mark: false };
    let image = offscreen::render((4, 4), 96.0, |t| {
        renderer.draw(t, &[fill(0x0000FF)]).unwrap();
        let clip = D2D_RECT_F { left: 0.0, top: 0.0, right: 3.0, bottom: 4.0 };
        // SAFETY: the caller's own clip stays in place across all three draws.
        unsafe { t.PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_ALIASED) };
        for width in [-1.0, f32::NAN, f32::INFINITY] {
            let bad = Text::new(Rect { w: width, ..full }, "x", Font::Body, 0);
            let shapes = [Shape::Clip(inner), Shape::Clip(inner), Shape::Text(bad), Shape::Unclip];
            assert!(renderer.draw(t, &shapes).is_err());
            let bad = Shape::Fill { rect: Rect { w: width, ..full }, radius: 1.0, color: 0, mark: false };
            assert!(renderer.draw(t, &[bad]).is_err());
        }
        renderer.draw(t, &[Shape::Unclip, fill(0xFF0000)]).unwrap();
        // SAFETY: paired with the push above. EndDraw must also succeed.
        unsafe { t.PopAxisAlignedClip() };
    }).unwrap();
    let (pixels, _) = offscreen::pixels(&image).unwrap();
    assert_eq!(&pixels[8..11], &[0, 0, 255]);
    assert_eq!(&pixels[12..15], &[255, 0, 0]);
}

#[test]
fn invalid_public_marks_are_ignored_but_valid_marks_still_draw() {
    offscreen::com().unwrap();
    let renderer = Renderer::new().unwrap();
    let mut t = Text::new(Rect::new(0.0, 0.0, 120.0, 28.0), "甲📝乙", Font::Body, 0xFFFFFF);
    let valid = 7..10;
    let good = t.clone().marked(std::slice::from_ref(&valid));
    t.marked = vec![1..3, 3..6, 3..3, 0..usize::MAX, 10..11, valid];
    t.marked.push(std::ops::Range { start: 7, end: 3 });
    let bg = Shape::Fill { rect: t.rect, radius: 0.0, color: 0, mark: false };
    let expected = draw(&renderer, &[bg.clone(), Shape::Text(good)], (120, 28), 96.0);
    assert_eq!(draw(&renderer, &[bg, Shape::Text(t)], (120, 28), 96.0), expected);
}

#[test]
fn wic_stride_and_buffer_length_must_fit_the_api() {
    assert_eq!(offscreen::pixel_size(4, 3).unwrap(), (16, 48));
    assert_eq!(offscreen::pixel_size(u32::MAX / 4, 1).unwrap(), (u32::MAX - 3, u32::MAX - 3));
    for (w, h) in [(0, 1), (1, 0), (1 << 30, 1), (1 << 29, 2), (4, u32::MAX)] {
        assert!(offscreen::pixel_size(w, h).is_err());
    }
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
