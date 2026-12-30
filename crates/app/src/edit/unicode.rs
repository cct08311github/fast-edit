//! Exercise the same DirectWrite rows, byte mapping and commands used by the window.
use super::{Cmd, Move};
use crate::app::App;
use crate::view::Point;
use fastedit_core::{Access, Document, Enc, Snapshot, Source};
use windows::Win32::Foundation::HWND;

fn bytes(a: &App) -> Vec<u8> {
    let s = a.tab().buf.doc.snapshot();
    s.read(0, s.len(), Access::Block).unwrap()
}

#[test]
fn double_click_on_an_empty_row_or_at_the_end_of_a_line_keeps_valid_offsets() {
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    for enc in [Enc::Utf8, Enc::Utf16Le, Enc::Utf16Be] {
        for (line, ending) in [("", ""), ("", "\r\n"), ("人〻", ""), ("〡〢〣", "\n")] {
            let bytes = enc.encode(&format!("{line}{ending}")).unwrap();
            let end = enc.encode(line).unwrap().len() as u64;
            let source = Source::from_bytes(bytes, enc);
            a.tab_mut().reset(Document::new(Snapshot::from_source(source.clone(), enc)), source);
            a.push(Cmd::Word(Point::tracked(end)));
            assert!(a.tab().view.queue.is_empty());
            assert_eq!(a.tab().view.selection(), (0, end), "{line} {enc:?}");
        }
    }
}

#[test]
fn double_click_and_word_moves_use_the_same_accent_and_space_boundaries() {
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    for enc in [Enc::Utf8, Enc::Utf16Le, Enc::Utf16Be] {
        for (first, separator, second) in [
            ("café", "\u{a0}", "naïve"), ("cafe\u{301}", "\u{202f}", "Müller"),
            ("中", "\u{2003}", "文"), ("a", "×", "b"), ("é", "÷", "x"),
        ] {
            let first_end = enc.encode(first).unwrap().len() as u64;
            let next = first_end + enc.encode(separator).unwrap().len() as u64;
            let content = enc.encode(&format!("{first}{separator}{second}")).unwrap();
            let last = content.len() as u64;
            let source = Source::from_bytes(content, enc);
            a.tab_mut().reset(Document::new(Snapshot::from_source(source.clone(), enc)), source);
            a.push(Cmd::Word(Point::tracked(0)));
            assert_eq!(a.tab().view.selection(), (0, first_end));
            a.push(Cmd::Word(Point::tracked(next)));
            assert_eq!(a.tab().view.selection(), (next, last));
            a.push(Cmd::Move(Move::WordLeft, false));
            assert_eq!(a.tab().view.caret, next);
            let spaced = separator.chars().next().unwrap().is_whitespace();
            if !spaced {
                a.push(Cmd::Move(Move::WordLeft, false));
                assert_eq!(a.tab().view.caret, first_end);
            }
            a.push(Cmd::Move(Move::WordLeft, false));
            assert_eq!(a.tab().view.caret, 0);
            a.push(Cmd::Move(Move::WordRight, true));
            assert_eq!(a.tab().view.selection(), (0, if spaced { next } else { first_end }));
        }
    }
}

#[test]
fn a_rejected_edit_does_not_move_the_caret_or_destroy_redo() {
    use fastedit_core::EditKind;
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    a.push(Cmd::Insert("中b".into(), EditKind::Single));
    a.push(Cmd::Insert("!".into(), EditKind::Single));
    a.push(Cmd::Undo);
    assert_eq!(bytes(&a), "中b".as_bytes());
    let revision = a.tab().buf.doc.revision();
    let pos = (a.tab().view.anchor, a.tab().view.caret);
    let mut row = a.here().row(0).unwrap();
    let v = &mut a.tab_mut().view;
    v.visible_rows(96.0, [(&mut row, 28.0)].into_iter());
    v.queue.push_back(Cmd::Click { point: Point::tracked(4), extend: false });
    for (from, to) in [(2, 2), (4, 1), (0, 5), (u64::MAX, u64::MAX)] {
        assert_eq!(a.here().edit(from, to, b"x", EditKind::Single), Some(false));
        assert_eq!(a.tab().buf.doc.revision(), revision);
        assert_eq!((a.tab().view.anchor, a.tab().view.caret), pos);
        assert!(a.tab().buf.message.contains("保留原文"));
        let v = &mut a.tab_mut().view;
        assert_eq!(v.rows, [(0, 28.0)]);
        assert_eq!(v.queue.front_mut().unwrap().point().unwrap().offset(revision), Some(4));
    }
    a.here().pump();
    assert_eq!(a.tab().view.selection(), (4, 4));
    a.push(Cmd::Redo);
    assert_eq!(bytes(&a), "中b!".as_bytes());
}

