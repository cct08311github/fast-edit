//! Repainting tests on a hidden software target.
use super::*;

#[test]
fn a_frame_cannot_reuse_pixels_painted_at_another_dpi() {
    let size = (240, 125);
    let (hwnd, _window) = owned_test_window(240, 125);
    let mut g = Gfx::new(hwnd, 15.0).unwrap();
    for (dpi, retained) in [(96.0, false), (96.0, true), (144.0, false), (144.0, true), (96.0, false)] {
        assert_eq!(g.has_frame(dpi), retained);
        assert!(g.frame(size, dpi, |c| {
            assert_eq!(c.retained, retained);
            c.clear(rgb(0xFFFFFF));
        }));
        assert!(g.has_frame(dpi));
    }
}

#[test]
fn rejected_dimensions_leave_no_labels_and_only_existing_numbers_are_kept() {
    let (hwnd, _window) = owned_test_window(240, 125);
    let mut g = Gfx::new(hwnd, 15.0).unwrap();
    assert!(g.frame((240, 125), 96.0, |c| {
        c.keep_numbers(usize::MAX);
        assert_eq!(c.used.get(), 0);
        for n in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            c.text("x", n, 0.0, 40.0, 18.0, rgb(0));
            c.text("y", 0.0, n, 40.0, 18.0, rgb(0));
        }
        for n in [0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            c.text("w", 0.0, 0.0, n, 18.0, rgb(0));
            c.text("h", 0.0, 0.0, 40.0, n, rgb(0));
        }
        c.text("overflow", f32::MAX, 0.0, f32::MAX, 18.0, rgb(0));
        assert_eq!(c.used.get(), 0);
        c.text("1", 0.0, 0.0, 40.0, 18.0, rgb(0));
        c.keep_numbers(usize::MAX);
        assert_eq!(c.used.get(), 1);
    }));
    assert_eq!(g.labels.len(), 1);
    assert_eq!(g.labels[0].text, "1");
}

#[test]
fn a_failed_resize_rejects_the_prepared_target_or_retires_the_active_one() {
    let size = (240, 125);
    let (hwnd, _window) = owned_test_window(240, 125);
    let mut g = Gfx::new(hwnd, 15.0).unwrap();
    assert!(g.frame(size, 96.0, |c| c.clear(rgb(0xFFFFFF))));
    let old = g.target.as_ref().unwrap().rt.clone();
    let factory = g.d2d.clone();
    let mut target = make_target(&factory, hwnd, D2D1_RENDER_TARGET_TYPE_SOFTWARE, size, true).unwrap();
    target.fail_resize = true;
    assert!(!g.switch_to(crate::card::Set { factory, target }, (300, 150)));
    assert!(!g.on_card && g.has_frame(96.0));
    assert_eq!(g.target.as_ref().unwrap().rt, old);
    g.on_card = true;
    g.card.active();
    g.target.as_mut().unwrap().fail_resize = true;
    g.resize(300, 150);
    assert!(!g.on_card && g.target.is_none());
    assert!(g.frame((300, 150), 96.0, |c| {
        assert!(!c.retained);
        c.clear(rgb(0xFFFFFF));
    }));
    assert_eq!(g.pixel_size(), Some((300, 150)));
}

#[test]
fn interface_layouts_measure_empty_text_and_wrap_long_names_only_at_valid_widths() {
    let g = Gfx::new(HWND::default(), 15.0).unwrap();
    assert_eq!(width(&g.ui_layout("").unwrap()), 0.0);
    let (_, (w, h)) = g.wrapped("", 80.0).unwrap();
    assert!(w == 0.0 && h.is_finite() && h >= 0.0);
    let name = "abcdefghijklmno";
    let single = width(&g.ui_layout(name).unwrap());
    let (_, (wide, height)) = g.wrapped(name, 640.0).unwrap();
    assert!(single > 0.0 && (wide - single).abs() < 0.01 && height > 0.0);
    for room in [0.5, single / 3.0] {
        let (layout, (w, h)) = g.wrapped(name, room).unwrap();
        assert!(w.is_finite() && w > 0.0 && w < single);
        assert!(h.is_finite() && h > height);
        assert_eq!(width(&layout), w);
    }
    for invalid in [0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(g.wrapped(name, invalid).is_none());
    }
    assert_eq!(width(&g.ui_layout(name).unwrap()), single);
}

