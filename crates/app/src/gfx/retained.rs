//! Repainting tests on a hidden software target.
use super::*;
use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

#[test]
fn software_pixels_survive_only_an_uninterrupted_successful_frame() {
    let hwnd = test_window(240, 125);
    let mut g = Gfx::new(hwnd, 15.0).unwrap();
    let paint = |g: &mut Gfx, retained: bool| {
        assert!(g.frame((240, 125), 96.0, |c| {
            assert_eq!(c.retained, retained);
            c.clear(rgb(0xFFFFFF));
        }));
    };
    paint(&mut g, false);
    paint(&mut g, true);
    g.resize(240, 125);
    paint(&mut g, false);
    paint(&mut g, true);
    g.set_font_size(19.0).unwrap();
    paint(&mut g, false);
    assert!(!g.frame((240, 125), 96.0, |c| {
        assert!(c.retained);
        let r = D2D_RECT_F { left: 0.0, top: 0.0, right: 1.0, bottom: 1.0 };
        // SAFETY: the unbalanced clip deliberately fails EndDraw.
        unsafe { c.rt.PushAxisAlignedClip(&r, D2D1_ANTIALIAS_MODE_ALIASED) };
    }));
    paint(&mut g, false);
    drop(g);
    unsafe { DestroyWindow(hwnd) }.unwrap();
}

#[test]
fn a_target_without_preservation_draws_every_frame() {
    let hwnd = test_window(240, 125);
    let mut g = Gfx::new(hwnd, 15.0).unwrap();
    let size = (240, 125);
    // Use the same construction as the fallback if retention is refused.
    g.target = Some(make_target(&g.d2d, hwnd, D2D1_RENDER_TARGET_TYPE_SOFTWARE, size, false).unwrap());
    for n in 0..4 {
        if n == 2 {
            g.resize(size.0, size.1);
        }
        assert!(g.frame(size, 96.0, |c| {
            assert!(!c.retained);
            c.clear(rgb(0xFFFFFF));
        }));
    }
    drop(g);
    unsafe { DestroyWindow(hwnd) }.unwrap();
}

// Use a software HWND target with GDI readback enabled only in this
// test. The window remains hidden. Never sample the desktop.
fn readable_target(g: &mut Gfx, size: (u32, u32)) {
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
    let kind = D2D1_RENDER_TARGET_PROPERTIES {
        r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
        usage: D2D1_RENDER_TARGET_USAGE_GDI_COMPATIBLE,
        ..Default::default()
    };
    let window = D2D1_HWND_RENDER_TARGET_PROPERTIES {
        hwnd: g.hwnd, pixelSize: pixels(size),
        presentOptions: D2D1_PRESENT_OPTIONS_IMMEDIATELY | D2D1_PRESENT_OPTIONS_RETAIN_CONTENTS,
    };
    // SAFETY: the hidden window outlives the target and its brush.
    let t = unsafe { g.d2d.CreateHwndRenderTarget(&kind, &window) }.unwrap();
    let brush = unsafe { t.CreateSolidColorBrush(&rgb(0), None) }.unwrap();
    g.target = Some(Target { rt: t, brush, buffer: BackBuffer::Empty });
}

fn read_pixels(g: &Gfx) -> Vec<u32> {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::GetPixel;
    let t = &g.target.as_ref().unwrap().rt;
    let copy: ID2D1GdiInteropRenderTarget = t.cast().unwrap();
    // SAFETY: read from the retained buffer only, between BeginDraw
    // and EndDraw. Release the acquired DC without modifying pixels.
    let mut image = Vec::new();
    unsafe {
        let s = t.GetPixelSize();
        image.reserve(s.width as usize * s.height as usize);
        t.BeginDraw();
        let dc = copy.GetDC(D2D1_DC_INITIALIZE_MODE_COPY).unwrap();
        for y in 0..s.height {
            for x in 0..s.width {
                image.push(GetPixel(dc, x as i32, y as i32).0);
            }
        }
        copy.ReleaseDC(Some(&RECT::default())).unwrap();
        t.EndDraw(None, None).unwrap();
    }
    assert!(!image.contains(&u32::MAX));
    assert!(image.windows(2).any(|p| p[0] != p[1]));
    image
}