#[test]
fn a_rejected_line_break_leaves_the_queued_click_in_the_painted_row() {
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    let source = Source::from_bytes(b"a\rb\rc".to_vec(), Enc::Utf8);
    a.tab_mut().reset(Document::new(Snapshot::from_source(source.clone(), Enc::Utf8)), source);
    let mut p = a.here();
    assert!(p.snap().cr_only());
    let mut row = p.row(2).unwrap();
    p.view.visible_rows(96.0, [(&mut row, 28.0)].into_iter());
    let point = p.hit(58, 28).unwrap();
    p.view.queue.push_back(Cmd::Click { point, extend: false });
    assert_eq!(p.edit(0, 0, b"\n", fastedit_core::EditKind::Single), Some(false));
    assert!(p.buf.message.contains("純 CR"));
    assert!(matches!(p.view.queue.front(), Some(Cmd::Click { point: Point::Row { start: 2, .. }, .. })));
    assert_eq!(p.view.rows, [(2, 28.0)]);
    p.pump();
    assert_eq!(p.view.selection(), (2, 2));
    assert!(!p.buf.doc.dirty());
}

#[test]
fn end_and_far_right_click_stop_on_the_last_whole_cluster_of_a_cut_row() {
    use fastedit_core::rows::CUT;
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    for enc in [Enc::Utf8, Enc::Utf16Le, Enc::Utf16Be] {
        for cluster in ["e\u{301}", "😀"] {
            let bytes = enc.encode(cluster).unwrap();
            let prefix = CUT as usize - bytes.len();
            let mut data = enc.encode(&"x".repeat(prefix / enc.unit())).unwrap();
            data.extend(bytes);
            data.extend(enc.encode("z\r\nend").unwrap());
            let src = Source::from_bytes(data, enc);
            a.tab_mut().reset(Document::new(Snapshot::from_source(src.clone(), enc)), src);
            let row = a.here().row(0).unwrap();
            assert_eq!(row.next, Some(CUT));
            assert_eq!(row.to, CUT);
            let expected = prefix as u64;
            a.here().push(Cmd::Move(Move::End, false));
            assert_eq!(a.tab().view.caret, expected, "{enc:?}, {cluster}");
            assert_eq!(row.at_x(1e6), expected);
            a.here().push(Cmd::Move(Move::Right, false));
            assert_eq!(a.tab().view.caret, CUT);
            a.here().push(Cmd::Move(Move::Left, false));
            assert_eq!(a.tab().view.caret, expected);
            a.here().push(Cmd::Move(Move::DocEnd, false));
            let end = a.tab().view.caret;
            a.here().push(Cmd::Move(Move::End, false));
            assert_eq!(a.tab().view.caret, end);
        }
    }
}

#[test]
fn zero_width_does_not_scroll_beyond_the_caret() {
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    a.here().push(Cmd::Insert("abc".into(), fastedit_core::EditKind::Single));
    a.tab_mut().view.gutter = 42.0;
    for width in [0, 1, 42, 200] {
        a.size = (width, 192);
        for at in [0, 2, 0] {
            a.here().push(Cmd::Select(at, at));
            let x = a.here().row(0).unwrap().x(at);
            a.here().show_caret().unwrap();
            let offset = a.tab().view.x;
            assert!(offset >= 0.0 && offset <= x);
            a.here().show_caret().unwrap();
            assert_eq!(a.tab().view.x, offset);
        }
    }
}

#[test]
fn history_never_changes_an_unavailable_document_or_requests_a_copy() {
    use crate::tab::State;
    for state in [State::Loading, State::Copying, State::Incomplete, State::ReadOnly] {
        let mut a = App::new(HWND::default(), 96.0).unwrap();
        a.here().push(Cmd::Insert("abc".into(), fastedit_core::EditKind::Single));
        a.tab_mut().buf.state = state;
        a.here().push(Cmd::Undo);
        assert_eq!(bytes(&a), b"abc");
        a.tab_mut().buf.state = State::Ready;
        a.here().push(Cmd::Undo);
        assert!(bytes(&a).is_empty());
        a.tab_mut().buf.state = state;
        a.here().push(Cmd::Redo);
        assert!(bytes(&a).is_empty());
        assert!(a.modals.is_empty() && !a.tab().buf.copy_asked && a.tab().view.queue.is_empty());
        a.tab_mut().buf.state = State::Ready;
        a.here().push(Cmd::Redo);
        assert_eq!(bytes(&a), b"abc");
    }
}

