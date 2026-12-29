use super::*;
use crate::edit::Cmd;
use crate::session::tests::Area;
use crate::window::{posted_alone, run_posted};
use fastedit_core::{Access, EditKind, Source};
use windows::Win32::Foundation::HWND;

fn document(enc: Enc, data: Vec<u8>) -> App {
    let src = Source::from_bytes(data, enc);
    let s = Snapshot::from_source(src.clone(), enc);
    let format = indexed_format(&s, Eol::CrLf).unwrap();
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    let t = a.tab_mut();
    t.reset(Document::new(s), src);
    t.buf.start = format.start;
    t.buf.crlf = format.eol == Eol::CrLf;
    t.view.caret = format.start;
    t.view.anchor = format.start;
    a
}

fn bytes(a: &App) -> Vec<u8> {
    let s = a.tab().buf.doc.snapshot();
    s.read(0, s.len(), Access::Block).unwrap()
}

#[track_caller]
fn finish(a: &mut App) {
    run_posted(a, |a| a.tab().buf.changing.is_none());
}

fn change(a: &mut App, target: Target) {
    a.change_format(Action::Rewrite(target));
    assert!(a.tab().buf.changing.is_some());
    finish(a);
    assert!(a.modals.is_empty(), "unexpected question");
}

const UTF16: Target = Target::Encoding { enc: Enc::Utf16Be, bom: true };

#[test]
fn queued_clicks_cross_encoding_and_line_ending_history_by_text_position() {
    use crate::view::Point;
    let _one = posted_alone();
    let original = "a中\r\nxyz😀b".as_bytes();
    let mut a = document(Enc::Utf8, original.to_vec());
    change(&mut a, UTF16);
    change(&mut a, Target::Newlines(Eol::Lf));
    let converted = bytes(&a);
    for word in [false, true] {
        for (undo, start, offset, target) in [(true, 8, 18, 13), (false, 6, 13, 18)] {
            let x = a.here().row(start).unwrap().x(offset);
            let step = || if undo { Cmd::Undo } else { Cmd::Redo };
            let point = Point::Row { start, x };
            let click = if word { Cmd::Word(point) } else { Cmd::Click { point, extend: false } };
            a.tab_mut().view.queue.extend([step(), step(), click]);
            a.here().pump();
            assert!(a.tab().view.queue.is_empty());
            let end = if word { target + a.here().enc().unit() as u64 } else { target };
            assert_eq!(a.tab().view.selection(), (target, end));
            assert_eq!(bytes(&a), if undo { original } else { &converted });
        }
    }
}

#[test]
fn uncertain_clicks_never_apply_later_edits_or_destroy_redo() {
    use crate::view::Point;
    let _one = posted_alone();
    let original = vec![b'a'; 20_000];
    for undo in [true, false] {
        let mut a = document(Enc::Utf8, original.clone());
        let tab = a.id();
        change(&mut a, UTF16);
        let converted = bytes(&a);
        if !undo {
            a.push(Cmd::Undo);
        }
        let step = || if undo { Cmd::Undo } else { Cmd::Redo };
        let point = || Point::Row { start: 10_240, x: 0.0 };
        a.tab_mut().view.queue.extend([step(), Cmd::Click { point: point(), extend: false }]);
        if !undo {
            a.tab_mut().view.queue.push_back(Cmd::Backspace);
        }
        a.pump();
        assert_eq!(a.tabs.len(), 1);
        assert!(a.tab().view.queue.is_empty());
        assert_eq!(&bytes(&a), if undo { &converted } else { &original });
        assert!(a.tab().buf.doc.history_target(undo).is_some());
        a.tab_mut().view.queue.extend([
            step(), Cmd::Word(point()), Cmd::Insert("字\r\n".into(), EditKind::Single),
            Cmd::SelectAll, Cmd::Delete, Cmd::Insert("abc".into(), EditKind::Typing),
        ]);
        if undo {
            a.pump();
        } else {
            a.push(Cmd::Backspace);
        }
        assert_ne!(a.id(), tab);
        assert_eq!(bytes(&a), "字\r\nabc".as_bytes());
        assert!(a.tab().buf.doc.dirty());
        a.activate(tab);
        assert!(a.tab().view.queue.is_empty());
        assert_eq!(&bytes(&a), if undo { &converted } else { &original });
        assert!(a.tab().buf.message.contains("未變更"));
        assert!(a.tab().buf.doc.history_target(undo).is_some());
        a.push(step());
        assert_eq!(&bytes(&a), if undo { &original } else { &converted });
    }
}