#[test]
fn the_warm_up_draws_every_kind_of_tab_mark() {
    let size = (200, 100);
    let hwnd = test_window(size.0 as i32, size.1 as i32);
    let mut g = Gfx::new(hwnd, 15.0).unwrap();
    readable_target(&mut g, size);
    let t = g.target.as_ref().unwrap();
    // SAFETY: the target and its brush are live; the off-screen one is compatible with it.
    unsafe {
        t.rt.SetDpi(96.0, 96.0);
        let off = crate::card::warm_up(&t.rt, &t.brush, 15.0).unwrap();
        // Copy what was drawn off screen onto the target that can be read.
        let drawn = off.GetBitmap().unwrap();
        t.rt.BeginDraw();
        t.rt.DrawBitmap(&drawn, None, 1.0, D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, None);
        t.rt.EndDraw(None, None).unwrap();
    }
    let image = read_pixels(&g);
    let at = |x: usize, y: usize| image[y * size.0 as usize + x];
    // GetPixel gives blue, green, red.
    let colour = |c: u32| c.swap_bytes() >> 8;
    for x in [0, 20] {
        assert_eq!(at(x + 8, 2), colour(COLOR.alert), "horizontal at {x}");
        assert_eq!(at(x + 2, 9), colour(COLOR.alert), "vertical at {x}");
        // Thinner than a pixel is wide across, so only partly covered.
        assert_ne!(at(x + 9, 9), colour(COLOR.page), "diagonal at {x}");
    }
    for x in [64, 74, 82] {
        assert_eq!(at(x, 8), colour(COLOR.alert), "dot at {x}");
    }
    drop(g);
    unsafe { DestroyWindow(hwnd) }.unwrap();
}

// Sample the very first edited frame. Painting the unchanged view before
// reading it back could hide a stale row or a doubled caret.
fn compare_edit(a: &mut crate::app::App, cmd: crate::edit::Cmd, partial: bool) {
    let (whole, rows) = (a.body_reuses, a.row_repaints);
    let revision = a.tab().buf.doc.revision();
    a.here().push(cmd);
    let at = a.paint();
    assert!(a.frame_complete && at.is_some());
    assert_ne!(a.tab().buf.doc.revision(), revision);
    assert_eq!(a.body_reuses, whole);
    assert_eq!(a.row_repaints - rows, u64::from(partial), "dpi={}, revision={revision}", a.dpi);
    let actual = read_pixels(&a.gfx);
    a.painted = None;
    assert_eq!(a.paint(), at);
    assert!(a.frame_complete);
    assert_eq!((a.body_reuses, a.row_repaints), (whole, rows + u64::from(partial)));
    let full = read_pixels(&a.gfx);
    assert_eq!(actual.len(), full.len());
    let mismatch = actual.iter().zip(full).position(|(x, y)| *x != y);
    assert_eq!(mismatch.map(|i| (i % a.size.0 as usize, i / a.size.0 as usize)), None, "dpi={}, revision={revision}", a.dpi);
}