#[test]
fn mouse_commands_before_paint_keep_a_real_row_at_the_top() {
    use fastedit_core::{rows::CUT, EditKind};

    let mut text = vec![b'a'; 3 * CUT as usize];
    text[1700] = b' ';
    text[1740] = b'0';
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    a.size = (500, 540);
    // A small wheel delta can round to zero. Scrolling down is also
    // a no-op here because the whole file fits in the window.
    for (scroll, selection) in [
        (Some(0), (1711, 1711)),
        (Some(1), (1711, 1711)),
        (Some(-1), (1711, 1711)),
        (None, (1701, 1701)),
        (None, (1701, 1710)),
    ] {
        let source = Source::from_bytes(text.clone(), Enc::Utf8);
        a.tab_mut().reset(Document::new(Snapshot::from_source(source.clone(), Enc::Utf8)), source);
        let mut row = a.here().row(1701).unwrap();
        let v = &mut a.tab_mut().view;
        (v.top, v.anchor, v.caret) = (1701, 1710, 1710);
        v.visible_rows(96.0, [(&mut row, 28.0)].into_iter());
        drop(row);
        assert!(matches!(a.here().hit(0, 30), Some(Point::Row { start: 1701, .. })));
        assert_eq!(a.here().snap().row_start(1710, Access::Cached), Some(1701));
        a.here().push(Cmd::Insert(" ".into(), EditKind::Single));
        assert!(a.tab().view.rows.is_empty());
        assert_eq!(a.here().snap().row_start(1711, Access::Cached), Some(1711));
        // The old cut is now inside a row. A click in the gutter
        // must still stop at the start that was on screen.
        assert_eq!(a.here().hit_byte(&Point::Row { start: 1701, x: -20.0 }), Some(1701));
        let command = if let Some(n) = scroll {
            Cmd::Scroll(n)
        } else {
            let point = a.here().hit(58, 30).unwrap();
            if selection.0 == selection.1 { Cmd::Click { point, extend: false } } else { Cmd::Word(point) }
        };
        a.here().push(command);
        if a.tab().view.reveal {
            a.here().show_caret().unwrap();
        }
        assert_eq!(a.tab().view.top, 0, "selection={selection:?}");
        assert_eq!(a.tab().view.selection(), selection);
        a.here().push(Cmd::Undo);
        assert_eq!(bytes(&a), text);
    }
}

fn paged(text: &[u8]) -> (App, std::sync::Arc<Source>) {
    use std::{io::Write, os::windows::fs::OpenOptionsExt, sync::Arc};
    use windows::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE;

    let mut a = App::new(HWND::default(), 96.0).unwrap();
    let path = crate::session::tests::test_root().join(format!("fastedit-mouse-{}", crate::files::unique()));
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE.0)
        .open(&path)
        .unwrap();
    file.write_all(text).unwrap();
    let source = Source::from_pinned(&path, file, text.len() as u64, Arc::new(|| {}));
    assert!(source.build_index(Enc::Utf8, 1, &Default::default(), &|_| {}));
    a.tab_mut().reset(Document::new(Snapshot::from_source(source.clone(), Enc::Utf8)), source.clone());
    (a, source)
}

#[test]
fn queued_clicks_follow_the_original_line_across_a_page_miss() {
    use fastedit_core::EditKind;

    let text = b"aaa\nbbb\nccc\nddd";
    for word in [false, true] {
        for (from, to, insert, target, width) in [(1, 1, "中", 11, 3), (0, 4, "", 4, 3), (0, 15, "", 0, 0)] {
            let (mut a, source) = paged(text);
            let v = &mut a.tab_mut().view;
            (v.anchor, v.caret) = (from, to);
            v.rows.extend([(0, 28.0), (4, 48.0), (8, 68.0), (12, 88.0)]);
            let point = a.here().hit(58, 70).unwrap();
            assert!(matches!(point, Point::Row { start: 8, x: 0.0 }));
            let edit = if insert.is_empty() { Cmd::Delete } else { Cmd::Insert(insert.into(), EditKind::Single) };
            let click = if word { Cmd::Word(point) } else { Cmd::Click { point, extend: false } };
            // Queue both before pumping so that even an immediate read
            // completion cannot race the test's inspection of the queue.
            a.tab_mut().view.queue.extend([edit, click]);
            a.here().pump();
            assert_eq!(a.tab().view.queue.len(), 2);
            source.chunk(0, Access::Block).unwrap();
            a.here().pump();
            assert!(a.tab().view.queue.is_empty());
            assert_eq!(a.tab().view.selection(), (target, target + if word { width } else { 0 }));
            a.here().push(Cmd::Undo);
            assert_eq!(bytes(&a), text);
        }
    }
}

