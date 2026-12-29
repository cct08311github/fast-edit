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

fn pending_conversion(a: &mut App) -> Request {
    let t = a.tab_mut();
    let pending = Pending { action: Action::Rewrite(UTF16), cancel: Default::default() };
    let request = Request::new(t, &pending);
    t.buf.changing = Some(pending);
    request
}

#[test]
fn disk_output_checks_encryption_and_honours_an_existing_requirement() {
    let mut a = document(Enc::Utf8, b"abc".to_vec());
    let mut request = pending_conversion(&mut a);
    assert!(!request.output_encrypted(SMALL_FILE, |_| panic!("memory only")).unwrap());
    let err = request.output_encrypted(SMALL_FILE + 1, |_| Err(io::ErrorKind::PermissionDenied.into()));
    assert_eq!(err.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    assert!(!request.output_encrypted(SMALL_FILE + 1, |_| Ok(false)).unwrap());
    a.tab().buf.protection.require();
    assert!(request.output_encrypted(SMALL_FILE + 1, |_| Ok(false)).unwrap());
    assert!(!request.observed);
}

#[test]
fn source_encryption_is_not_lost_when_writing_or_applying_a_conversion_fails() {
    let _one = posted_alone();
    for case in ["no space", "invalid result", "cancelled", "success"] {
        let mut a = document(Enc::Utf8, b"abc".to_vec());
        let stamp = Stamp { len: 3, modified: 7, id: (1, 2), identity: None, encrypted: false };
        let b = &mut a.tab_mut().buf;
        b.path = Some("synthetic.txt".into());
        b.stamp = Some(stamp);
        let source = b.source.id();
        let input = b.doc.snapshot().clone();
        let mut request = pending_conversion(&mut a);
        assert!(request.output_encrypted(SMALL_FILE + 1, |r| {
            assert_eq!(r.stamp, Some(stamp));
            Ok(true)
        }).unwrap());
        assert!(a.tab().buf.protection.required());
        assert_eq!(a.tab().buf.stamp, Some(stamp));
        let result = match case {
            "no space" => Err(io::ErrorKind::StorageFull.into()),
            "cancelled" => {
                assert!(a.tab_mut().buf.cancel_change());
                Err(io::ErrorKind::Interrupted.into())
            }
            _ => {
                let enc = Enc::Utf16Be;
                let s = Snapshot::from_source(Source::from_bytes(enc.encode("\u{feff}abc").unwrap(), enc), enc);
                let start = if case == "success" { 2 } else { 1 };
                Ok(Output::Ready(s, Format { start, eol: Eol::CrLf }, [0, 2, 2]))
            }
        };
        a.changed_format(0, request, input, result);
        let b = &a.tab().buf;
        assert_eq!(b.stamp, Some(Stamp { encrypted: true, ..stamp }));
        assert!(b.confirm_original && b.changing.is_none());
        assert_eq!(b.doc.has_history(), case == "success");
        assert_eq!(b.doc.dirty(), case == "success");
        if case == "success" {
            assert_eq!(b.doc.snapshot().enc, Enc::Utf16Be);
            assert_ne!(b.source.id(), source);
        } else {
            assert_eq!(bytes(&a), b"abc");
            assert_eq!(b.source.id(), source);
        }
        assert_eq!(a.modals.is_empty(), matches!(case, "success" | "cancelled"));
    }
}

#[test]
fn a_late_observation_cannot_mark_a_replacement_document_or_cancel_its_work() {
    let _one = posted_alone();
    let mut a = document(Enc::Utf8, b"abc".to_vec());
    let stamp = Stamp { len: 3, modified: 7, id: (1, 2), identity: None, encrypted: false };
    a.tab_mut().buf.path = Some("synthetic.txt".into());
    a.tab_mut().buf.stamp = Some(stamp);
    let input = a.tab().buf.doc.snapshot().clone();
    let mut old = pending_conversion(&mut a);
    let source = Source::from_bytes(b"xyz".to_vec(), Enc::Utf8);
    a.tab_mut().reset(Document::new(Snapshot::from_source(source.clone(), Enc::Utf8)), source);
    a.tab_mut().buf.path = Some("synthetic.txt".into());
    a.tab_mut().buf.stamp = Some(stamp);
    let next = pending_conversion(&mut a);
    assert!(old.output_encrypted(SMALL_FILE + 1, |_| Ok(true)).unwrap());
    a.changed_format(0, old, input, Err(io::ErrorKind::Interrupted.into()));
    assert!(a.current_change(0, &next));
    let b = &a.tab().buf;
    assert!(!b.protection.required() && !b.confirm_original);
    assert_eq!(b.stamp, Some(stamp));
    assert_eq!(bytes(&a), b"xyz");
    assert!(a.modals.is_empty());
}

#[test]
fn scrolling_during_a_rewrite_or_reread_uses_the_mapped_caret_row() {
    let _one = posted_alone();
    for (action, enc, expected) in [
        (Action::Rewrite(UTF16), Enc::Utf16Be, [6, 10, 8]),
        (Action::Read(Enc::Big5), Enc::Big5, [2, 4, 3]),
    ] {
        let mut a = document(Enc::Utf8, b"a\nxy\nz".to_vec());
        a.push(Cmd::Select(3, 4));
        a.change_format(action);
        a.push(Cmd::ScrollTo(1.0));
        assert_eq!(position(a.tab()), [5, 4, 3]);
        assert!(!a.tab().view.reveal);
        finish(&mut a);
        assert!(a.modals.is_empty());
        let t = a.tab();
        let s = t.buf.doc.snapshot();
        assert_eq!(s.enc, enc);
        assert_eq!(position(t), expected);
        assert_eq!(s.row_start(t.view.caret, Access::Block), Some(t.view.top));
        assert!(t.view.reveal);
    }
}

#[test]
fn a_cold_mapped_caret_retries_from_a_valid_row_only_after_a_scroll() {
    let area = Area::new();
    let path = area.0.join("rows.txt");
    let data = b"a\nxy\nz";
    std::fs::write(&path, data).unwrap();
    let src = Source::from_pinned(&path, std::fs::File::open(&path).unwrap(), data.len() as u64, Arc::new(|| {}));
    let s = Snapshot::from_source(src.clone(), Enc::Utf8);
    let mut a = document(Enc::Utf8, data.to_vec());
    let v = &mut a.tab_mut().view;
    v.top = 2;
    v.reveal = false;
    place(v, &s, 2, [5, 4, 3]);
    assert_eq!((v.top, v.reveal), (5, false));
    place(v, &s, 2, [5, 4, 3]);
    assert_eq!((v.top, v.reveal, v.caret, v.anchor), (0, true, 4, 3));
    src.chunk(0, Access::Block).unwrap();
    place(v, &s, 2, [5, 4, 3]);
    assert_eq!(v.top, 2);
}

#[test]
fn scrolling_before_big5_confirmation_keeps_the_original_two_pass_check() {
    let _one = posted_alone();
    let mut a = document(Enc::Big5, vec![0xa3, 0xe1, b'\n', b'a', b'\n', b'z']);
    let id = a.id();
    a.push(Cmd::Select(3, 4));
    a.change_format(Action::Rewrite(UTF16));
    run_posted(&mut a, |a| !a.modals.is_empty());
    let Ask::Conversion(warning) = a.modals.pop_front().unwrap().ask else { panic!() };
    a.push(Cmd::ScrollTo(1.0));
    assert_eq!(position(a.tab()), [5, 4, 3]);
    assert!(a.check_warning(id, &warning));
    a.confirm_conversion(id, *warning, true);
    finish(&mut a);
    assert!(a.modals.is_empty());
    assert_eq!(bytes(&a), Enc::Utf16Be.encode("\u{feff}€\na\nz").unwrap());
    assert_eq!(position(a.tab()), [6, 8, 6]);
}

#[test]
fn format_only_changes_are_undoable_even_for_ascii_without_newlines() {
    let _one = posted_alone();
    let mut a = document(Enc::Utf8, b"abc".to_vec());
    a.push(Cmd::Select(3, 3));
    change(&mut a, Target::Newlines(Eol::Cr));
    assert_eq!(a.tab().buf.format().eol, Eol::Cr);
    a.push(Cmd::Insert("\r\n".into(), EditKind::Typing));
    assert_eq!(bytes(&a), b"abc\r");
    a.push(Cmd::Undo);
    assert_eq!(bytes(&a), b"abc");
    assert_eq!(a.tab().buf.format().eol, Eol::Cr);
    a.push(Cmd::Undo);
    assert_eq!(a.tab().buf.format().eol, Eol::CrLf);
    a.push(Cmd::Redo);
    assert_eq!(a.tab().buf.format().eol, Eol::Cr);
    a.push(Cmd::Redo);
    assert_eq!(bytes(&a), b"abc\r");

    let mut a = document(Enc::Utf8, b"abc".to_vec());
    change(&mut a, Target::Encoding { enc: Enc::Big5, bom: false });
    assert_eq!(bytes(&a), b"abc");
    assert_eq!(a.tab().buf.doc.snapshot().enc, Enc::Big5);
    assert!(a.tab().buf.doc.dirty());
    a.push(Cmd::Undo);
    assert_eq!(a.tab().buf.doc.snapshot().enc, Enc::Utf8);
    assert!(!a.tab().buf.doc.dirty());
    a.push(Cmd::Redo);
    assert_eq!(a.tab().buf.doc.snapshot().enc, Enc::Big5);
}

#[test]
fn a_copy_that_cannot_start_and_a_cancelled_rewrite_allow_a_later_conversion() {
    let _one = posted_alone();
    let d = Area::new();
    let path = d.0.join("paged.txt");
    std::fs::write(&path, b"x\n").unwrap();
    let mut a = document(Enc::Utf8, b"x\n".to_vec());
    let b = &mut a.tab_mut().buf;
    b.state = State::ReadOnly;
    b.stamp = Some(Stamp::of_path(&path).unwrap());
    b.path = Some(path.clone());
    crate::resources::starved(|| a.change_format(Action::Rewrite(UTF16)));
    assert!(matches!(a.modals.pop_front().unwrap().ask, Ask::Error(_)));
    assert!(a.tab().buf.changing.is_none() && a.can_change_format());
    assert_eq!(a.tab().buf.state, State::ReadOnly);
    a.change_format(Action::Rewrite(UTF16));
    assert_eq!(a.tab().buf.state, State::Copying);
    assert!(a.tab_mut().buf.cancel_change());
    a.change_format(Action::Rewrite(UTF16));
    assert!(a.tab().buf.changing.is_none());
    run_posted(&mut a, |a| a.tab().buf.state != State::Copying);
    assert_eq!(a.tab().buf.state, State::Ready);
    assert!(a.tab().buf.changing.is_none() && !a.tab().buf.doc.dirty());
    assert_eq!(bytes(&a), b"x\n");
    change(&mut a, Target::Newlines(Eol::Cr));
    assert_eq!(bytes(&a), b"x\r");
    assert_eq!(std::fs::read(path).unwrap(), b"x\n");
}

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
    crate::resources::starved(|| a.change_format(Action::Rewrite(UTF16)));
    assert!(a.tab().buf.changing.is_none());
    assert!(!a.tab().buf.message.contains("正在"));
    assert!(matches!(a.modals.pop_front().unwrap().ask, Ask::Error(_)));
    assert!(!a.tab().buf.doc.dirty());
    assert_eq!(bytes(&a), b"abc\n");
}