#[test]
fn long_row_anchor_changes_match_a_fresh_frame_and_hit_tests() {
    let size = (336, 68);
    let hwnd = test_window(size.0 as i32, size.1 as i32);
    let mut g = Gfx::new(hwnd, 15.0).unwrap();
    readable_target(&mut g, size);
    for (dpi, font) in [(96.0, 13.0), (120.0, 15.0), (144.0, 19.0)] {
        g.set_font_size(font).unwrap();
        let paint = |g: &mut Gfx, line: &Line, scroll: f32| {
            let right = size.0 as f32 * 96.0 / dpi;
            assert!(g.frame(size, dpi, |c| {
                c.clear(rgb(0xFFFFFF));
                c.line(-scroll, 4.0, line, rgb(0x101010), (0.0, right));
            }));
            read_pixels(g)
        };
        for anchor in [1, 48] {
            let mut text: Vec<_> = "ab字89".encode_utf16().cycle().take(2048).collect();
            text[anchor] = b' ' as u16;
            let old = g.line(text.clone());
            assert_eq!(old.pieces[0].end, anchor);
            let near = old.start(2) - 90.25;
            let end = old.x_of(text.len()) - 170.0;
            for x in [near, end] {
                paint(&mut g, &old, x);
            }
            let mut inserted = text.clone();
            inserted.insert(0, '中' as u16);
            inserted.pop();
            inserted[2046] = b'Q' as u16;
            let mut removed = text.clone();
            removed.remove(anchor);
            text[anchor] = b'!' as u16;
            for (edit, changed) in [("insert", inserted), ("delete", removed), ("overwrite", text)] {
                let reused = g.line(changed.clone());
                let fresh = g.line(changed);
                reused.reuse(&old);
                if edit == "insert" {
                    // The space moves out of the anchor window at 48. In
                    // this repeating fixture piece 2 still matches exactly.
                    assert_eq!(reused.cache[1].layout.get().is_some(), anchor == 1);
                    assert!(reused.cache[2].layout.get().is_some());
                    assert!(reused.cache.last().unwrap().layout.get().is_none());
                }
                for x in [0.0, near, end] {
                    let actual = paint(&mut g, &reused, x);
                    let expected = paint(&mut g, &fresh, x);
                    assert!(actual == expected, "{edit}, dpi={dpi}, anchor={anchor}, scroll={x}");
                }
                for k in 1..fresh.pieces.len() {
                    let x = fresh.start(k);
                    assert_eq!(reused.start(k), x);
                    for point in [x - 1.0, x, x + 1.0] {
                        assert_eq!(reused.unit_at(point), fresh.unit_at(point));
                    }
                }
            }
        }
    }
    drop(g);
    // SAFETY: this thread owns the hidden window and its target has been dropped.
    unsafe { DestroyWindow(hwnd) }.unwrap();
}

#[test]
fn one_edited_row_matches_full_pixels_and_caret_even_at_fractional_line_heights() {
    use crate::{app::App, edit::Cmd};
    use fastedit_core::EditKind;

    let insert = |s: &str| Cmd::Insert(s.into(), EditKind::Single);
    for dpi in [96.0, 120.0, 144.0] {
        let hwnd = test_window(432, 348);
        let mut a = App::new(hwnd, dpi).unwrap();
        a.size = (432, 348);
        readable_target(&mut a.gfx, a.size);
        let text = (0..16).map(|n| format!("abc{n} 中文 gypq {n} {}\n", "01".repeat(24))).collect::<String>();
        a.here().push(insert(&text));
        a.tab_mut().buf.opening = 1;
        a.focused = true;
        let locate = |a: &mut App, at| {
            let v = &mut a.tab_mut().view;
            (v.top, v.x, v.reveal, v.caret, v.anchor) = (0, 0.0, false, at, at);
            a.blink = true;
            assert!(a.paint().is_some() && a.frame_complete);
        };
        // At 125% the status edge crosses a device pixel. At 150%
        // neighbouring baselines alternate by half a device pixel.
        let partial = dpi != 120.0;
        let last = a.here().visible() as u64 - 1;
        for n in [last, 4, 3, 0] {
            // Inserting the fixture converts its line breaks to the
            // document's format. Locate by the resulting byte positions.
            let start = a.tab().buf.doc.snapshot().line_start(n, crate::view::UI).unwrap();
            locate(&mut a, start + 2);
            compare_edit(&mut a, insert("中"), partial);
            compare_edit(&mut a, Cmd::Backspace, partial);
        }
        compare_edit(&mut a, Cmd::Undo, false);
        compare_edit(&mut a, Cmd::Redo, partial);
        if dpi == 96.0 {
            // Focus can leave or return between the key and its paint.
            // A key itself always restarts the blink timer.
            a.focused = false;
            compare_edit(&mut a, insert("Q"), true);
            a.focused = true;
            compare_edit(&mut a, insert("X"), true);
            // A new target, a missing cache, horizontal movement, multiple
            // changed rows, selection and composition require full paint.
            readable_target(&mut a.gfx, a.size);
            compare_edit(&mut a, insert("Y"), false);
            a.tab_mut().view.forget_texts();
            compare_edit(&mut a, insert("Z"), false);
            a.tab_mut().view.x = 9.25;
            compare_edit(&mut a, insert("x"), false);
            compare_edit(&mut a, insert("y"), true);
            assert_eq!(a.tab().view.x, 9.25);
            let at = |a: &App, n| a.tab().buf.doc.snapshot().line_start(n, crate::view::UI).unwrap();
            let start = at(&a, 1);
            let caret = at(&a, 4) + 3;
            let v = &mut a.tab_mut().view;
            (v.top, v.caret, v.anchor) = (start, caret, caret);
            assert!(a.paint().is_some() && a.frame_complete);
            compare_edit(&mut a, insert("z"), true);
            assert_eq!((a.tab().view.x, a.tab().view.top), (9.25, start));
            // Move to a different row and type before the next paint.
            let caret = at(&a, 5) + 3;
            let v = &mut a.tab_mut().view;
            (v.caret, v.anchor) = (caret, caret);
            compare_edit(&mut a, insert("v"), false);
            // A pair of edits to one line can still change two revisions.
            a.here().push(insert("a"));
            compare_edit(&mut a, insert("b"), false);
            locate(&mut a, 0);
            compare_edit(&mut a, insert("\n"), false);
            locate(&mut a, 0);
            compare_edit(&mut a, insert("A"), true);
            compare_edit(&mut a, Cmd::Backspace, true);
            compare_edit(&mut a, Cmd::Delete, false);
            locate(&mut a, 3);
            compare_edit(&mut a, insert("\n"), false);
            a.tab_mut().view.anchor = 1;
            a.paint();
            compare_edit(&mut a, insert("ABC"), false);
            a.tab_mut().view.comp = Some(("文".encode_utf16().collect(), 1));
            a.paint();
            a.tab_mut().view.comp = None;
            compare_edit(&mut a, insert("文"), false);
            compare_edit(&mut a, insert("e\u{301}🙂"), false);
            compare_edit(&mut a, insert("K"), false);
            // A complex neighbour can reach into the edited band.
            let caret = at(&a, 1) + 2;
            locate(&mut a, caret);
            compare_edit(&mut a, insert("N"), false);
        } else if dpi == 144.0 {
            locate(&mut a, 0);
            compare_edit(&mut a, insert(&"abcd".repeat(300)), false);
            locate(&mut a, 2);
            compare_edit(&mut a, insert("S"), false);
            let long = a.here().row(0).unwrap();
            assert!(long.text.line.pieces.len() > 2);
            let next = long.next.unwrap();
            locate(&mut a, next + 2);
            compare_edit(&mut a, insert("T"), false);
            assert!(long.text.line.cache.iter().any(|piece| piece.layout.get().is_none()));
        }
        drop(a);
        unsafe { DestroyWindow(hwnd) }.unwrap();
    }
}