#[test]
fn queued_points_keep_the_clicked_character_across_a_join_or_new_prefix() {
    use fastedit_core::EditKind;

    for enc in [Enc::Utf8, Enc::Utf16Le, Enc::Big5] {
        for (text, prefix) in [("aaa\nbbb", ""), ("###\nbbb", ""), ("aaa\nbbb", "中 ")] {
            let before = enc.encode(text).unwrap();
            let start = enc.encode(&text[..4]).unwrap().len() as u64;
            let unit = enc.unit() as u64;
            let target = if prefix.is_empty() { start - unit } else { start + enc.encode(prefix).unwrap().len() as u64 };
            for word in [false, true] {
                for col in [0, 1] {
                    let mut a = App::new(HWND::default(), 96.0).unwrap();
                    let source = Source::from_bytes(before.clone(), enc);
                    a.tab_mut().reset(Document::new(Snapshot::from_source(source.clone(), enc)), source);
                    let x = a.here().row(start).unwrap().x(start + col * unit);
                    let point = Point::Row { start, x };
                    let v = &mut a.tab_mut().view;
                    v.caret = start;
                    v.anchor = if prefix.is_empty() { start - unit } else { start };
                    let edit = if prefix.is_empty() { Cmd::Delete } else { Cmd::Insert(prefix.into(), EditKind::Single) };
                    let click = if word { Cmd::Word(point) } else { Cmd::Click { point, extend: false } };
                    v.queue.extend([edit, click]);
                    a.here().pump();
                    assert!(a.tab().view.queue.is_empty());
                    let at = target + col * unit;
                    let first = if prefix.is_empty() && text.starts_with("aaa") { 0 } else { target };
                    let expected = if word { (first, target + 3 * unit) } else { (at, at) };
                    assert_eq!(a.tab().view.selection(), expected, "{enc:?} {text:?} {prefix:?} {word} {col}");
                    a.here().push(Cmd::Undo);
                    assert_eq!(bytes(&a), before);
                }
            }
        }
    }
}

#[test]
fn undo_and_redo_move_queued_clicks_with_the_text() {
    use fastedit_core::EditKind;

    let text = b"aaa\nbbb\nccc\nddd";
    let prefix = "long prefix ";
    let shift = prefix.len() as u64;
    let insert = || Cmd::Insert(prefix.into(), EditKind::Single);
    for word in [false, true] {
        let click = |start| {
            let point = Point::Row { start, x: 0.0 };
            if word { Cmd::Word(point) } else { Cmd::Click { point, extend: false } }
        };
        let check = |a: &mut App, target| {
            a.here().pump();
            assert!(a.tab().view.queue.is_empty());
            assert_eq!(a.tab().view.selection(), (target, target + if word { 3 } else { 0 }));
        };
        let (mut a, source) = paged(text);
        a.tab_mut().view.queue.extend([insert(), Cmd::Undo, click(8)]);
        a.here().pump();
        assert_eq!(a.tab().view.queue.len(), 3);
        source.chunk(0, Access::Block).unwrap();
        check(&mut a, 8);
        assert_eq!(bytes(&a), text);
        a.tab_mut().view.queue.extend([Cmd::Redo, click(8)]);
        check(&mut a, 8 + shift);
        a.tab_mut().view.queue.extend([Cmd::Undo, click(8 + shift)]);
        check(&mut a, 8);
        assert_eq!(bytes(&a), text);
        a.tab_mut().view.queue.extend([Cmd::SelectAll, Cmd::Delete, Cmd::Undo, click(8)]);
        check(&mut a, 8);
        assert_eq!(bytes(&a), text);
        a.tab_mut().view.queue.extend([Cmd::Move(Move::DocHome, false), insert(), Cmd::SelectAll, Cmd::Delete, Cmd::Undo, click(8)]);
        check(&mut a, 8 + shift);
        a.here().push(Cmd::Undo);
        assert_eq!(bytes(&a), text);
    }
}