#[test]
fn drag_coalescing_stops_at_each_new_anchor_before_a_conversion_undo() {
    use crate::view::Point;
    let _one = posted_alone();
    let original = b"abcdefgh";
    let mut a = document(Enc::Utf8, original.to_vec());
    change(&mut a, UTF16);
    let row = a.here().row(0).unwrap();
    let click = |i, extend| Cmd::Click { point: Point::Row { start: 0, x: row.x(2 + i * 2) }, extend };
    a.tab_mut().view.queue.push_back(Cmd::Undo);
    for anchor in [0, 2] {
        a.tab_mut().view.queue.extend([click(anchor, false), click(1, true)]);
        for i in 0..512u64 {
            a.push(click(i % 8, true));
        }
    }
    assert_eq!(a.tab().view.queue.len(), 5);
    a.pump();
    assert!(a.tab().view.queue.is_empty());
    assert_eq!(a.tab().view.selection(), (2, 7));
    assert_eq!(bytes(&a), original);
}

#[test]
fn a_queued_point_cannot_move_across_an_arbitrary_batch() {
    use crate::view::Point;
    use fastedit_core::batch::Change;
    let mut a = document(Enc::Utf8, b"abc def".to_vec());
    let edits = [Change { start: 0, end: 1, text: "hi" }, Change { start: 5, end: 6, text: "" }];
    assert!(a.tab_mut().buf.doc.edit_many(&edits, 0).unwrap());
    for undo in [true, false] {
        let step = || if undo { Cmd::Undo } else { Cmd::Redo };
        let before = bytes(&a);
        let target = a.tab().buf.doc.history_target(undo).unwrap().0;
        a.tab_mut().view.queue.extend([step(), Cmd::Word(Point::Row { start: 0, x: 0.0 }), Cmd::Delete]);
        a.pump();
        assert_eq!(a.tabs.len(), 1);
        assert!(a.tab().view.queue.is_empty());
        assert!(a.tab().buf.message.contains("未變更"));
        assert_eq!(bytes(&a), before);
        assert_eq!(a.tab().buf.doc.history_target(undo).unwrap().0, target);
        a.push(step());
        assert_eq!(a.tab().buf.doc.revision(), target);
        assert_eq!(bytes(&a), if undo { b"abc def" } else { b"hibc df" });
    }
}

#[test]
fn history_without_a_splice_retires_the_last_painted_positions() {
    use fastedit_core::batch::Change;
    let _one = posted_alone();
    let text = b"abc\r\ndef";
    for change_to in [Some(UTF16), Some(Target::Newlines(Eol::Lf)), None] {
        let mut a = document(Enc::Utf8, text.to_vec());
        if let Some(target) = change_to {
            change(&mut a, target);
        } else {
            let edits = [Change { start: 0, end: 1, text: "hi" }, Change { start: 6, end: 7, text: "" }];
            assert!(a.tab_mut().buf.doc.edit_many(&edits, 0).unwrap());
        }
        let mut row = a.here().row(0).unwrap();
        a.tab_mut().view.visible_rows(96.0, [(&mut row, 28.0)].into_iter());
        a.push(Cmd::Insert("x".into(), EditKind::Single));
        a.push(Cmd::Undo);
        assert!(a.here().hit(58, 30).is_some());
        a.push(Cmd::Undo);
        assert!(a.here().hit(58, 30).is_none());
        assert_eq!(bytes(&a), text);
    }
}