#[test]
fn failed_layout_never_splits_a_pair_at_a_piece_boundary() {
    let g = Gfx::new(HWND::default(), 15.0).unwrap();
    let _fail = fail_layout_on(0xd83d);
    let mut text = vec![b'a' as u16; 1024];
    let at = fastedit_core::pieces::TARGET - 1;
    '😀'.encode_utf16(&mut text[at..at + 2]);
    let line = g.line(text);
    assert!(line.pieces.len() > 1 && line.pieces[0].end > at + 2);
    assert_eq!(line.cluster(at + 1), (at, 2));
    assert!(line.layout_failed());
    let (left, right) = (line.x_of(at), line.x_of(at + 2));
    assert_eq!(line.x_of(at + 1), left);
    assert!(right > left);
    assert_eq!(line.unit_at(left + (right - left) * 0.25), at);
    assert_eq!(line.unit_at(left + (right - left) * 0.75), at + 2);
    let edge = line.pieces[0].end;
    assert_eq!(line.unit_at(line.x_of(edge) - 0.01), edge);
    assert_eq!(line.unit_at(line.x_of(edge)), edge);
    assert_eq!(line.unit_at(line.x_of(line.text.len()) + 2.0), line.text.len());
}

#[test]
fn a_failed_layout_still_hits_whole_surrogate_pairs_at_the_nearest_edge() {
    let g = Gfx::new(HWND::default(), 15.0).unwrap();
    let _fail = fail_layout_on(0xd83d);
    let l = g.line("a😀b".encode_utf16().collect());
    assert!(l.layout_failed());
    assert_eq!((l.cluster(1), l.cluster(2)), ((1, 2), (1, 2)));
    assert_eq!(l.x_of(1), l.x_of(2));
    for (a, b) in [(0, 1), (1, 3), (3, 4)] {
        let x = l.x_of(a);
        let width = l.x_of(b) - x;
        assert!(width > 0.0);
        assert_eq!(l.unit_at(x + width * 0.49), a);
        assert_eq!(l.unit_at(x + width * 0.51), b);
    }
    assert_eq!(l.unit_at(f32::NAN), 0);
    assert_eq!(l.unit_at(f32::INFINITY), 4);
    assert_eq!(l.cluster(usize::MAX), (4, 1));
    for units in [vec![0xd83d], vec![0xde00, 0xd83d]] {
        let l = g.line(units);
        assert!(l.layout_failed());
        assert_eq!(l.cluster(0), (0, 1));
    }
}

#[test]
fn a_failed_mark_brush_invalidates_the_frame_until_the_next_success() {
    let (hwnd, _window) = owned_test_window(280, 60);
    let mut g = Gfx::new(hwnd, 15.0).unwrap();
    let mut line = g.line(vec![b'x' as u16, 0xa0]);
    line.marks.spaces.push(1);
    for fail in [false, true, false] {
        assert_eq!(g.frame((280, 60), 96.0, |c| {
            c.clear(rgb(0xFFFFFF));
            if fail {
                assert!(c.faint.set(None).is_ok());
            }
            c.line(0.0, 0.0, &line, rgb(0), (0.0, 280.0));
        }), !fail);
        assert_eq!(g.has_frame(96.0), !fail);
    }
}

#[test]
fn failed_layout_hit_testing_keeps_the_estimated_geometry_of_a_long_piece() {
    let g = Gfx::new(HWND::default(), 15.0).unwrap();
    let _fail = fail_layout_on(0x05d0);
    // RTL keeps this a single piece even for a long synthetic input.
    let mut text = vec![0x05d0; 32 * 1024];
    text[1] = b'x' as u16;
    g.shaper.widths.borrow_mut().insert(b'x' as u16, 2.0);
    let n = text.len();
    let l = g.line(text);
    assert_eq!(l.pieces.len(), 1);
    assert!(l.layout_failed());
    assert_eq!(l.unit_at(-1.0), 0);
    assert_eq!(l.unit_at(f32::NAN), 0);
    assert_eq!(l.x_of(2), g.char_width + 2.0);
    for i in [0, 1, 2, n / 2, n - 1, n] {
        assert_eq!(l.unit_at(l.x_of(i)), i);
        assert_eq!(l.cluster(i), (i, 1));
    }
    assert_eq!(l.x_of(usize::MAX), l.x_of(n));
    assert_eq!(l.unit_at(f32::INFINITY), n);
}

#[test]
fn only_reported_clusters_contribute_to_geometry() {
    let mut metrics = [DWRITE_CLUSTER_METRICS::default(); 3];
    metrics[0].length = 2;
    metrics[0].width = 4.0;
    metrics[1].length = 1;
    metrics[1].width = 2.0;
    assert_eq!(cluster_metrics(&metrics, 2), [(0, 2, 0.0, 4.0), (2, 1, 4.0, 2.0)]);
    assert!(cluster_metrics(&metrics, 4).is_empty());
}