#[test]
fn grouped_deletion_tracks_queued_and_unpainted_hits_even_after_a_mid_group_paint() {
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    let text = b"abcdefgh";
    let source = Source::from_bytes(text.to_vec(), Enc::Utf8);
    // Low bit first. Exercise both directions alone and alternating
    // directions within a single undo step.
    for (start, mask) in [(2, 0_u32), (7, 15), (4, 5), (4, 10)] {
        let delete = |i: u64| if mask & (1 << i) != 0 { Cmd::Backspace } else { Cmd::Delete };
        let boundary = |done: u64| start - (mask & ((1 << done) - 1)).count_ones() as u64;
        for done in 0..=2 {
            for pos in 0..=8 - done {
                a.tab_mut().reset(Document::new(Snapshot::from_source(source.clone(), Enc::Utf8)), source.clone());
                a.push(Cmd::Select(start, start));
                for i in 0..done {
                    a.push(delete(i));
                }
                let mut row = a.here().row(0).unwrap();
                let x = row.x(pos);
                let pixel = (a.tab().view.text_origin() + x).round() as i32;
                let v = &mut a.tab_mut().view;
                v.visible_rows(96.0, [(&mut row, 28.0)].into_iter());
                v.queue.extend((done..4).map(delete));
                v.queue.extend([Cmd::Undo, Cmd::Click { point: Point::Row { start: 0, x }, extend: false }]);
                a.pump();
                assert!(a.tab().view.queue.is_empty());
                let restored = if pos >= boundary(done) { pos + done } else { pos };
                assert_eq!(bytes(&a), text);
                assert_eq!(a.tab().view.selection(), (restored, restored), "mask={mask}, done={done}, pos={pos}");
                let hit = a.here().hit(pixel, 30).unwrap();
                assert_eq!(a.here().hit_byte(&hit), Some(restored));
                a.push(Cmd::Redo);
                let first = boundary(4);
                let deleted = if restored >= first + 4 { restored - 4 } else { restored.min(first) };
                let hit = a.here().hit(pixel, 30).unwrap();
                assert_eq!(a.here().hit_byte(&hit), Some(deleted));
                a.push(Cmd::Undo);
                assert_eq!(bytes(&a), text);
            }
        }
    }
}

#[test]
fn clicks_between_edits_and_the_next_paint_follow_the_last_visible_text() {
    use fastedit_core::EditKind;

    let mut a = App::new(HWND::default(), 96.0).unwrap();
    let text = b"aaa\nbbb\nccc\nddd";
    let source = Source::from_bytes(text.to_vec(), Enc::Utf8);
    a.tab_mut().reset(Document::new(Snapshot::from_source(source.clone(), Enc::Utf8)), source);
    let mut row = a.here().row(8).unwrap();
    a.tab_mut().view.visible_rows(96.0, [(&mut row, 28.0)].into_iter());
    drop(row);
    for c in [Cmd::Insert("long prefix ".into(), EditKind::Single), Cmd::SelectAll, Cmd::Delete, Cmd::Undo] {
        a.here().push(c);
    }
    let point = a.here().hit(58, 30).unwrap();
    a.here().push(Cmd::Word(point));
    assert_eq!(a.tab().view.selection(), (20, 23));
    a.here().push(Cmd::Undo);
    let point = a.here().hit(58, 30).unwrap();
    a.here().push(Cmd::Click { point, extend: false });
    assert_eq!(a.tab().view.selection(), (8, 8));
    assert_eq!(bytes(&a), text);
    a.tab_mut().view.drop_layouts();
    assert!(a.here().hit(58, 30).is_none());
}

#[test]
fn conversion_positions_respect_the_bom_multibyte_units_and_read_limit() {
    use fastedit_core::{convert::Eol, tree::Format};

    let lf = |start| Format { start, eol: Eol::Lf };
    for (enc, text, points) in [
        (Enc::Utf8, "😀b".to_string(), vec![(0, 2), (4, 6), (5, 8)]),
        (Enc::Big5, "中文".to_string(), vec![(0, 2), (2, 4), (4, 6)]),
        (Enc::Utf8, "a".repeat(8193), vec![(8192, 16386)]),
    ] {
        let before = Snapshot::from_source(Source::from_bytes(enc.encode(&text).unwrap(), enc), enc);
        let bytes = Enc::Utf16Le.encode(&format!("\u{feff}{text}")).unwrap();
        let after = Snapshot::from_source(Source::from_bytes(bytes, Enc::Utf16Le), Enc::Utf16Le);
        let mut doc = Document::new(before.clone());
        doc.converted(&before, after, lf(0), lf(2), 0).unwrap();
        let (_, from) = doc.history_target(true).unwrap();
        let to = doc.snapshot();
        assert_eq!(super::converted_point(to, from, 0), Some(Err(())));
        let mut changed = Document::new(to.clone());
        changed.edit(to.len(), to.len(), b"\n\0", to.len(), fastedit_core::EditKind::Single);
        assert_ne!(from.newlines(), changed.snapshot().newlines());
        assert_eq!(super::converted_point(from, changed.snapshot(), 0), Some(Err(())));
        for (old, new) in points {
            assert_eq!(super::converted_point(from, to, old), Some(Ok(new)));
            if new <= 8194 {
                assert_eq!(super::converted_point(to, from, new), Some(Ok(old)));
            }
        }
        if text.len() == 8193 {
            assert_eq!(super::converted_point(from, to, 8193), Some(Err(())));
            assert_eq!(super::converted_point(to, from, 16386), Some(Err(())));
        }
    }
}