#[test]
fn conversion_maps_selection_and_undo_redo_restore_encoding_bom_and_inserted_breaks() {
    let _one = posted_alone();
    let original = "a中\r\nb".as_bytes();
    let mut a = document(Enc::Utf8, original.to_vec());
    a.push(Cmd::Select(1, 4));
    let base = a.tab().buf.source.id();
    change(&mut a, UTF16);
    let converted = a.tab().buf.source.id();
    assert_ne!(base, converted);
    assert_eq!(a.tab().buf.start, 2);
    assert_eq!(a.tab().view.selection(), (4, 6));
    assert_eq!(bytes(&a), Enc::Utf16Be.encode("\u{feff}a中\r\nb").unwrap());
    change(&mut a, Target::Newlines(Eol::Cr));
    assert!(a.tab().buf.doc.snapshot().cr_only());
    assert_eq!(a.tab().buf.doc.snapshot().newlines(), Some(1));
    a.push(Cmd::Insert("\r\nx".into(), EditKind::Typing));
    assert_eq!(bytes(&a), Enc::Utf16Be.encode("\u{feff}a\rx\rb").unwrap());
    a.push(Cmd::Undo);
    assert_eq!(bytes(&a), Enc::Utf16Be.encode("\u{feff}a中\rb").unwrap());
    a.push(Cmd::Undo);
    assert_eq!(a.tab().buf.source.id(), converted);
    assert!(a.tab().buf.crlf && !a.tab().buf.doc.snapshot().cr_only());
    a.push(Cmd::Undo);
    assert_eq!(a.tab().buf.source.id(), base);
    assert!(!a.tab().buf.doc.dirty());
    assert_eq!((a.tab().buf.start, a.tab().view.caret), (0, 4));
    assert_eq!(bytes(&a), original);
    a.push(Cmd::Redo);
    assert_eq!(a.tab().buf.doc.snapshot().enc, Enc::Utf16Be);
    assert_eq!((a.tab().buf.start, a.tab().view.caret), (2, 6));
    assert_eq!(a.tab().buf.source.id(), converted);
    a.push(Cmd::Redo);
    assert!(a.tab().buf.doc.snapshot().cr_only());
}

#[test]
fn rejecting_a_conversion_reports_offsets_and_preserves_the_redo_chain() {
    let _one = posted_alone();
    let mut data = "a😀".as_bytes().to_vec();
    data.push(0xff);
    let mut a = document(Enc::Utf8, data.clone());
    a.push(Cmd::Insert("old".into(), EditKind::Single));
    a.push(Cmd::Undo);
    a.change_format(Action::Rewrite(Target::Encoding { enc: Enc::Big5, bom: false }));
    finish(&mut a);
    let Ask::Error(text) = a.modals.pop_front().unwrap().ask else { panic!() };
    assert!(text.contains("位元組 1") && text.contains("位元組 5") && text.contains("U+1F600"));
    assert_eq!(bytes(&a), data);
    assert!(!a.tab().buf.doc.dirty());
    a.push(Cmd::Redo);
    assert_eq!(bytes(&a), [b"old".as_slice(), data.as_slice()].concat());
}

#[test]
fn big5_extensions_require_confirmation_for_the_same_input_only() {
    let _one = posted_alone();
    for answer in [None, Some(false), Some(true)] {
        let mut a = document(Enc::Big5, vec![0xa3, 0xe1]);
        let id = a.id();
        a.change_format(Action::Rewrite(UTF16));
        run_posted(&mut a, |a| !a.modals.is_empty());
        assert_eq!(bytes(&a), [0xa3, 0xe1]);
        let Ask::Conversion(warning) = a.modals.pop_front().unwrap().ask else { panic!() };
        assert!(warning.message().contains("A3E1"));
        if answer.is_none() {
            a.push(Cmd::Insert("x".into(), EditKind::Typing));
        }
        a.confirm_conversion(id, *warning, answer.unwrap_or(true));
        finish(&mut a);
        let expected = match answer {
            None => vec![b'x', 0xa3, 0xe1],
            Some(false) => vec![0xa3, 0xe1],
            Some(true) => Enc::Utf16Be.encode("\u{feff}€").unwrap(),
        };
        assert_eq!(bytes(&a), expected);
    }
}

#[test]
fn cancellation_composition_selection_and_stale_results_never_clobber_a_newer_revision() {
    let _one = posted_alone();
    let mut a = document(Enc::Utf8, b"abc".to_vec());
    a.change_format(Action::Rewrite(UTF16));
    assert!(a.tab_mut().buf.cancel_change());
    a.change_format(Action::Rewrite(UTF16));
    a.push(Cmd::Insert("!".into(), EditKind::Typing));
    a.change_format(Action::Rewrite(UTF16));
    a.push(Cmd::Select(1, 3));
    finish(&mut a);
    assert_eq!(bytes(&a), b"!abc");
    assert_eq!(a.tab().view.selection(), (1, 3));
    a.change_format(Action::Rewrite(UTF16));
    a.tab_mut().view.comp = Some((vec![0x4e2d], 1));
    finish(&mut a);
    assert!(a.tab().view.comp.is_some());
    assert_eq!(bytes(&a), b"!abc");
    assert!(a.modals.is_empty());
}