#[test]
fn distant_moving_cuts_match_a_full_paint_after_each_edit() {
    use crate::{app::App, edit::Cmd, view::UI};
    use fastedit_core::{rows::CUT, EditKind};

    let insert = |s: &str| Cmd::Insert(s.into(), EditKind::Single);
    // One candidate at each cut. The eleventh will slip out of its
    // window on insertion, changing two rows far below the caret.
    let mut bytes = vec![b'a'; 40 * CUT as usize];
    for (i, row) in bytes.chunks_exact_mut(CUT as usize).enumerate() {
        let at = if i == 10 { row.len() - 32 } else { 1700 };
        row[at..at + 9].copy_from_slice(format!(" {i:08}").as_bytes());
    }
    bytes[1740] = b'0';
    let text = String::from_utf8(bytes).unwrap();
    for dpi in [96.0, 120.0, 144.0] {
        let hwnd = test_window(500, 540);
        let mut a = App::new(hwnd, dpi).unwrap();
        a.size = (500, 540);
        readable_target(&mut a.gfx, a.size);
        a.here().push(insert(&text));
        a.tab_mut().buf.opening = 1;
        a.focused = true;
        let v = &mut a.tab_mut().view;
        (v.top, v.x, v.reveal, v.caret, v.anchor) = (0, 0.0, false, 1704, 1704);
        a.blink = true;
        assert!(a.paint().is_some() && a.frame_complete);
        let distant = 11 * CUT;
        let start = |a: &App| a.tab().buf.doc.snapshot().row_start(distant, UI).unwrap();
        assert_eq!(start(&a), distant - 31);
        let partial = dpi != 120.0;
        compare_edit(&mut a, insert("中"), partial);
        assert_eq!(start(&a), distant);
        let r = a.here().row(distant).unwrap();
        assert!(r.text.line.cache.iter().any(|p| p.layout.get().is_none()));
        assert_eq!(r.at_x(r.x(distant + 2)), distant + 2);
        compare_edit(&mut a, Cmd::Backspace, partial);
        assert_eq!(start(&a), distant - 31);
        assert_eq!(a.tab().buf.doc.snapshot().read(0, text.len() as u64, UI).unwrap(), text.as_bytes());
        // A stationary, horizontally scrolled viewport clips both bands.
        let scroll = a.here().row(1701).unwrap().x(1781) - 48.25;
        assert!(scroll > 0.0);
        let v = &mut a.tab_mut().view;
        (v.x, v.caret, v.anchor, v.reveal) = (scroll, 1781, 1781, false);
        assert!(a.paint().is_some() && a.frame_complete);
        compare_edit(&mut a, insert("X"), partial);
        compare_edit(&mut a, Cmd::Backspace, partial);
        assert_eq!(a.tab().view.x, scroll);
        compare_edit(&mut a, insert("e\u{301}🙂"), false);
        compare_edit(&mut a, Cmd::Undo, false);
        // A new word can displace the very first visible cut. Keep an
        // actual row at the top, not a fragment from the previous frame.
        let v = &mut a.tab_mut().view;
        (v.top, v.caret, v.anchor, v.reveal, v.x) = (1701, 1710, 1710, false, 0.0);
        assert!(a.paint().is_some() && a.frame_complete);
        compare_edit(&mut a, insert(" "), false);
        assert_eq!(a.tab().buf.doc.snapshot().row_start(1711, UI), Some(1711));
        assert_eq!(a.tab().view.top, 0);
        compare_edit(&mut a, Cmd::Undo, false);
        // The new caret can be several rows beyond the moved cut.
        let v = &mut a.tab_mut().view;
        (v.top, v.caret, v.anchor, v.reveal, v.x) = (1701, 1710, 1710, false, 0.0);
        assert!(a.paint().is_some() && a.frame_complete);
        let paste = format!(" {}0{}", "a".repeat(30), "z".repeat(2468));
        compare_edit(&mut a, insert(&paste), false);
        let s = a.tab().buf.doc.snapshot();
        assert_eq!(s.row_start(a.tab().view.caret, UI), Some(2 * CUT));
        assert_eq!(s.row_start(1711, UI), Some(1711));
        assert_eq!(a.tab().view.top, 0);
        compare_edit(&mut a, insert("\n"), false);
        drop(a);
        unsafe { DestroyWindow(hwnd) }.unwrap();
    }
}