#[test]
fn an_unavailable_undo_or_redo_keeps_the_conversion_running() {
    use crate::conversion::Action;
    use fastedit_core::convert::Target;

    let _one = crate::window::posted_alone();
    for step in [Cmd::Undo, Cmd::Redo] {
        let mut a = App::new(HWND::default(), 96.0).unwrap();
        let source = Source::from_bytes(b"abc".to_vec(), Enc::Utf8);
        a.tab_mut().reset(Document::new(Snapshot::from_source(source.clone(), Enc::Utf8)), source);
        a.change_format(Action::Rewrite(Target::Encoding { enc: Enc::Utf16Le, bom: true }));
        assert!(a.tab().buf.converting());
        a.push(step);
        assert!(a.tab().buf.converting() && a.tab().buf.message.contains("沒有可"));
        crate::window::run_posted(&mut a, |a| !a.tab().buf.converting());
        assert_eq!(a.here().enc(), Enc::Utf16Le);
    }
}

#[test]
fn an_immediately_unmappable_history_click_does_not_cancel_conversion() {
    use crate::conversion::Action;
    use fastedit_core::{batch::Change, convert::Target};

    let _one = crate::window::posted_alone();
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    let source = Source::from_bytes(b"abc def".to_vec(), Enc::Utf8);
    a.tab_mut().reset(Document::new(Snapshot::from_source(source.clone(), Enc::Utf8)), source);
    let edits = [Change { start: 0, end: 1, text: "hi" }, Change { start: 5, end: 6, text: "" }];
    assert!(a.tab_mut().buf.doc.edit_many(&edits, 0).unwrap());
    a.change_format(Action::Rewrite(Target::Encoding { enc: Enc::Utf16Le, bom: true }));
    assert!(a.tab().buf.converting());
    a.tab_mut().view.queue.extend([Cmd::Undo, Cmd::Word(Point::tracked(0))]);
    a.pump();
    assert!(a.tab().buf.converting() && a.tab().buf.message.contains("未變更"));
    assert_eq!(bytes(&a), b"hibc df");
    crate::window::run_posted(&mut a, |a| !a.tab().buf.converting());
    assert_eq!(a.here().enc(), Enc::Utf16Le);
}

#[test]
fn a_tracked_click_without_revision_hints_maps_across_a_conversion() {
    use fastedit_core::{convert::Eol, tree::Format};

    let mut a = App::new(HWND::default(), 96.0).unwrap();
    let source = |enc: Enc| Source::from_bytes(enc.encode("a中b").unwrap(), enc);
    let src = source(Enc::Utf8);
    a.tab_mut().reset(Document::new(Snapshot::from_source(src.clone(), Enc::Utf8)), src);
    let current = a.here().snap().clone();
    let next = Snapshot::from_source(source(Enc::Utf16Le), Enc::Utf16Le);
    let format = Format { start: 0, eol: Eol::Lf };
    let t = a.tab_mut();
    t.buf.doc.converted(&current, next, format, format, 0).unwrap();
    t.buf.follow_format(&mut t.view);
    for (cmd, at, expected) in [(Cmd::Undo, 2, 1), (Cmd::Redo, 1, 2)] {
        let click = Cmd::Click { point: Point::tracked(at), extend: false };
        a.tab_mut().view.queue.extend([cmd, click]);
        a.here().pump();
        assert!(a.tab().view.queue.is_empty());
        assert_eq!(a.tab().view.selection(), (expected, expected));
    }
}

#[test]
fn a_conversion_waits_for_each_target_page_only_once() {
    use crate::conversion::Action;
    use fastedit_core::{convert::{Eol, Target}, source::PAGE, tree::Format};

    let _one = crate::window::posted_alone();
    let text = "abc\n".repeat(3 * PAGE / 4);
    let (mut a, original) = paged(text.as_bytes());
    let converted = Source::from_bytes(Enc::Utf16Le.encode(&text).unwrap(), Enc::Utf16Le);
    let current = a.here().snap().clone();
    let next = Snapshot::from_source(converted, Enc::Utf16Le);
    let format = Format { start: 0, eol: Eol::Lf };
    let t = a.tab_mut();
    t.buf.doc.converted(&current, next, format, format, 0).unwrap();
    t.buf.follow_format(&mut t.view);
    let far = (2 * PAGE + 32) as u64;
    let x = a.here().row(0).unwrap().x(2);
    let click = |start, extend| Cmd::Click { point: Point::Row { start, x }, extend };
    original.chunk(0, Access::Block).unwrap();
    a.change_format(Action::Rewrite(Target::Newlines(Eol::CrLf)));
    assert!(a.tab().buf.converting());
    a.tab_mut().view.queue.extend([Cmd::Undo, click(0, false), click(2 * far, true)]);
    a.pump();
    assert!(!a.tab().buf.converting());
    assert_eq!(a.tab().view.queue.len(), 3);
    assert_eq!(a.here().enc(), Enc::Utf16Le);
    // Evict the first page while the second click is waiting. The
    // first point was verified; forcing a reread would stall the queue.
    original.drop_pages();
    original.chunk(far, Access::Block).unwrap();
    a.pump();
    assert!(a.tab().view.queue.is_empty());
    assert_eq!(a.tab().view.selection(), (1, far + 1));
    assert_eq!(bytes(&a), text.as_bytes());
}