#[test]
fn failing_to_launch_the_confirmed_pass_stops_the_progress_message_and_allows_retry() {
    let _one = posted_alone();
    let mut a = document(Enc::Big5, vec![0xa3, 0xe1]);
    let id = a.id();
    a.change_format(Action::Rewrite(UTF16));
    run_posted(&mut a, |a| !a.modals.is_empty());
    let Ask::Conversion(warning) = a.modals.pop_front().unwrap().ask else { panic!() };
    crate::resources::starved(|| a.confirm_conversion(id, *warning, true));
    assert!(matches!(a.modals.pop_front().unwrap().ask, Ask::Error(_)));
    assert!(!a.tab().buf.message.contains("正在") && a.can_change_format());
    assert!(!a.tab().buf.doc.dirty() && !a.tab().buf.doc.has_history());
    assert_eq!(bytes(&a), [0xa3, 0xe1]);
    a.change_format(Action::Rewrite(UTF16));
    run_posted(&mut a, |a| !a.modals.is_empty());
    let Ask::Conversion(warning) = a.modals.pop_front().unwrap().ask else { panic!() };
    a.confirm_conversion(id, *warning, true);
    finish(&mut a);
    assert!(a.tab().buf.doc.dirty());
}

#[test]
fn late_read_only_refuses_a_rewrite_but_allows_reading_again() {
    let _one = posted_alone();
    for locked in [true, false] {
        let mut a = document(Enc::Utf8, b"abc".to_vec());
        a.change_format(Action::Rewrite(UTF16));
        let b = &mut a.tab_mut().buf;
        assert!(b.changing.is_some());
        b.locked = locked;
        b.read_only = !locked;
        finish(&mut a);
        assert_eq!(bytes(&a), b"abc");
        assert!(!a.tab().buf.doc.dirty() && a.tab().buf.message.contains("未套用"));
        a.change_format(Action::Rewrite(UTF16));
        assert!(a.tab().buf.changing.is_none() && a.tab().buf.message.contains("唯讀"));
        let source = a.tab().buf.source.id();
        a.change_format(Action::Read(Enc::Utf8));
        finish(&mut a);
        assert_eq!(a.tab().buf.source.id(), source);
        assert_eq!(bytes(&a), b"abc");
        assert!(a.tab().buf.message.contains("重新解讀"));
        assert_eq!((a.tab().buf.locked, a.tab().buf.read_only), (locked, !locked));
    }
}

#[test]
fn closing_during_copy_scan_or_confirmation_cannot_apply_a_late_conversion() {
    let _one = posted_alone();
    for stage in ["copy", "scan", "confirm"] {
        let mut a = document(Enc::Big5, vec![0xa3, 0xe1]);
        let id = a.id();
        if stage == "copy" {
            a.tab_mut().buf.state = State::ReadOnly;
        }
        a.change_format(Action::Rewrite(UTF16));
        let cancel = a.tab().buf.changing.as_ref().unwrap().cancel.clone();
        let warning = if stage == "confirm" {
            run_posted(&mut a, |a| !a.modals.is_empty());
            let Ask::Conversion(warning) = a.modals.pop_front().unwrap().ask else { panic!() };
            Some(warning)
        } else {
            None
        };
        a.close_tab(id);
        assert!(a.at(id).is_none(), "{stage}");
        assert!(cancel.load(Ordering::Relaxed));
        if let Some(warning) = warning {
            a.confirm_conversion(id, *warning, true);
        }
        assert!(a.modals.is_empty() && a.tab().buf.is_blank() && !a.unsaved());
    }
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
    run_posted(&mut a, |a| !a.tab().buf.writing());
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
            assert!(!b.locked && !b.writing() && !b.changing_attribute());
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
