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
    let mut drawn = None;
    let image = offscreen::render(size, dpi, |t| drawn = Some(renderer.draw(t, shapes))).unwrap();
    drawn.expect("render did not call the drawing function").unwrap();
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
        let check = |paint: &dyn Fn(&mut Painter)| {
            let mut p = Painter::new(DARK, 1.25, &renderer);
            p.fill(Rect::new(0.0, 0.0, 32.0, 32.0), 0.0, DARK.bg);
            paint(&mut p);
            let pixels = draw(&renderer, &p.finish(), (32, 32), 120.0);
            assert_eq!(pixels.len(), 32 * 32 * 4);
            let edge = (size * 1.25).round() as usize;
            let mut visible = false;
            for (i, pixel) in pixels.chunks_exact(4).enumerate() {
                if pixel[..3] != DARK.bg.to_le_bytes()[..3] {
                    assert!(i % 32 < edge && i / 32 < edge, "pixel {i} outside {size} DIPs");
                    visible = true;
                }
            }
            if size == 25.0 {
                assert!(visible, "nothing painted in the visible area");
            }
        };
        let mut list = List::two_line("空清單").with_action("新增");
        list.set_rect(bounds);
        check(&|p| list.paint(p, &items));
        list.update(&items);
        check(&|p| list.paint(p, &items));
        let mut toast = Toast::default();
        toast.show("已刪除", Some("復原"), std::time::Instant::now());
        toast.place(bounds, &renderer);
        check(&|p| toast.paint(p));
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
    let plain = t.clone();
    let valid = 7..10;
    let good = t.clone().marked(std::slice::from_ref(&valid));
    t.marked = vec![1..3, 3..6, 3..3, 0..usize::MAX, 10..11, valid];
    t.marked.push(std::ops::Range { start: 7, end: 3 });
    let bg = Shape::Fill { rect: t.rect, radius: 0.0, color: 0, mark: false };
    let expected = draw(&renderer, &[bg.clone(), Shape::Text(good)], (120, 28), 96.0);
    let unmarked = draw(&renderer, &[bg.clone(), Shape::Text(plain)], (120, 28), 96.0);
    assert!(unmarked != expected, "valid text mark did not change any pixels");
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

#[test]
fn png_paths_exclude_devices_pipes_and_alternate_streams() {
    use std::path::Path;
    for path in [
        r"\\.\pipe\output.png", r"\\host\pipe\output.png", r"C:\old.txt:output.png",
        r"\\?\pipe\output.png", r"\\?\UNC\host\PIPE\output.png", r"\\host\PiPe\output.png",
        r"\\?\GLOBALROOT\Device\HarddiskVolume1\output.png", "//./pipe/output.png",
        r"\\?\C:\old.txt:output.png", r"\\?\UNC\host\MailSlot\output.png",
    ] {
        assert!(offscreen::output_path(Path::new(path)).is_err(), "{path}");
    }
    for path in [r"C:\圖例.png", r"\\?\C:\images\demo.png", r"\\host\share\output.png"] {
        assert_eq!(offscreen::output_path(Path::new(path)).unwrap(), Path::new(path));
    }
}

#[test]
fn a_failed_initial_delete_mark_reports_the_empty_file_and_skips_writing() {
    use windows::Win32::Foundation::E_ACCESSDENIED;
    offscreen::com().unwrap();
    let work = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.work");
    std::fs::create_dir_all(&work).unwrap();
    let path = work.join(format!("gallery-{}-mark.png", std::process::id()));
    let mut original = None;
    let error = offscreen::publish_with(
        &path,
        |_| panic!("write after failed mark"),
        |file, delete| {
            assert!(delete);
            // Keep the exact file for inspection and cleanup, without reopening by name.
            original = Some(file.try_clone()?);
            Err(E_ACCESSDENIED.into())
        },
    ).unwrap_err();
    let file = original.unwrap();
    let length = file.metadata().unwrap().len();
    offscreen::disposition(&file, true).unwrap();
    drop(file);
    assert!(!path.exists());
    assert_eq!(length, 0);
    assert_eq!(error.code(), E_ACCESSDENIED);
    assert!(error.message().contains("空檔"));
}

#[test]
fn saved_png_round_trips_and_failures_preserve_other_files() {
    use std::io::{Read, Seek, Write};
    use windows::Win32::Foundation::E_FAIL;
    use windows::Win32::Graphics::Imaging::*;

    offscreen::com().unwrap();
    let renderer = Renderer::new().unwrap();
    let bitmap = offscreen::render((4, 2), 96.0, |t| {
        let fill = |x, color| Shape::Fill { rect: Rect::new(x, 0.0, 2.0, 2.0), radius: 0.0, color, mark: false };
        renderer.draw(t, &[fill(0.0, 0xFF0000), fill(2.0, 0x0000FF)]).unwrap();
    }).unwrap();
    let work = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.work");
    std::fs::create_dir_all(&work).unwrap();
    let path = work.join(format!("gallery-{}-圖例.png", std::process::id()));
    let mut file = offscreen::save(&bitmap, &path).unwrap();
    let mut bytes = Vec::new();
    file.rewind().unwrap();
    file.read_to_end(&mut bytes).unwrap();
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
    // SAFETY: this stream reads only from the live PNG bytes. The stride and
    // destination have room for exactly the dimensions checked below.
    unsafe {
        let wic = offscreen::wic().unwrap();
        let stream = wic.CreateStream().unwrap();
        stream.InitializeFromMemory(&bytes).unwrap();
        let decoder = wic.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnLoad).unwrap();
        assert_eq!(decoder.GetFrameCount().unwrap(), 1);
        let frame = decoder.GetFrame(0).unwrap();
        let (mut w, mut h) = (0, 0);
        frame.GetSize(&mut w, &mut h).unwrap();
        assert_eq!((w, h), (4, 2));
        let converter = wic.CreateFormatConverter().unwrap();
        converter.Initialize(&frame, &GUID_WICPixelFormat32bppBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).unwrap();
        let mut decoded = [0u8; 32];
        converter.CopyPixels(std::ptr::null(), 16, &mut decoded).unwrap();
        assert_eq!(decoded.as_slice(), offscreen::pixels(&bitmap).unwrap().0);
        assert_eq!(&decoded[..4], &[0, 0, 255, 255]);
        assert_eq!(&decoded[28..], &[255, 0, 0, 255]);
    }
    offscreen::disposition(&file, true).unwrap();
    drop(file);
    assert!(!path.exists());

    // Allow other writers so this tests create-new, independent of the share lock.
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{DELETE, FILE_GENERIC_READ, FILE_GENERIC_WRITE};
    let mut existing = std::fs::OpenOptions::new().create_new(true).read(true).write(true)
        .access_mode((FILE_GENERIC_READ | FILE_GENERIC_WRITE | DELETE).0).open(&path).unwrap();
    existing.write_all(b"existing").unwrap();
    assert!(offscreen::save(&bitmap, &path).is_err());
    existing.rewind().unwrap();
    let mut kept = Vec::new();
    existing.read_to_end(&mut kept).unwrap();
    assert_eq!(kept, b"existing");
    offscreen::disposition(&existing, true).unwrap();
    drop(existing);

    let error = offscreen::publish(&path, |f| {
        f.write_all(b"partial")?;
        Err(E_FAIL.into())
    }).unwrap_err();
    assert_eq!(error.code(), E_FAIL);
    assert!(!path.exists());
}