#[test]
fn a_pan_or_scale_change_does_not_move_the_text_until_paint() {
    use fastedit_core::EditKind;

    let mut a = App::new(HWND::default(), 96.0).unwrap();
    let src = Source::from_bytes(vec![b'a'; 4096], Enc::Utf8);
    a.tab_mut().reset(Document::new(Snapshot::from_source(src.clone(), Enc::Utf8)), src);
    let mut row = a.here().row(0).unwrap();
    a.tab_mut().view.visible_rows(96.0, [(&mut row, 28.0)].into_iter());
    a.tab_mut().view.pan(60.0);
    let point = a.here().hit(58, 30).unwrap();
    assert_eq!(a.here().hit_byte(&point), Some(0));
    a.push(Cmd::Insert("X".into(), EditKind::Typing));
    a.dpi = 144.0;
    a.tab_mut().view.pan(60.0);
    let point = a.here().hit(58, 30).unwrap();
    a.push(Cmd::Click { point, extend: false });
    assert_eq!(a.tab().view.selection(), (1, 1));
    let mut row = a.here().row(0).unwrap();
    a.tab_mut().view.visible_rows(144.0, [(&mut row, 28.0)].into_iter());
    let point = a.here().hit(87, 45).unwrap();
    assert_eq!(a.here().hit_byte(&point), Some(row.at_x(120.0)));
    assert!(row.at_x(120.0) > 1);
}

#[test]
fn the_next_paint_restores_hits_after_many_unpainted_edits() {
    use fastedit_core::EditKind;

    let mut a = App::new(HWND::default(), 96.0).unwrap();
    let mut row = a.here().row(0).unwrap();
    a.tab_mut().view.visible_rows(96.0, [(&mut row, 28.0)].into_iter());
    for _ in 0..1024 {
        a.here().push(Cmd::Insert("a".into(), EditKind::Typing));
    }
    let p = a.here().hit(58, 30).unwrap();
    assert_eq!(a.here().hit_byte(&p), Some(1024));
    a.here().push(Cmd::Insert("b".into(), EditKind::Typing));
    assert!(a.here().hit(58, 30).is_none());
    // A later edit cannot revive discarded geometry before a new paint.
    a.here().push(Cmd::Insert("c".into(), EditKind::Typing));
    assert!(a.here().hit(58, 30).is_none());
    let mut row = a.here().row(0).unwrap();
    a.tab_mut().view.visible_rows(96.0, [(&mut row, 28.0)].into_iter());
    let p = a.here().hit(58, 30).unwrap();
    assert_eq!(a.here().hit_byte(&p), Some(0));
    a.here().push(Cmd::Undo);
    assert!(bytes(&a).is_empty());
}

#[test]
fn repeated_moves_resume_at_the_first_unfinished_step_after_a_page_miss() {
    use fastedit_core::{rows::CUT, source::PAGE};

    let (mut a, source) = paged(&vec![b'a'; 3 * PAGE]);
    let page = PAGE as u64;
    source.chunk(page, Access::Block).unwrap();
    let from = page + 6 * CUT;
    a.here().push(Cmd::Select(from, from));
    a.here().push(Cmd::Repeat(Move::Up, true, 8));
    let reached = a.tab().view.caret;
    assert!((page..from).contains(&reached));
    let remaining = 8 - (from - reached) / CUT;
    assert!(matches!(a.tab().view.queue.front(), Some(Cmd::Repeat(Move::Up, true, n)) if u64::from(*n) == remaining));
    source.chunk(0, Access::Block).unwrap();
    a.here().pump();
    assert!(a.tab().view.queue.is_empty());
    assert_eq!((a.tab().view.anchor, a.tab().view.caret), (from, from - 8 * CUT));
}