#[test]
fn software_pixels_survive_only_an_uninterrupted_successful_frame() {
    let (hwnd, _window) = owned_test_window(240, 125);
    let mut g = Gfx::new(hwnd, 15.0).unwrap();
    let paint = |g: &mut Gfx, retained: bool| {
        assert!(g.frame((240, 125), 96.0, |c| {
            assert_eq!(c.retained, retained);
            c.clear(rgb(0xFFFFFF));
            for invalid in [0.0, -1.0, f32::NAN, f32::INFINITY] {
                c.clip(0.0, 0.0, invalid, 1.0, || panic!("invalid width"));
                c.clip(0.0, 0.0, 1.0, invalid, || panic!("invalid height"));
            }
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
}

#[test]
fn a_target_without_preservation_draws_every_frame() {
    let (hwnd, _window) = owned_test_window(240, 125);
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
    g.target = Some(Target { rt: t, brush, buffer: BackBuffer::Empty, fail_resize: false });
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
    let (hwnd, _window) = owned_test_window(size.0 as i32, size.1 as i32);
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
}

#[test]
fn one_edited_row_matches_full_pixels_and_caret_even_at_fractional_line_heights() {
    use crate::{app::App, edit::Cmd};
    use fastedit_core::EditKind;

    let insert = |s: &str| Cmd::Insert(s.into(), EditKind::Single);
    for dpi in [96.0, 120.0, 144.0] {
        let (hwnd, _window) = owned_test_window(432, 348);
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
            let before = a.strip_reuses;
            assert!(a.tab().buf.doc.dirty());
            compare_edit(&mut a, insert("中"), partial);
            compare_edit(&mut a, Cmd::Backspace, partial);
            assert_eq!(a.strip_reuses - before, 2 * u64::from(partial));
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
        let (hwnd, _window) = owned_test_window(500, 540);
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
    }
}

// Compare the very first frame after each change. A later redraw must
// not mask stale pixels from an incorrectly retained strip or frame.
#[track_caller]
fn compare_with_full(a: &mut crate::app::App, caret: Option<(i32, i32, i32)>) -> Vec<u32> {
    let actual = read_pixels(&a.gfx);
    a.painted = None;
    assert_eq!(a.paint(), caret);
    assert!(a.frame_complete);
    let full = read_pixels(&a.gfx);
    assert_eq!(actual.len(), full.len());
    assert_eq!(actual.iter().zip(full).position(|(a, b)| *a != b), None);
    actual
}

#[test]
fn only_an_unchanged_internal_refresh_can_keep_the_entire_frame() {
    use crate::{app::App, edit::Cmd, tab::State};
    use fastedit_core::{Document, EditKind, Enc, Snapshot, Source};
    use std::sync::atomic::Ordering;

    let size = (584, 148);
    #[track_caller]
    fn check(a: &mut App, internal: bool, unchanged: bool) {
        let before = a.unchanged_refreshes;
        let caret = a.paint_window(internal);
        assert!(a.frame_complete);
        assert_eq!(a.unchanged_refreshes - before, u64::from(unchanged), "dpi={}", a.dpi);
        compare_with_full(a, caret);
    }
    for dpi in [96.0, 120.0, 144.0] {
        let (h, _window) = owned_test_window(size.0 as i32, size.1 as i32);
        let mut a = App::new(h, dpi).unwrap();
        a.size = size;
        readable_target(&mut a.gfx, size);
        let src = Source::from_bytes(vec![b'a'; 100], Enc::Utf8);
        a.tab_mut().reset(Document::new(Snapshot::from_source(src.clone(), Enc::Utf8)), src);
        a.tab_mut().buf.opening = 1;
        a.tab_mut().buf.state = State::Copying;
        a.add_tab();
        let exact = dpi != 120.0;
        check(&mut a, true, false);
        check(&mut a, true, exact);
        check(&mut a, false, false);
        a.tab().buf.progress.store(73, Ordering::Relaxed);
        check(&mut a, true, false);
        check(&mut a, true, exact);
        a.tab_mut().buf.state = State::Ready;
        check(&mut a, true, false);
        // Only the status text on the right changes.
        a.tab_mut().buf.crlf = !a.tab().buf.crlf;
        check(&mut a, true, false);
        a.blink = !a.blink;
        check(&mut a, true, false);
        a.tabs[1].buf.external = Some("檔案已變更");
        check(&mut a, true, false);
        a.tabs[1].buf.path = Some("renamed.txt".into());
        check(&mut a, true, false);
        a.here().push(Cmd::Insert("改".into(), EditKind::Typing));
        check(&mut a, true, false);
        check(&mut a, true, exact);
        a.tab_mut().buf.message = "m".repeat(LABEL_BYTES + 1);
        check(&mut a, true, false);
        check(&mut a, true, false);
        a.tab_mut().buf.message.clear();
        check(&mut a, true, false);
        check(&mut a, true, exact);
        // The layout is still the same but the old target is gone.
        readable_target(&mut a.gfx, size);
        check(&mut a, true, false);
        check(&mut a, true, exact);
        assert!(a.tab().view.caret > 0);
        a.here().view.anchor = 0;
        check(&mut a, true, false);
        check(&mut a, true, false);
        a.tab_mut().view.anchor = a.tab().view.caret;
        a.tab_mut().view.comp = Some((vec![0x3105], 1));
        check(&mut a, true, false);
        check(&mut a, true, false);
        a.tab_mut().view.comp = None;
        a.strip.tip_for = Some(a.id());
        check(&mut a, true, false);
        check(&mut a, true, false);
        a.strip.tip_for = None;
        a.find_open = Some(false);
        check(&mut a, true, false);
        check(&mut a, true, false);
        a.find_open = None;
        check(&mut a, true, false);
        check(&mut a, true, exact);
        // Even a same-size resize invalidates a retained target.
        a.gfx.resize(size.0, size.1);
        check(&mut a, true, false);
        check(&mut a, true, exact);
        // An incomplete view must lose the previous frame.
        let before = a.unchanged_refreshes;
        a.tab_mut().buf.parked = Some(crate::memory::Parked::Session(None));
        a.paint_window(true);
        assert!(!a.frame_complete && a.painted.is_none());
        assert_eq!(a.unchanged_refreshes, before);
        a.tab_mut().buf.parked = None;
        check(&mut a, true, false);
        check(&mut a, true, exact);
    }
}

#[test]
fn loaded_text_waits_for_a_missing_line_number_before_reuse() {
    use fastedit_core::{rows::CUT, source::PAGE, Access, Document, EditKind, Enc, Snapshot, Source};
    use std::sync::Arc;
    let area = crate::session::tests::Area::new();
    let path = area.0.join("page");
    let bytes = b"z\n".repeat(PAGE);
    std::fs::write(&path, &bytes).unwrap();
    let source = Source::from_pinned(&path, std::fs::File::open(&path).unwrap(), bytes.len() as u64, Arc::new(|| {}));
    assert!(source.build_index(Enc::Utf8, 1, &Default::default(), &|_| {}));
    source.chunk(0, Access::Block).unwrap();
    let mut doc = Document::new(Snapshot::from_source(source.clone(), Enc::Utf8));
    // The later piece's line count needs its starting offset on page zero.
    doc.edit(3, 3, b"x", 3, EditKind::Single);
    assert!(doc.snapshot().newlines().is_some());
    let mut owned = editor(96.0, "a");
    let a = &mut owned.app;
    let tab = a.tab_mut();
    tab.reset(doc, source.clone());
    let top = PAGE as u64 + 8 * CUT + 1;
    (tab.view.top, tab.view.caret, tab.view.anchor, tab.view.reveal) = (top, top, top, false);
    source.drop_pages();
    source.chunk(PAGE as u64, Access::Block).unwrap();
    assert!(a.paint().is_some());
    assert!(!a.tab().view.rows.is_empty());
    assert!(!a.frame_complete && a.painted.is_none());
    source.chunk(0, Access::Block).unwrap();
    assert!(a.paint().is_some());
    assert!(a.frame_complete && a.painted.is_some());
}

#[test]
fn a_narrow_window_keeps_the_backup_and_recent_files_warning_visible() {
    use crate::session::DELAYED_CLEAR;
    for dpi in [96.0, 144.0, 192.0] {
        let mut owned = editor(dpi, "a");
        let a = &mut owned.app;
        a.tab_mut().buf.message = "頁籤提示".into();
        a.kept = Some(format!("{DELAYED_CLEAR}無法儲存設定。"));
        a.paint();
        let warning = a
            .gfx
            .labels
            .iter()
            .find(|label| label.text.starts_with(DELAYED_CLEAR))
            .expect("missing warning");
        let needed = width(&a.gfx.ui_layout(DELAYED_CLEAR).unwrap());
        assert!(
            warning.size.0 >= needed,
            "{dpi}: {} < {needed}",
            warning.size.0
        );
        assert!(warning.size.0 + crate::view::PAD <= a.size.0 as f32 * 96.0 / dpi);
        a.kept = Some("已停用備份".into());
        a.paint();
        assert!(a
            .gfx
            .labels
            .iter()
            .any(|label| label.text.contains("UTF-8")));
    }
}

#[test]
fn retained_tabs_match_the_first_frame_after_status_and_pointer_changes() {
    use crate::{app::App, tab::State, tabs::Hit};
    use fastedit_core::{Document, EditKind, Enc, Snapshot, Source};
    use std::sync::atomic::Ordering;

    let size = (672, 164);
    let (hwnd, _window) = owned_test_window(size.0 as i32, size.1 as i32);
    let mut a = App::new(hwnd, 96.0).unwrap();
    a.size = size;
    a.blink = false;
    readable_target(&mut a.gfx, size);
    let src = Source::from_bytes(vec![b'a'; 100], Enc::Utf8);
    a.tab_mut().reset(Document::new(Snapshot::from_source(src.clone(), Enc::Utf8)), src);
    a.tab_mut().buf.opening = 1;
    a.tab_mut().buf.state = State::Copying;
    let other = a.add_tab();
    let compare = |a: &mut App, reuse: bool| {
        let before = a.strip_reuses;
        let caret = a.paint();
        assert!(a.frame_complete);
        assert_eq!(a.strip_reuses - before, u64::from(reuse));
        compare_with_full(a, caret)
    };
    let empty = compare(&mut a, false);
    a.tab().buf.progress.store(73, Ordering::Relaxed);
    let copying = compare(&mut a, true);
    assert!(empty != copying);
    a.tabs[1].buf.doc.edit(0, 0, b"x", 0, EditKind::Single);
    assert!(copying != compare(&mut a, false));
    a.tabs[1].buf.state = State::ReadOnly;
    let locked = compare(&mut a, false);
    a.tabs[1].buf.external = Some("檔案已變更");
    assert!(locked != compare(&mut a, false));
    a.tabs[1].buf.external = None;
    assert!(locked == compare(&mut a, false));
    // All sources of the same padlock produce identical pixels.
    a.tabs[1].buf.state = State::Ready;
    a.tabs[1].buf.read_only = true;
    assert!(locked == compare(&mut a, true));
    a.tabs[1].buf.read_only = false;
    a.tabs[1].buf.locked = true;
    assert!(locked == compare(&mut a, true));
    a.tabs[1].buf.locked = false;
    a.tabs[1].buf.state = State::Incomplete;
    assert!(locked == compare(&mut a, true));
    a.tabs[1].buf.state = State::Ready;
    assert!(locked != compare(&mut a, false));
    a.tabs[0].mark.pinned = true;
    compare(&mut a, false);
    a.tabs[0].mark.color = 1;
    compare(&mut a, false);
    a.focused = false;
    compare(&mut a, false);
    for hit in [Hit::Tab(other), Hit::Close(other)] {
        a.strip.hover = Some(hit);
        let hover = compare(&mut a, false);
        a.strip.pressed.down(Some(hit));
        assert!(hover != compare(&mut a, false));
        a.strip.pressed.lost();
        assert!(hover == compare(&mut a, false));
    }
    a.strip.hover = None;
    a.strip.drag.press(other, (120, 14));
    assert!(a.strip.drag.motion((size.0 as i32 - 1, 14), (4, 4)));
    let right = compare(&mut a, false);
    assert!(a.strip.has_drop());
    compare(&mut a, true);
    assert!(a.strip.drag.motion((0, 14), (4, 4)));
    assert!(right != compare(&mut a, false));
    assert!(a.strip.has_drop());
    assert!(a.strip.cancel_drag());
    compare(&mut a, false);
    a.strip.set_single(true);
    for _ in 0..12 {
        a.add_tab();
    }
    compare(&mut a, false);
    a.strip.scroll(1);
    compare(&mut a, false);
    compare(&mut a, true);
    a.strip.hover = Some(Hit::List);
    compare(&mut a, false);
    a.strip.hover = None;
    compare(&mut a, false);
    a.strip.tip_for = Some(other);
    compare(&mut a, false);
    a.strip.tip_for = None;
    compare(&mut a, false);
    a.gfx.resize(size.0, size.1);
    compare(&mut a, false);
    compare(&mut a, true);
    a.strip.set_single(false);
    let first = compare(&mut a, false);
    a.strip.scroll(1);
    assert!(first != compare(&mut a, false));
    compare(&mut a, true);
    // Two empty tabs still have distinct document and strip identities.
    a.tabs[2].buf.opening = 1;
    a.tabs[3].buf.opening = 1;
    a.activate_at(2);
    let empty_tab = compare(&mut a, false);
    a.activate_at(3);
    assert!(empty_tab != compare(&mut a, false));
    a.activate_at(0);
    // No document pixels separate the status bar from the tabs.
    // Reusing either would reverse the drawing order in their overlap.
    a.size.1 = 40;
    a.gfx.resize(size.0, a.size.1);
    compare(&mut a, false);
    assert_eq!(a.here().body(), 0.0);
    a.tab().buf.progress.store(95, Ordering::Relaxed);
    compare(&mut a, false);
    assert!(a.painted.is_none());
    assert_eq!(a.tab().buf.doc.snapshot().read(0, 100, crate::view::UI).unwrap(), vec![b'a'; 100]);
    assert_eq!(a.tabs[1].buf.doc.snapshot().read(0, 1, crate::view::UI).unwrap(), b"x");
}

#[test]
fn reusing_the_document_matches_a_full_repaint_pixel_for_pixel() {
    use crate::{app::App, edit::Cmd};
    use fastedit_core::EditKind;

    let (hwnd, _window) = owned_test_window(456, 184);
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
    // A hit test can discover a failed piece beyond the visible part
    // after a successful paint, without changing a single visible pixel.
    let before = a.unchanged_refreshes;
    a.paint_window(true);
    assert_eq!(a.unchanged_refreshes, before + 1);
    let row = a.here().row(second).unwrap();
    let unseen = row.text.line.cache.iter().rfind(|p| p.layout.get().is_none()).unwrap();
    unseen.layout.set(None).unwrap();
    assert!(row.text.line.layout_failed());
    a.paint_window(true);
    assert_eq!(a.unchanged_refreshes, before + 1);
    assert!(!a.frame_complete && a.painted.is_none());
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
}

/// Field order drops the render target before its hidden window.
struct Editor<W> {
    app: crate::app::App,
    _window: W,
}

/// A window-sized editor on a target whose pixels can be read back.
fn editor(dpi: f32, text: &str) -> Editor<impl Drop> {
    let (hwnd, window) = owned_test_window(432, 200);
    let mut a = crate::app::App::new(hwnd, dpi).unwrap();
    a.size = (432, 200);
    a.focused = true;
    a.tab_mut().buf.doc.edit(0, 0, text.as_bytes(), 0, fastedit_core::EditKind::Single);
    a.tab_mut().view.reveal = false;
    readable_target(&mut a.gfx, a.size);
    Editor { app: a, _window: window }
}

/// Restore the previous injection even if a test unwinds.
fn fail_layout_on(unit: u16) -> impl Drop {
    struct Restore(Option<u16>);
    impl Drop for Restore {
        fn drop(&mut self) {
            FAIL_LAYOUT.set(self.0);
        }
    }
    Restore(FAIL_LAYOUT.replace(Some(unit)))
}

/// The colours between two columns of the row at `top`.
fn colours(a: &crate::app::App, pixels: &[u32], columns: std::ops::Range<f32>, top: f32) -> std::collections::HashSet<u32> {
    assert_eq!(a.dpi, 96.0, "the sample coordinates must be physical pixels");
    let width = a.size.0 as usize;
    let rows = top.ceil() as usize..(top + a.gfx.line_height).floor() as usize;
    rows.flat_map(|y| (columns.start.ceil() as usize..columns.end.floor() as usize).map(move |x| pixels[y * width + x])).collect()
}

#[test]
fn mixed_direction_selection_pixels_match_the_deleted_bytes_in_both_directions() {
    for (anchor, caret) in [(2, 6), (6, 2)] {
        let mut owned = editor(96.0, "abc אבגד xyz\nnext");
        let a = &mut owned.app;
        a.focused = false;
        let v = &mut a.tab_mut().view;
        (v.anchor, v.caret) = (anchor, caret);
        assert_eq!(v.selection(), (2, 6));
        a.paint();
        assert!(a.frame_complete);
        let pixels = read_pixels(&a.gfx);
        let row = a.here().row(0).unwrap();
        let layout = row.text.line.layout(0).unwrap();
        for unit in 0..row.text.line.text.len() {
            let (_, m) = hit_position(layout, unit).unwrap();
            let x = a.tab().view.text_origin() + m.left + m.width / 2.0;
            // GetPixel returns a COLORREF with red in the low byte.
            let colours = colours(a, &pixels, x - 1.5..x + 1.5, a.head());
            assert_eq!(colours.contains(&(COLOR.selection.swap_bytes() >> 8)), (2..5).contains(&unit), "{unit}");
        }
        a.here().push(crate::edit::Cmd::Delete);
        a.paint();
        let snap = a.tab().buf.doc.snapshot();
        assert_eq!(snap.read(0, snap.len(), crate::view::UI).unwrap(), "abבגד xyz\nnext".as_bytes());
    }
}

#[test]
fn a_caret_scrolled_off_to_the_left_is_not_drawn() {
    // Only spaces: whatever is dark in the row is the caret.
    let mut owned = editor(96.0, &" ".repeat(400));
    let a = &mut owned.app;
    let (top, lh) = (a.head(), a.gfx.line_height);
    a.tab_mut().view.x = 500.0;
    let at = a.paint().unwrap();
    let gutter = a.tab().view.gutter;
    let shown = colours(a, &read_pixels(&a.gfx), gutter..432.0, top);
    assert_eq!(shown.len(), 1, "no caret at the edge of the line numbers");
    assert_eq!(at.0, gutter as i32, "the input method stays in view");
    assert!(lh > 0.0);
    a.tab_mut().view.x = 0.0;
    a.paint();
    assert!(colours(a, &read_pixels(&a.gfx), gutter..432.0, top).len() > 1);
}

#[test]
fn a_row_that_cannot_be_laid_out_says_so_and_the_rows_below_are_shown() {
    let mut owned = editor(96.0, "first\nbad ¤\nthird");
    let a = &mut owned.app;
    a.focused = false;
    {
        let _fail = fail_layout_on(0xa4);
        a.paint();
    }
    assert_eq!(FAIL_LAYOUT.get(), None);
    assert!(!a.frame_complete);
    assert_eq!(a.tab().view.rows.len(), 3);
    let (lh, gutter) = (a.gfx.line_height, a.tab().view.gutter);
    let pixels = read_pixels(&a.gfx);
    for row in [1, 2] {
        assert!(colours(a, &pixels, gutter..432.0, a.head() + row as f32 * lh).len() > 1, "row {row}");
    }
    let y = (a.head() + 2.5 * lh) as i32;
    let point = a.here().hit(gutter as i32, y).expect("third row before retry");
    assert_eq!(a.here().hit_byte(&point), Some("first\nbad ¤\n".len() as u64));
    // The next frame tries again, and succeeds.
    a.paint();
    assert!(a.frame_complete);
}

#[test]
fn reusing_a_marked_piece_on_a_new_target_keeps_no_brush_or_old_marks() {
    let size = (280, 60);
    let (hwnd, _window) = owned_test_window(size.0 as i32, size.1 as i32);
    let mut g = Gfx::new(hwnd, 15.0).unwrap();
    let text = vec![b'W' as u16; 1024];
    let mut old = g.line(text.clone());
    old.marks.stand_ins.push(0..4);
    let paint = |g: &mut Gfx, line: &Line| {
        assert!(g.frame(size, 96.0, |c| {
            c.clear(rgb(0xFFFFFF));
            c.line(0.0, 0.0, line, rgb(0), (0.0, size.0 as f32));
        }));
        read_pixels(g)
    };
    readable_target(&mut g, size);
    let marked = paint(&mut g, &old);
    let piece = old.layout(0).unwrap();
    let mut effect = None;
    // SAFETY: the first visible unit is present, and the output lives past the call.
    unsafe { piece.GetDrawingEffect(0, &mut effect, None) }.unwrap();
    assert!(effect.is_none());
    let plain = g.line(text);
    plain.reuse(&old);
    assert_eq!(plain.layout(0).unwrap().as_raw(), piece.as_raw());
    g.target = None;
    readable_target(&mut g, size);
    let normal = paint(&mut g, &plain);
    assert!(marked != normal);
    assert!(paint(&mut g, &old) == marked);
    {
        let _fail = fail_layout_on(b'W' as u16);
        assert!(!g.frame(size, 96.0, |c| {
            c.clear(rgb(0xFFFFFF));
            c.line(0.0, 0.0, &old, rgb(0), (0.0, size.0 as f32));
        }));
        assert!(!g.has_frame(96.0));
        assert!(read_pixels(&g) == normal);
    }
    old.marks.stand_ins.clear();
    assert!(paint(&mut g, &old) == normal);
}

fn mark_pixels(g: &mut Gfx, size: (u32, u32), line: &Line, origin: f32) -> Vec<u32> {
    assert!(g.frame(size, 96.0, |c| {
        c.clear(rgb(0xFFFFFF));
        c.line(origin, 0.0, line, rgb(0), (0.0, size.0 as f32));
    }));
    read_pixels(g)
}

#[test]
fn a_space_dot_follows_its_own_cluster_across_direction_changes() {
    let size = (240, 48);
    let (hwnd, _window) = owned_test_window(size.0 as i32, size.1 as i32);
    let mut g = Gfx::new(hwnd, 18.0).unwrap();
    readable_target(&mut g, size);
    for text in ["abc\u{a0}אבג", "אבג\u{a0}xyz", "a אב\u{a0}גד z", "x\u{a0}"] {
        let mut line = g.line(text.encode_utf16().collect());
        let unit = line.text.iter().position(|&c| c == 0xa0).unwrap();
        let (mut x, mut y, mut hit) = (0.0, 0.0, DWRITE_HIT_TEST_METRICS::default());
        // SAFETY: this unit is in the single layout and all results are local.
        unsafe { line.layout(0).unwrap().HitTestTextPosition(unit as u32, false, &mut x, &mut y, &mut hit) }.unwrap();
        assert!(hit.width > 0.0);
        let plain = mark_pixels(&mut g, size, &line, 8.0);
        line.marks.spaces.push(unit);
        let marked = mark_pixels(&mut g, size, &line, 8.0);
        let columns: Vec<_> = plain.iter().zip(marked).enumerate().filter_map(|(i, (&a, b))| {
            (a != b).then_some(i % size.0 as usize)
        }).collect();
        assert!(!columns.is_empty(), "{text:?}");
        let centre = (columns.iter().min().unwrap() + columns.iter().max().unwrap() + 1) as f32 / 2.0 - 8.0;
        assert!((centre - (hit.left + hit.width / 2.0)).abs() <= 1.0, "{text:?} {centre}");
    }
}

#[test]
fn marking_across_a_piece_boundary_clips_to_both_visible_pieces() {
    let size = (280, 60);
    let (hwnd, _window) = owned_test_window(size.0 as i32, size.1 as i32);
    let mut g = Gfx::new(hwnd, 15.0).unwrap();
    readable_target(&mut g, size);
    let mut line = g.line(vec![b'W' as u16; 1024]);
    let cut = line.pieces[1].end;
    let origin = 140.0 - line.x_of(cut);
    let plain = mark_pixels(&mut g, size, &line, origin);
    line.marks.stand_ins.push(cut - 2..cut + 2);
    let marked = mark_pixels(&mut g, size, &line, origin);
    for columns in [0..140, 140..280] {
        assert!(plain.iter().zip(&marked).enumerate().any(|(i, (a, b))| a != b && columns.contains(&(i % 280))));
    }
    line.marks.stand_ins = vec![cut - 2..cut, cut..cut + 2];
    assert!(mark_pixels(&mut g, size, &line, origin) == marked);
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
        let mut owned = editor(96.0, text);
        let a = &mut owned.app;
        a.focused = false;
        a.paint();
        let (top, gutter) = (a.head(), a.tab().view.gutter);
        let found = colours(a, &read_pixels(&a.gfx), gutter..432.0, top);
        assert_eq!(found.len() > 1, drawn, "{text:?}");
        let dark = |c: &u32| (c & 0xff) + (c >> 8 & 0xff) + (c >> 16 & 0xff) < 0x100;
        assert_eq!(found.iter().any(dark), ink, "{text:?}: {found:x?}");
        assert_eq!(a.tab().buf.doc.snapshot().len(), text.len() as u64);
    }
}

#[test]
fn frames_that_fail_are_counted_until_one_succeeds() {
    use crate::window::{flagged, redraw_delay};
    let (hwnd, _window) = owned_test_window(200, 100);
    let mut a = crate::app::App::new(HWND::default(), 96.0).unwrap();
    for n in 1..=6 {
        a.paint();
        assert_eq!(a.draw_failures, n);
    }
    (a.size, a.gfx.hwnd) = ((200, 100), hwnd);
    a.paint();
    assert_eq!(a.draw_failures, 0);
    assert_eq!([1, 2, 3, 40].map(redraw_delay), [50, 100, 200, 5000]);
    assert_eq!(flagged("a".into(), 4), "a");
    assert_ne!(flagged("a".into(), 5), "a");
}