#[test]
fn reread_never_replaces_dirty_bytes_and_can_reindex_utf16_without_resaving() {
    let _one = posted_alone();
    let data = Enc::Utf16Le.encode("\u{feff}ab\r\nc").unwrap();
    let mut a = document(Enc::Utf8, data.clone());
    a.change_format(Action::Read(Enc::Utf16Le));
    finish(&mut a);
    assert_eq!(bytes(&a), data);
    assert_eq!(a.tab().buf.start, 2);
    assert_eq!(a.tab().view.caret, 2);
    assert!(a.tab().buf.crlf);
    assert!(!a.tab().buf.doc.dirty());
    assert_eq!(a.tab().buf.doc.snapshot().line_start(1, Access::Block), Some(10));
    a.push(Cmd::Insert("字".into(), EditKind::Single));
    let edited = bytes(&a);
    a.change_format(Action::Read(Enc::Big5));
    assert!(a.tab().buf.changing.is_none());
    assert_eq!(bytes(&a), edited);
    a.push(Cmd::Undo);
    a.change_format(Action::Read(Enc::Big5));
    assert!(a.tab().buf.changing.is_none());
    a.push(Cmd::Redo);
    assert_eq!(bytes(&a), edited);
}

#[test]
fn no_op_and_background_thread_failure_do_not_mark_the_document_dirty() {
    let _one = posted_alone();
    let mut a = document(Enc::Utf8, b"abc\n".to_vec());
    change(&mut a, Target::Newlines(Eol::Lf));
    assert!(!a.tab().buf.doc.has_history());
    background::FAIL.set(true);
    a.change_format(Action::Rewrite(UTF16));
    background::FAIL.set(false);
    assert!(a.tab().buf.changing.is_none());
    assert!(matches!(a.modals.pop_front().unwrap().ask, Ask::Error(_)));
    assert!(!a.tab().buf.doc.dirty());
    assert_eq!(bytes(&a), b"abc\n");
}

#[test]
fn typing_and_cutting_cannot_silently_change_the_surrounding_bytes() {
    let _one = posted_alone();
    let mut a = document(Enc::Big5, b"\xa4 x".to_vec());
    a.push(Cmd::Select(1, 2));
    a.push(Cmd::Insert("@".into(), EditKind::Typing));
    assert_eq!(bytes(&a), b"\xa4 x");
    assert!(!a.tab().buf.doc.dirty() && a.tab().buf.message.contains("保留原文"));
    a.push(Cmd::Delete);
    assert_eq!(bytes(&a), b"\xa4 x");
    a.push(Cmd::Select(0, 1));
    a.push(Cmd::Copy { cut: true });
    assert_eq!(bytes(&a), b"\xa4 x");
    assert!(a.tab().buf.message.contains("沒有剪下"));
    let mut a = document(Enc::Utf8, b"abc\0def".to_vec());
    a.push(Cmd::SelectAll);
    a.push(Cmd::Copy { cut: true });
    assert_eq!(bytes(&a), b"abc\0def");
    assert!(a.tab().buf.message.contains("NUL"));
}

#[test]
fn converting_a_paged_original_first_creates_an_independent_undo_source() {
    let _one = posted_alone();
    let d = Area::new();
    let path = d.0.join("input.txt");
    std::fs::write(&path, b"before\n").unwrap();
    let mut a = document(Enc::Utf8, b"before\n".to_vec());
    let b = &mut a.tab_mut().buf;
    let stamp = Stamp::of_path(&path).unwrap();
    b.path = Some(path.clone());
    b.stamp = Some(stamp);
    b.state = State::ReadOnly;
    let base = b.source.id();
    change(&mut a, UTF16);
    assert_eq!(std::fs::read(&path).unwrap(), b"before\n");
    std::fs::write(&path, b"outside changed").unwrap();
    a.push(Cmd::Undo);
    assert_eq!(bytes(&a), b"before\n");
    assert_ne!(a.tab().buf.source.id(), base);
    assert!(!a.tab().buf.source.in_memory());
    assert_eq!(std::fs::read(&path).unwrap(), b"outside changed");
    a.push(Cmd::Redo);
    a.save(a.id(), None, false);
    run_posted(&mut a, |a| !a.tab().buf.saving);
    assert!(matches!(a.modals.pop_front().unwrap().ask, Ask::SaveChanged(_)));
    assert_eq!(std::fs::read(&path).unwrap(), b"outside changed");
}