#[test]
fn a_page_miss_mid_scroll_requeues_only_the_remaining_steps() {
    use fastedit_core::{rows::CUT, source::PAGE};

    let text = vec![b'a'; 3 * PAGE];
    let (mut a, source) = paged(&text);
    let page = PAGE as u64;
    source.chunk(page, Access::Block).unwrap();
    a.tab_mut().view.top = page + 4 * CUT;
    a.here().push(Cmd::Scroll(-2));
    assert_eq!(a.tab().view.top, page + 3 * CUT);
    assert!(matches!(a.tab().view.queue.front(), Some(Cmd::Scroll(-1))));
    source.chunk(0, Access::Block).unwrap();
    a.here().pump();
    assert!(a.tab().view.queue.is_empty());
    assert_eq!(a.tab().view.top, page + 2 * CUT);

    // Going down, it is the bottom of the viewport that first needs
    // the next page. The third page has not been read yet.
    a.size = (500, 200);
    let height = a.here().visible() as u64;
    assert!((1..64).contains(&height));
    let top = 2 * page - (height + 2) * CUT;
    a.tab_mut().view.top = top;
    a.here().push(Cmd::Scroll(3));
    assert_eq!(a.tab().view.top, top + CUT);
    assert!(matches!(a.tab().view.queue.front(), Some(Cmd::Scroll(2))));
    source.chunk(2 * page, Access::Block).unwrap();
    a.here().pump();
    assert!(a.tab().view.queue.is_empty());
    assert_eq!(a.tab().view.top, top + 3 * CUT);

    let last = text.len() as u64 - height * CUT;
    a.tab_mut().view.top = last - 2 * CUT;
    a.here().push(Cmd::Scroll(30));
    assert_eq!(a.tab().view.top, last);
    assert_eq!(bytes(&a), text);
}

fn check(a: &mut App, enc: Enc, before: &[u8], ch: char, after: &[u8], tag: bool) {
    let middle = enc.encode(&ch.to_string()).unwrap();
    let original = [before, &middle, after].concat();
    let without = [before, after].concat();
    let source = Source::from_bytes(original.clone(), enc);
    a.tab_mut().reset(Document::new(Snapshot::from_source(source.clone(), enc)), source);
    let start = before.len() as u64;
    let end = start + middle.len() as u64;
    a.push(Cmd::Select(start, start));
    a.push(Cmd::Move(Move::Right, false));
    assert_eq!(a.tab().view.caret, end, "{enc:?}, U+{:x}, {start}", ch as u32);
    assert_eq!(bytes(a), original);
    // A selector can share its cluster with the preceding ideograph.
    // A tag is displayed as an independent glyph.
    if tag {
        a.push(Cmd::Move(Move::Left, false));
        assert_eq!(a.tab().view.caret, start);
        a.push(Cmd::Move(Move::Right, false));
        a.push(Cmd::Backspace);
        assert_eq!(bytes(a), without);
        a.push(Cmd::Undo);
        assert_eq!(bytes(a), original);
    }
    a.push(Cmd::Select(start, start));
    a.push(Cmd::Delete);
    assert_eq!(bytes(a), without, "{enc:?}, U+{:x}, {start}", ch as u32);
    a.push(Cmd::Undo);
    assert_eq!(bytes(a), original);
    a.push(Cmd::Redo);
    assert_eq!(bytes(a), without);
    a.push(Cmd::Undo);
    assert_eq!(bytes(a), original);
}

#[test]
fn right_and_delete_advance_past_tags_and_variation_selectors() {
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    for enc in [Enc::Utf8, Enc::Utf16Le, Enc::Utf16Be, Enc::Gb18030] {
        let before = enc.encode("A\r\n字").unwrap();
        let after = enc.encode("B\u{e007f}\0\r\n").unwrap();
        for ch in ['\u{e0001}', '\u{e0020}', '\u{e0061}', '\u{e007f}', '\u{e0100}', '\u{e01ef}'] {
            check(&mut a, enc, &before, ch, &after, ch < '\u{e0100}');
        }
    }
}

#[test]
fn editing_a_tag_at_a_layout_or_row_cut_preserves_even_malformed_neighbors() {
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    for len in [255, 256, 511, 512, 2045, 2046, 2047, 2048] {
        let mut before = vec![b'a'; len];
        before[0] = 0xff;
        check(&mut a, Enc::Utf8, &before, '\u{e0021}', b"\x80Z\r\n", true);
    }
}

#[test]
fn even_a_rejected_prechecked_cut_leaves_queued_positions_unchanged() {
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    a.push(Cmd::Insert("abc".into(), fastedit_core::EditKind::Single));
    let mut p = a.here();
    let revision = p.buf.doc.revision();
    p.view.queue.push_back(Cmd::Click { point: Point::tracked(2), extend: false });
    assert_eq!(p.apply_edit(1, 4, b"", fastedit_core::EditKind::Single), Some(false));
    assert_eq!(p.buf.doc.revision(), revision);
    assert_eq!(p.view.selection(), (3, 3));
    let point = p.view.queue.front_mut().unwrap().point().unwrap();
    assert_eq!(point.offset(revision + 1), Some(2));
    assert!(matches!(point, Point::Tracked { known, .. } if known.is_empty()));
}