#[test]
fn reusing_the_document_matches_a_full_repaint_pixel_for_pixel() {
    use crate::{app::App, edit::Cmd};
    use fastedit_core::EditKind;

    let hwnd = test_window(456, 184);
    let mut a = App::new(hwnd, 96.0).unwrap();
    a.size = (456, 184);
    readable_target(&mut a.gfx, a.size);
    let text = format!("abc 中文\n{}\nthird", "一a 二b 三c ".repeat(170));
    a.here().push(Cmd::Insert(text, EditKind::Typing));
    // Synthetic in-memory document. Do not start private-copy cleanup.
    a.tab_mut().buf.opening = 1;
    let locate = |a: &mut App| {
        let v = &mut a.tab_mut().view;
        (v.top, v.x, v.reveal, v.caret, v.anchor) = (0, 0.0, false, 3, 3);
    };
    locate(&mut a);
    let paint = |a: &mut App, reuse: bool| {
        let before = a.body_reuses;
        let caret = a.paint();
        assert!(a.frame_complete);
        assert_eq!(a.body_reuses - before, u64::from(reuse));
        caret
    };
    let compare = |a: &mut App| {
        let at = paint(a, true);
        assert_eq!(paint(a, true), at);
        let kept = read_pixels(&a.gfx);
        a.painted = None;
        assert_eq!(paint(a, false), at);
        let full = read_pixels(&a.gfx);
        assert_eq!(kept.len(), full.len());
        assert_eq!(kept.iter().zip(full).position(|(a, b)| *a != b), None);
        kept
    };
    assert!(paint(&mut a, false).is_some());
    let first = compare(&mut a);
    a.blink = false;
    paint(&mut a, false);
    let no_caret = compare(&mut a);
    assert!(first != no_caret);
    a.focused = false;
    assert!(no_caret != compare(&mut a));
    a.focused = true;
    a.here().push(Cmd::Insert("R".into(), EditKind::Typing));
    paint(&mut a, false);
    let edited = compare(&mut a);
    assert!(first != edited);
    a.tab_mut().view.x = 37.25;
    paint(&mut a, false);
    assert!(edited != compare(&mut a));
    a.tab_mut().view.anchor = 0;
    paint(&mut a, false);
    paint(&mut a, false);
    locate(&mut a);
    a.tab_mut().view.comp = Some((vec![0x3105], 1));
    paint(&mut a, false);
    paint(&mut a, false);
    a.tab_mut().view.comp = None;
    a.strip.tip_for = Some(a.id());
    paint(&mut a, false);
    paint(&mut a, false);
    let with_tip = read_pixels(&a.gfx);
    a.strip.tip_for = None;
    paint(&mut a, false);
    assert!(with_tip != compare(&mut a));
    a.find_open = Some(false);
    paint(&mut a, false);
    paint(&mut a, false);
    let with_find = read_pixels(&a.gfx);
    a.find_open = None;
    paint(&mut a, false);
    assert!(with_find != compare(&mut a));
    let initial_tab = a.id();
    let new_tab = a.add_tab();
    a.activate(new_tab);
    a.tab_mut().buf.opening = 1;
    paint(&mut a, false);
    let blank = compare(&mut a);
    let reuses = a.body_reuses;
    a.tab_mut().buf.parked = Some(crate::memory::Parked::Session(None));
    a.paint();
    assert!(!a.frame_complete && a.painted.is_none());
    assert_eq!(a.body_reuses, reuses);
    a.tab_mut().buf.parked = None;
    paint(&mut a, false);
    assert!(blank == compare(&mut a));
    a.activate(initial_tab);
    paint(&mut a, false);
    let back = compare(&mut a);
    assert!(blank != back);
    a.zoom(3.0);
    paint(&mut a, false);
    assert!(back != compare(&mut a));
    a.tab_mut().view.forget_texts();
    // Simulate a failed first layout in the second, fragmented row.
    let good = a.here().row(0).unwrap();
    let second = good.next.unwrap();
    let row = a.here().row(second).unwrap();
    assert!(row.text.line.cache.len() > 1);
    row.text.line.cache[0].layout.set(None).unwrap();
    let reuses = a.body_reuses;
    a.paint();
    assert!(!a.frame_complete && a.painted.is_none());
    assert_eq!(a.body_reuses, reuses);
    assert!(Rc::ptr_eq(&good.text, &a.here().row(0).unwrap().text));
    assert!(!Rc::ptr_eq(&row.text, &a.here().row(second).unwrap().text));
    paint(&mut a, false);
    compare(&mut a);
    a.dpi = 120.0; // fractional status bar edge
    paint(&mut a, false);
    paint(&mut a, false);
    a.dpi = 144.0;
    paint(&mut a, false);
    compare(&mut a);
    a.gfx.resize(a.size.0, a.size.1);
    paint(&mut a, false);
    compare(&mut a);
    // Exercise the card branch with a deterministic, readable stand-in.
    a.gfx.on_card = true;
    readable_target(&mut a.gfx, a.size);
    paint(&mut a, false);
    compare(&mut a);
    a.here().push(Cmd::Insert("X".into(), EditKind::Typing));
    paint(&mut a, false);
    compare(&mut a);
    drop(a);
    unsafe { DestroyWindow(hwnd) }.unwrap();
}