#[test]
fn the_read_only_commands_skip_the_file_being_copied_converted_or_confirmed() {
    let _one = posted_alone();
    for paged in [false, true] {
        let d = Area::new();
        let path = d.0.join("extension.txt");
        let data = [0xa3, 0xe1];
        std::fs::write(&path, data).unwrap();
        let mut a = document(Enc::Big5, data.to_vec());
        let original = a.id();
        let other = a.add_tab();
        let b = &mut a.tab_mut().buf;
        b.path = Some(path.clone());
        b.stamp = Some(Stamp::of_path(&path).unwrap());
        if paged {
            b.state = State::ReadOnly;
        }
        assert!(a.can_manage_file());
        let blocked = |a: &mut App| {
            assert_eq!(a.id(), original);
            assert!(a.tab().buf.changing.is_some());
            a.set_read_only(false, true);
            assert!(!a.tab().buf.read_only);
            a.set_read_only(true, true);
            assert!(!a.tab().buf.read_only && a.tabs[a.at(other).unwrap()].buf.read_only);
            a.set_read_only(true, false);
            assert!(!a.can_manage_file());
            a.change_file(None);
            let b = &a.tab().buf;
            assert!(!b.locked && !b.saving && !b.changing_attribute());
            assert!(!b.doc.dirty() && b.changing.is_some());
            assert_eq!(bytes(a), data);
        };
        a.change_format(Action::Rewrite(UTF16));
        assert_eq!(a.tab().buf.state, if paged { State::Copying } else { State::Ready });
        blocked(&mut a);
        run_posted(&mut a, |a| !a.modals.is_empty());
        let Ask::Conversion(warning) = a.modals.pop_front().unwrap().ask else { panic!() };
        assert!(a.check_warning(original, &warning));
        blocked(&mut a);
        a.confirm_conversion(original, *warning, true);
        blocked(&mut a);
        finish(&mut a);
        assert_eq!(bytes(&a), Enc::Utf16Be.encode("\u{feff}€").unwrap());
        assert!(a.tab().buf.doc.dirty() && !a.tab().buf.read_only);
        a.set_read_only(false, true);
        assert!(a.tab().buf.read_only);
        assert_eq!(std::fs::read(&path).unwrap(), data);
        assert!(!std::fs::metadata(&path).unwrap().permissions().readonly());
    }
}

#[test]
fn a_paged_reread_rechecks_the_original_after_waiting_for_the_drive() {
    use std::io::Write;
    use std::sync::mpsc;
    use std::time::Duration;

    let _one = posted_alone();
    for local_only in [false, true] {
        let d = Area::new();
        let path = d.0.join("growing.txt");
        let data = b"first\n";
        std::fs::write(&path, data).unwrap();
        let o = files::open_scoped(&path, Arc::new(|| {}), local_only).unwrap();
        assert!(o.source.build_index(o.enc, 1, &Default::default(), &|_| {}));
        let mut a = document(o.enc, vec![]);
        let t = a.tab_mut();
        t.reset(Document::new(Snapshot::from_source(o.source.clone(), o.enc)), o.source);
        t.buf.path = Some(path.clone());
        t.buf.local_only = local_only;
        t.buf.stamp = Some(o.stamp);
        t.buf.state = State::ReadOnly;
        let before = t.buf.doc.snapshot().clone();

        // Occupy the same scan slot until the file has changed. Dropping
        // the sender on a failed assertion releases the worker as well.
        let (entered, started) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        background::scan_job(&path, a.id(), false, move || {
            let _ = entered.send(());
            let _ = wait.recv();
        }).unwrap();
        started.recv_timeout(Duration::from_secs(10)).unwrap();
        a.change_format(Action::Read(Enc::Windows1252));
        assert!(a.tab().buf.changing.is_some());
        std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(b"next").unwrap();
        release.send(()).unwrap();
        finish(&mut a);

        let Ask::Error(message) = a.modals.pop_front().unwrap().ask else { panic!() };
        assert!(message.contains("原檔已有變更"));
        let b = &a.tab().buf;
        assert_eq!(b.state, State::ReadOnly);
        assert!(b.doc.snapshot().same_as(&before));
        assert!(!b.doc.dirty() && !b.doc.has_history());
        assert_eq!(bytes(&a), data);
        assert_eq!(std::fs::read(&path).unwrap(), b"first\nnext");
    }
}