/// A window-sized editor on a target whose pixels can be read back.
fn editor(dpi: f32, text: &str) -> (HWND, crate::app::App) {
    let hwnd = test_window(432, 200);
    let mut a = crate::app::App::new(hwnd, dpi).unwrap();
    a.size = (432, 200);
    a.focused = true;
    a.tab_mut().buf.doc.edit(0, 0, text.as_bytes(), 0, fastedit_core::EditKind::Single);
    a.tab_mut().view.reveal = false;
    readable_target(&mut a.gfx, a.size);
    (hwnd, a)
}
/// The colours between two columns of the row at `top`.
fn colours(a: &crate::app::App, pixels: &[u32], columns: std::ops::Range<f32>, top: f32) -> std::collections::HashSet<u32> {
    let width = a.size.0 as usize;
    let rows = top.ceil() as usize..(top + a.gfx.line_height).floor() as usize;
    rows.flat_map(|y| (columns.start.ceil() as usize..columns.end.floor() as usize).map(move |x| pixels[y * width + x])).collect()
}

#[test]
fn a_caret_scrolled_off_to_the_left_is_not_drawn() {
    // Only spaces: whatever is dark in the row is the caret.
    let (hwnd, mut a) = editor(96.0, &" ".repeat(400));
    let (top, lh) = (a.head(), a.gfx.line_height);
    a.tab_mut().view.x = 500.0;
    let at = a.paint().unwrap();
    let gutter = a.tab().view.gutter;
    let shown = colours(&a, &read_pixels(&a.gfx), gutter..432.0, top);
    assert_eq!(shown.len(), 1, "no caret at the edge of the line numbers");
    assert_eq!(at.0, gutter as i32, "the input method stays in view");
    assert!(lh > 0.0);
    a.tab_mut().view.x = 0.0;
    a.paint();
    assert!(colours(&a, &read_pixels(&a.gfx), gutter..432.0, top).len() > 1);
    drop(a);
    unsafe { DestroyWindow(hwnd) }.unwrap();
}

#[test]
fn a_row_that_cannot_be_laid_out_says_so_and_the_rows_below_are_shown() {
    let (hwnd, mut a) = editor(96.0, "first\nbad ¤\nthird");
    a.focused = false;
    FAIL_LAYOUT.set(Some(0xa4));
    a.paint();
    FAIL_LAYOUT.set(None);
    assert!(!a.frame_complete);
    assert_eq!(a.tab().view.rows.len(), 3);
    let (lh, gutter) = (a.gfx.line_height, a.tab().view.gutter);
    let pixels = read_pixels(&a.gfx);
    for row in [1, 2] {
        assert!(colours(&a, &pixels, gutter..432.0, a.head() + row as f32 * lh).len() > 1, "row {row}");
    }
    // The next frame tries again, and succeeds.
    a.paint();
    assert!(a.frame_complete);
    drop(a);
    unsafe { DestroyWindow(hwnd) }.unwrap();
}

#[test]
fn stand_ins_are_faint_and_look_alike_spaces_get_a_dot() {
    // (text, anything drawn, as dark as ordinary text). The real symbol for NUL is
    // the control: it shows that darkness can be told apart.
    for (text, drawn, ink) in [
        ("\u{a0}\u{a0}\u{a0}", true, false),
        ("\u{3000}\u{3000}", false, false),
        ("   ", false, false),
        ("\0\0\0", true, false),
        ("\u{2400}\u{2400}\u{2400}", true, true),
    ] {
        let (hwnd, mut a) = editor(96.0, text);
        a.focused = false;
        a.paint();
        let (top, gutter) = (a.head(), a.tab().view.gutter);
        let found = colours(&a, &read_pixels(&a.gfx), gutter..432.0, top);
        assert_eq!(found.len() > 1, drawn, "{text:?}");
        let dark = |c: &u32| (c & 0xff) + (c >> 8 & 0xff) + (c >> 16 & 0xff) < 0x100;
        assert_eq!(found.iter().any(dark), ink, "{text:?}: {found:x?}");
        assert_eq!(a.tab().buf.doc.snapshot().len(), text.len() as u64);
        drop(a);
        unsafe { DestroyWindow(hwnd) }.unwrap();
    }
}

#[test]
fn frames_that_fail_are_counted_until_one_succeeds() {
    use crate::window::{flagged, redraw_delay};
    let mut a = crate::app::App::new(HWND::default(), 96.0).unwrap();
    for n in 1..=6 {
        a.paint();
        assert_eq!(a.draw_failures, n);
    }
    let hwnd = test_window(200, 100);
    (a.size, a.gfx.hwnd) = ((200, 100), hwnd);
    a.paint();
    assert_eq!(a.draw_failures, 0);
    assert_eq!([1, 2, 3, 40].map(redraw_delay), [50, 100, 200, 5000]);
    assert_eq!(flagged("a".into(), 4), "a");
    assert_ne!(flagged("a".into(), 5), "a");
    drop(a);
    unsafe { DestroyWindow(hwnd) }.unwrap();
}
