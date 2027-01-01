//! Only synthetic content and sequence numbers. Never touch the user's clipboard.
use super::{clipboard_text, Cmd};
use crate::app::App;
use crate::session::tests::Area;
use crate::window::{posted_alone, run_posted, write_if_current, ClipboardWrite};
use fastedit_core::{Access, Document, EditKind, Enc, Snapshot, Source};
use std::cell::{Cell, RefCell};
use std::sync::Arc;
use windows::Win32::Foundation::HWND;

const LARGE: usize = 1 << 20;

thread_local! {
    static CONTENTS: RefCell<Vec<u16>> = const { RefCell::new(Vec::new()) };
    static SEQUENCE: Cell<u32> = const { Cell::new(1) };
    static BUSY: Cell<bool> = const { Cell::new(false) };
    pub(super) static FINISHED: Cell<usize> = const { Cell::new(0) };
}

pub(super) fn clipboard_sequence() -> u32 {
    SEQUENCE.get()
}

pub(super) fn set_clipboard_if(_: HWND, text: &[u16], expected: Option<u32>) -> ClipboardWrite {
    write_if_current(expected, clipboard_sequence, || {
        if BUSY.get() {
            return false;
        }
        CONTENTS.replace(text.to_vec());
        SEQUENCE.set(SEQUENCE.get() + 1);
        true
    })
}

fn document(source: Arc<Source>) -> App {
    FINISHED.set(0);
    SEQUENCE.set(1);
    BUSY.set(false);
    CONTENTS.replace(vec![]);
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    a.tab_mut().reset(Document::new(Snapshot::from_source(source.clone(), Enc::Utf8)), source);
    a.push(Cmd::Select(0, LARGE as u64));
    a
}

fn large() -> App {
    let mut bytes = vec![b'a'; LARGE];
    bytes.extend_from_slice(b"new");
    document(Source::from_bytes(bytes, Enc::Utf8))
}

fn copy(a: &mut App, cut: bool) {
    a.push(Cmd::Copy { cut });
    assert!(a.tab().buf.message.contains(if cut { "正在剪下" } else { "正在複製" }));
}

fn finish(a: &mut App, count: usize) {
    run_posted(a, |_| FINISHED.get() == count);
}

#[test]
fn a_paste_during_copy_or_cut_never_reads_the_previous_clipboard() {
    let _one = posted_alone();
    for (cut, across, fail) in [(false, false, false), (true, false, false), (false, true, false), (true, true, true)] {
        let mut a = large();
        CONTENTS.replace(vec![66]);
        copy(&mut a, cut);
        if across {
            a.new_tab();
        }
        let before = a.tab().buf.doc.snapshot().clone();
        if a.ready_for_paste() {
            CONTENTS.with(|old| a.push(Cmd::Paste(Arc::new(old.borrow().clone()))));
        }
        assert!(a.tab().buf.message.contains("未貼上"));
        assert!(a.tab().buf.doc.snapshot().same_as(&before));
        assert_eq!(SEQUENCE.get(), 1);
        BUSY.set(fail);
        finish(&mut a, 1);
        assert!(a.ready_for_paste());
        assert!(!a.tab().buf.message.contains("尚未完成"));
        if fail {
            assert_eq!(CONTENTS.take(), [66]);
        } else {
            assert_eq!(CONTENTS.take(), vec![97; LARGE]);
        }
        assert_eq!(a.tabs[0].buf.doc.dirty(), cut && !fail);
        if across {
            assert!(a.tab().buf.doc.snapshot().same_as(&before));
        }
    }
}

#[test]
fn a_queued_copy_also_precedes_a_paste_in_another_tab() {
    let _one = posted_alone();
    let mut a = document(Source::from_bytes(b"old".to_vec(), Enc::Utf8));
    a.tab_mut().buf.state = crate::tab::State::Loading;
    a.push(Cmd::Copy { cut: true });
    let queued = a.tab_mut().view.queue.pop_back().unwrap();
    a.tab_mut().view.queue.push_back(Cmd::StopAfter(Box::new(queued)));
    a.new_tab();
    assert!(!a.ready_for_paste());
    a.tabs[0].buf.state = crate::tab::State::Ready;
    a.pump();
    assert_eq!(a.active, 1);
    assert!(a.tabs[0].view.queue.is_empty());
    assert!(a.ready_for_paste());
    assert_eq!(CONTENTS.take(), [111, 108, 100]);
    assert_eq!(a.tabs[0].buf.doc.snapshot().len(), 0);
    assert!(!a.tab().buf.message.contains("尚未完成"));
}

#[test]
fn a_waiting_cut_finishes_offscreen_but_never_overwrites_a_newer_copy() {
    use fastedit_core::source::PAGE;
    let _one = posted_alone();
    let area = Area::new();
    for (i, newer) in [None, Some(false), Some(true)].into_iter().enumerate() {
        let path = area.0.join(format!("waiting-{i}"));
        let bytes = vec![b'x'; PAGE + 4];
        std::fs::write(&path, &bytes).unwrap();
        let src = Source::from_pinned(&path, std::fs::File::open(&path).unwrap(), bytes.len() as u64, Arc::new(|| {}));
        assert!(src.build_index(Enc::Utf8, 1, &Default::default(), &|_| {}));
        let mut a = document(src.clone());
        a.push(Cmd::Select(PAGE as u64, (PAGE + 3) as u64));
        src.drop_pages();
        src.chunk(PAGE as u64, Access::Block).unwrap();
        CONTENTS.replace(vec![88]);
        a.push(Cmd::Copy { cut: true });
        assert!(a.tab().view.pending_edits());
        let original = a.id();
        // Hold the cut even if the page arrives before the tab switch.
        a.tab_mut().buf.state = crate::tab::State::Loading;
        a.new_tab();
        assert!(!a.ready_for_paste());
        if let Some(external) = newer {
            if external {
                CONTENTS.replace(vec![66]);
                SEQUENCE.set(2);
            } else {
                a.push(Cmd::Insert("B".into(), EditKind::Typing));
                a.push(Cmd::SelectAll);
                a.push(Cmd::Copy { cut: false });
                assert!(a.ready_for_paste());
            }
        }
        src.chunk(0, Access::Block).unwrap();
        a.tabs[0].buf.state = crate::tab::State::Ready;
        a.pump();
        assert_eq!(a.active, 1);
        assert!(a.ready_for_paste());
        let expected = if newer.is_some() { vec![66] } else { vec![120; 3] };
        CONTENTS.with_borrow(|t| assert_eq!(t, &expected));
        a.push(Cmd::Paste(Arc::new(CONTENTS.with_borrow(Clone::clone))));
        let pasted = a.tab().buf.doc.snapshot();
        assert_eq!(pasted.read(0, pasted.len(), Access::Block).unwrap(), if newer.is_some() { b"B".to_vec() } else { b"xxx".to_vec() });
        a.activate(original);
        assert_eq!(CONTENTS.take(), expected);
        assert_eq!(SEQUENCE.get(), 2);
        assert_eq!(a.tab().buf.doc.dirty(), newer.is_none());
        assert_eq!(a.tab().buf.doc.snapshot().len(), (PAGE + if newer.is_some() { 4 } else { 1 }) as u64);
    }
}

#[test]
fn newer_clipboard_work_or_a_failed_write_keeps_both_the_selection_and_following_text() {
    let _one = posted_alone();
    for busy in [false, true] {
        let mut a = document(Source::from_bytes(b"abc".to_vec(), Enc::Utf8));
        a.tab_mut().buf.state = crate::tab::State::Loading;
        a.push(Cmd::Copy { cut: true });
        a.push(Cmd::Insert("typed".into(), EditKind::Typing));
        assert!(a.tab().view.pending_edits());
        CONTENTS.replace(vec![66]);
        if busy {
            BUSY.set(true);
        } else {
            SEQUENCE.set(2);
        }
        a.tab_mut().buf.state = crate::tab::State::Ready;
        a.pump();
        assert_eq!(CONTENTS.take(), [66]);
        assert!(a.ready_for_paste());
        assert_eq!(a.tabs.len(), 2);
        let source = a.tabs[0].buf.doc.snapshot();
        assert_eq!(source.read(0, source.len(), Access::Block).unwrap(), b"abc");
        let input = a.tabs[1].buf.doc.snapshot();
        assert_eq!(input.read(0, input.len(), Access::Block).unwrap(), b"typed");
    }
}

#[test]
fn a_small_cut_keeps_its_place_before_later_typing_while_waiting() {
    let _one = posted_alone();
    let mut a = document(Source::from_bytes(b"abc".to_vec(), Enc::Utf8));
    a.tab_mut().buf.state = crate::tab::State::Loading;
    a.push(Cmd::Copy { cut: true });
    a.push(Cmd::Insert("typed".into(), EditKind::Typing));
    a.tab_mut().buf.state = crate::tab::State::Ready;
    a.pump();
    assert!(a.ready_for_paste());
    assert_eq!(CONTENTS.take(), [97, 98, 99]);
    assert_eq!(a.tabs.len(), 1);
    a.push(Cmd::Undo);
    assert_eq!(a.tab().buf.doc.snapshot().len(), 0);
    a.push(Cmd::Undo);
    let s = a.tab().buf.doc.snapshot();
    assert_eq!(s.read(0, s.len(), Access::Block).unwrap(), b"abc");
}

#[test]
fn cuts_on_both_sides_of_the_worker_threshold_finish_before_offscreen_typing() {
    use crate::tab::State;
    let _one = posted_alone();
    for size in [LARGE - 1, LARGE, LARGE + 1] {
        let mut bytes = vec![b'a'; size];
        bytes.extend_from_slice(b"new");
        let mut a = document(Source::from_bytes(bytes, Enc::Utf8));
        a.push(Cmd::Select(0, size as u64));
        let original = a.id();
        a.tab_mut().buf.state = State::Loading;
        a.push(Cmd::Copy { cut: true });
        a.push(Cmd::Insert("typed".into(), EditKind::Typing));
        a.new_tab();
        a.tabs[0].buf.state = State::Ready;
        a.pump();
        if size >= LARGE {
            assert!(!a.tabs[0].buf.doc.dirty() && a.tabs[0].view.pending_edits());
            assert!(!a.ready_for_paste());
            finish(&mut a, 1);
        }
        assert!(a.ready_for_paste());
        assert_eq!(a.active, 1);
        assert_eq!(a.tabs.len(), 2);
        assert_eq!(SEQUENCE.get(), 2);
        assert_eq!(CONTENTS.take(), vec![97; size]);
        assert!(a.tabs[0].view.queue.is_empty());
        a.activate(original);
        let s = a.tab().buf.doc.snapshot();
        assert_eq!(s.read(0, s.len(), Access::Block).unwrap(), b"typednew");
        a.push(Cmd::Undo);
        assert_eq!(a.tab().buf.doc.snapshot().len(), 3);
        a.push(Cmd::Undo);
        assert!(!a.tab().buf.doc.dirty());
        assert_eq!(a.tab().buf.doc.snapshot().len(), (size + 3) as u64);
    }
}

#[test]
fn input_after_a_cut_keeps_waiting_for_the_tail_even_after_switching_tabs() {
    use fastedit_core::source::PAGE;
    let _one = posted_alone();
    let area = Area::new();
    for n in [LARGE - 1, LARGE, LARGE + 1] {
        let path = area.0.join(format!("tail-{n}"));
        let bytes = vec![b'a'; n + 2 * PAGE];
        std::fs::write(&path, &bytes).unwrap();
        let src = Source::from_pinned(
            &path,
            std::fs::File::open(&path).unwrap(),
            bytes.len() as u64,
            Arc::new(|| {}),
        );
        assert!(src.build_index(Enc::Utf8, 1, &Default::default(), &|_| {}));
        let mut a = document(src.clone());
        for offset in (0..=n + 4).step_by(PAGE) {
            src.chunk(offset as u64, Access::Block).unwrap();
        }
        a.push(Cmd::Select(0, n as u64));
        a.tab_mut().buf.state = crate::tab::State::Loading;
        a.push(Cmd::Copy { cut: true });
        a.push(Cmd::Insert("x".into(), EditKind::Typing));
        a.push(Cmd::Move(super::Move::DocEnd, false));
        a.push(Cmd::Insert("y".into(), EditKind::Typing));
        a.new_tab();
        let other = a.id();
        // Make only the cut and its first insertion ready. The final insertion needs another page.
        src.drop_pages();
        for offset in (0..=n + 4).step_by(PAGE) {
            src.chunk(offset as u64, Access::Block).unwrap();
        }
        a.tabs[0].buf.state = crate::tab::State::Ready;
        a.pump();
        if n >= LARGE {
            finish(&mut a, 1);
        }
        assert_eq!(CONTENTS.take(), vec![97; n]);
        assert!(a.tabs[0].view.pending_edits());
        assert!(a.ready_for_paste());
        // A new clipboard owner must neither cancel the pending input nor get overwritten.
        a.push(Cmd::Insert("B".into(), EditKind::Typing));
        a.push(Cmd::SelectAll);
        a.push(Cmd::Copy { cut: false });
        for offset in (n..bytes.len()).step_by(PAGE) {
            src.chunk(offset as u64, Access::Block).unwrap();
        }
        src.chunk((bytes.len() - 1) as u64, Access::Block).unwrap();
        a.pump();
        assert!(a.after_cut.is_empty());
        assert_eq!(a.id(), other);
        assert_eq!(a.tabs.len(), 2);
        assert_eq!(CONTENTS.take(), vec![66]);
        assert_eq!(SEQUENCE.get(), 3);
        assert!(a.tabs[0].view.queue.is_empty());
        assert!(!a.tabs[0].view.pending_edits());
        let s = a.tabs[0].buf.doc.snapshot();
        let mut expected = vec![b'x'];
        expected.extend_from_slice(&bytes[n..]);
        expected.push(b'y');
        assert_eq!(s.len(), expected.len() as u64);
        assert!(s.read(0, s.len(), Access::Block).unwrap() == expected);
    }
}

#[test]
fn a_zero_wheel_step_cannot_turn_a_cut_into_a_copy_or_rescue_the_following_input() {
    let _one = posted_alone();
    for steps in [&[0][..], &[1, -1], &[-1, 0, 1]] {
        let mut a = large();
        copy(&mut a, true);
        for step in steps {
            a.push(Cmd::Scroll(*step));
        }
        a.push(Cmd::Insert("typed".into(), EditKind::Typing));
        finish(&mut a, 1);
        assert_eq!(a.tabs.len(), 1);
        assert!(a.tab().view.queue.is_empty());
        assert_eq!(CONTENTS.take(), vec![97; LARGE]);
        let s = a.tab().buf.doc.snapshot();
        assert_eq!(s.read(0, s.len(), Access::Block).unwrap(), b"typednew");
        a.push(Cmd::Undo);
        assert_eq!(a.tab().buf.doc.snapshot().len(), 3);
        a.push(Cmd::Undo);
        assert!(!a.tab().buf.doc.dirty());
        assert_eq!(a.tab().buf.doc.snapshot().len(), (LARGE + 3) as u64);
    }
}

#[test]
fn a_real_scroll_still_keeps_the_selection_and_rescues_the_next_input() {
    let _one = posted_alone();
    let mut a = large();
    copy(&mut a, true);
    a.push(Cmd::Scroll(1));
    a.push(Cmd::Scroll(0));
    a.push(Cmd::Insert("續打".into(), EditKind::Typing));
    a.new_tab();
    let other = a.id();
    finish(&mut a, 1);
    assert_eq!(a.id(), other);
    assert_eq!(a.tabs.len(), 3);
    assert_eq!(CONTENTS.take().len(), LARGE);
    assert_rescued(&a);
}

fn assert_rescued(a: &App) {
    let source = &a.tabs[0];
    assert!(!source.buf.doc.dirty() && source.view.queue.is_empty());
    assert_eq!(source.view.selection(), (0, LARGE as u64));
    let s = source.buf.doc.snapshot();
    assert_eq!(s.len(), (LARGE + 3) as u64);
    assert!(s.read(0, LARGE as u64, Access::Block).unwrap().iter().all(|&b| b == b'a'));
    let draft = &a.tabs.last().unwrap().buf;
    assert!(draft.path.is_none() && draft.doc.dirty());
    let text = draft.doc.snapshot();
    assert_eq!(text.read(0, text.len(), Access::Block).unwrap(), "續打".as_bytes());
}

#[test]
fn a_failed_offscreen_cut_rescues_the_following_text_without_activating_it() {
    use crate::tab::State;
    let _one = posted_alone();
    for failure in 0..4 {
        let mut a = large();
        CONTENTS.replace(vec![66]);
        a.tab_mut().buf.state = State::Loading;
        a.push(Cmd::Copy { cut: true });
        a.push(Cmd::Insert("續".into(), EditKind::Typing));
        a.push(Cmd::Insert("打".into(), EditKind::Typing));
        a.new_tab();
        a.tabs[0].buf.state = State::Ready;
        a.pump();
        assert!(!a.tabs[0].buf.doc.dirty() && a.tabs[0].view.pending_edits());
        match failure {
            0 => BUSY.set(true),
            1 => SEQUENCE.set(2),
            2 => {
                a.push(Cmd::Insert("B".into(), EditKind::Typing));
                a.push(Cmd::SelectAll);
                a.push(Cmd::Copy { cut: false });
            }
            _ => a.tabs[0].buf.read_only = true,
        }
        finish(&mut a, 1);
        assert!(a.ready_for_paste());
        assert_eq!(a.active, 1);
        assert_eq!(a.tabs.len(), 3);
        assert_rescued(&a);
        assert_eq!(CONTENTS.take(), if failure == 3 { vec![97; LARGE] } else { vec![66] });
    }
}

#[test]
fn a_key_after_the_cut_worker_starts_waits_for_the_write_result() {
    let _one = posted_alone();
    let mut a = large();
    copy(&mut a, true);
    a.push(Cmd::Insert("續打".into(), EditKind::Typing));
    a.push(Cmd::Delete);
    a.pump();
    assert!(a.tab().view.pending_edits() && !a.tab().buf.doc.dirty());
    BUSY.set(true);
    finish(&mut a, 1);
    assert_eq!(a.tabs.len(), 2);
    assert_rescued(&a);
    assert!(a.ready_for_paste() && CONTENTS.take().is_empty());
}

#[test]
fn a_cut_that_cannot_start_a_worker_also_rescues_waiting_text() {
    use crate::tab::State;
    let _one = posted_alone();
    let mut a = large();
    a.tab_mut().buf.state = State::Loading;
    a.push(Cmd::Copy { cut: true });
    a.push(Cmd::Insert("續打".into(), EditKind::Typing));
    a.tab_mut().buf.state = State::Ready;
    crate::resources::starved(|| a.pump());
    assert!(a.ready_for_paste() && CONTENTS.take().is_empty());
    assert_eq!(a.tabs.len(), 2);
    assert_rescued(&a);
}

#[test]
fn a_replacement_cut_can_take_over_but_never_skip_pending_input() {
    let _one = posted_alone();
    for typed in [false, true] {
        let mut a = large();
        copy(&mut a, true);
        if typed {
            a.push(Cmd::Insert("續打".into(), EditKind::Typing));
        }
        a.push(Cmd::Select(LARGE as u64, LARGE as u64 + 3));
        a.push(Cmd::Copy { cut: true });
        finish(&mut a, 1);
        assert!(a.ready_for_paste());
        if typed {
            assert!(CONTENTS.take().is_empty());
            assert_eq!(a.tabs.len(), 2);
            assert_rescued(&a);
        } else {
            assert_eq!(CONTENTS.take(), [110, 101, 119]);
            assert_eq!(a.tab().buf.doc.snapshot().len(), LARGE as u64);
        }
    }
}

#[test]
fn dropping_the_queued_cut_also_discards_its_late_write() {
    let _one = posted_alone();
    let mut a = large();
    copy(&mut a, true);
    a.push(Cmd::Insert("續打".into(), EditKind::Typing));
    a.rescue_typing(0);
    assert!(a.ready_for_paste());
    a.tabs[0].buf.message = "new notice".into();
    finish(&mut a, 1);
    assert_eq!(a.tabs[0].buf.message, "new notice");
    assert!(CONTENTS.take().is_empty());
    assert_eq!(a.tabs.len(), 2);
    assert_rescued(&a);
}

#[test]
fn late_clipboard_replies_leave_parked_replaced_and_closed_tabs_alone() {
    use crate::memory::Parked;
    use crate::tab::State;

    let _one = posted_alone();
    for cut in [false, true] {
        for change in 0..3 {
            let mut a = large();
            CONTENTS.replace(vec![88]);
            copy(&mut a, cut);
            let id = a.id();
            let token = a.tab().buf.token;
            match change {
                0 => {
                    let src = Source::from_bytes(Vec::new(), Enc::Utf8);
                    let t = a.tab_mut();
                    t.replace_bytes(Document::new(Snapshot::from_source(src.clone(), Enc::Utf8)), src);
                    t.buf.parked = Some(Parked::Verified([0; 32]));
                    t.buf.state = State::Loading;
                }
                1 => {
                    // A replacement can have the same revision and selection.
                    let src = Source::from_bytes(vec![b'b'; LARGE], Enc::Utf8);
                    a.tab_mut().reset(Document::new(Snapshot::from_source(src.clone(), Enc::Utf8)), src);
                    a.push(Cmd::SelectAll);
                }
                _ => a.remove_tabs(&[id], id),
            }
            assert!(a.id() != id || a.tab().buf.token != token);
            assert!(a.ready_for_paste());
            a.tab_mut().buf.message = "new notice".into();
            let before = a.tab().buf.doc.snapshot().clone();
            finish(&mut a, 1);
            assert!(a.tab().buf.doc.snapshot().same_as(&before));
            assert_eq!(a.tab().buf.message, "new notice");
            assert_eq!(CONTENTS.take(), [88]);
            assert_eq!(SEQUENCE.get(), 1);
        }
    }
}

#[test]
fn a_late_read_error_does_not_overwrite_a_new_documents_notice() {
    let _one = posted_alone();
    let area = Area::new();
    let path = area.0.join("truncated");
    std::fs::write(&path, b"short").unwrap();
    let source = Source::from_pinned(&path, std::fs::File::open(&path).unwrap(), LARGE as u64, Arc::new(|| {}));
    let mut a = document(source);
    copy(&mut a, true);
    let src = Source::from_bytes(b"replacement".to_vec(), Enc::Utf8);
    a.tab_mut().reset(Document::new(Snapshot::from_source(src.clone(), Enc::Utf8)), src);
    a.tab_mut().buf.message = "new notice".into();
    finish(&mut a, 1);
    assert_eq!(a.tab().buf.message, "new notice");
    assert!(CONTENTS.take().is_empty() && !a.tab().buf.doc.dirty());
}

#[test]
fn a_smaller_copy_supersedes_a_background_cut() {
    let _one = posted_alone();
    let mut a = large();
    copy(&mut a, true);
    a.push(Cmd::Select(LARGE as u64, LARGE as u64 + 3));
    a.push(Cmd::Copy { cut: false });
    assert!(a.ready_for_paste());
    finish(&mut a, 1);
    assert_eq!(CONTENTS.take(), "new".encode_utf16().collect::<Vec<_>>());
    assert_eq!(SEQUENCE.get(), 2);
    assert!(!a.tab().buf.doc.dirty());
}

#[test]
fn a_copy_in_another_tab_retires_the_older_progress_notice() {
    let _one = posted_alone();
    let mut a = large();
    copy(&mut a, true);
    a.new_tab();
    a.push(Cmd::Insert("new".into(), EditKind::Typing));
    a.push(Cmd::SelectAll);
    a.push(Cmd::Copy { cut: false });
    finish(&mut a, 1);
    assert_eq!(CONTENTS.take(), "new".encode_utf16().collect::<Vec<_>>());
    assert!(a.tabs[0].buf.message.contains("沒有複製或剪下"));
    assert!(!a.tabs[0].buf.doc.dirty());
    assert!(a.tab().buf.message.is_empty());
}

#[test]
fn only_the_latest_of_two_large_copies_can_write() {
    let _one = posted_alone();
    let mut a = large();
    copy(&mut a, true);
    a.push(Cmd::Select(3, LARGE as u64 + 3));
    copy(&mut a, false);
    finish(&mut a, 2);
    let result = CONTENTS.take();
    assert_eq!(&result[LARGE - 3..], &[110, 101, 119]);
    assert_eq!(SEQUENCE.get(), 2);
    assert!(!a.tab().buf.doc.dirty());
}

#[test]
fn an_external_change_or_a_busy_clipboard_prevents_deletion() {
    let _one = posted_alone();
    for (sequence, busy) in [(2, false), (0, false), (1, true)] {
        let mut a = large();
        copy(&mut a, true);
        CONTENTS.replace(vec![88]);
        SEQUENCE.set(sequence);
        BUSY.set(busy);
        finish(&mut a, 1);
        assert_eq!(CONTENTS.take(), [88]);
        assert_eq!(SEQUENCE.get(), sequence);
        assert!(!a.tab().buf.doc.dirty());
        assert!(a.tab().buf.message.contains("沒有複製"));
    }
}

#[test]
fn an_unknown_sequence_refuses_background_work_but_not_a_foreground_copy() {
    let _one = posted_alone();
    let mut a = large();
    SEQUENCE.set(0);
    a.push(Cmd::Copy { cut: true });
    assert!(a.tab().buf.message.contains("無法確認剪貼簿"));
    assert!(CONTENTS.take().is_empty() && !a.tab().buf.doc.dirty());
    a.push(Cmd::Select(0, 1));
    a.push(Cmd::Copy { cut: false });
    assert_eq!(CONTENTS.take(), [97]);
}

#[test]
fn a_large_cut_reports_copy_only_if_its_range_is_no_longer_editable() {
    let _one = posted_alone();
    for change in 0..6 {
        let mut a = large();
        copy(&mut a, true);
        match change {
            0 => a.push(Cmd::Select(0, 0)),
            1 => a.tab_mut().buf.read_only = true,
            2 => a.tab_mut().buf.locked = true,
            3 => a.tab_mut().buf.fixed = Some("help"),
            4 => a.tab_mut().buf.state = crate::tab::State::ReadOnly,
            _ => {
                let end = a.tab().buf.doc.snapshot().len();
                a.tab_mut().buf.doc.edit(end, end, b"!", end, EditKind::Single);
            }
        }
        let before = a.tab().buf.doc.snapshot().clone();
        finish(&mut a, 1);
        assert!(a.tab().buf.doc.snapshot().same_as(&before));
        assert_eq!(CONTENTS.take().len(), LARGE);
        let notice = &a.tab().buf.message;
        assert!(notice.contains("已複製") && notice.contains("未剪下"), "{notice}");
    }
}

#[test]
fn a_cut_at_an_evicted_page_boundary_writes_the_clipboard_only_once() {
    use fastedit_core::source::PAGE;
    let _one = posted_alone();
    let area = Area::new();
    for n in [3, LARGE] {
        let path = area.0.join(format!("cut-{n}"));
        let bytes = vec![b'x'; PAGE + n + 1];
        std::fs::write(&path, &bytes).unwrap();
        let src = Source::from_pinned(&path, std::fs::File::open(&path).unwrap(), bytes.len() as u64, Arc::new(|| {}));
        assert!(src.build_index(Enc::Utf8, 1, &Default::default(), &|_| {}));
        let mut a = document(src.clone());
        a.push(Cmd::Select(PAGE as u64, (PAGE + n) as u64));
        src.drop_pages();
        src.chunk(PAGE as u64, Access::Block).unwrap();
        CONTENTS.replace(vec![88]);
        a.push(Cmd::Copy { cut: true });
        assert_eq!(SEQUENCE.get(), 1);
        assert!(!a.tab().buf.doc.dirty());
        CONTENTS.with_borrow(|t| assert_eq!(t, &[88]));
        if n < LARGE {
            assert!(a.tab().view.pending_edits());
            src.chunk(0, Access::Block).unwrap();
            a.pump();
        } else {
            finish(&mut a, 1);
        }
        a.pump();
        assert_eq!(SEQUENCE.get(), 2);
        assert_eq!(CONTENTS.take(), vec![120; n]);
        assert_eq!(a.tab().buf.doc.snapshot().len(), (PAGE + 1) as u64);
        a.push(Cmd::Undo);
        assert_eq!(a.tab().buf.doc.snapshot().len(), bytes.len() as u64);
    }
}

#[test]
fn a_cut_never_changes_the_clipboard_if_the_join_would_form_a_crlf() {
    let mut a = document(Source::from_bytes(b"x\rabc\ny".to_vec(), Enc::Utf8));
    a.push(Cmd::Select(2, 5));
    CONTENTS.replace(vec![88]);
    a.push(Cmd::Copy { cut: true });
    assert_eq!(SEQUENCE.get(), 1);
    assert_eq!(CONTENTS.take(), [88]);
    assert!(!a.tab().buf.doc.dirty());
    assert!(a.tab().buf.message.contains("未剪下"));
}

#[test]
fn a_pending_input_keeps_its_position_after_a_late_cut() {
    let _one = posted_alone();
    for composing in [false, true] {
        let mut a = large();
        copy(&mut a, true);
        if composing {
            a.tab_mut().view.comp = Some((vec![0x3105], 1));
        } else {
            a.tab_mut().view.queue.push_back(Cmd::Move(super::Move::Home, false));
        }
        finish(&mut a, 1);
        assert!(!a.tab().buf.doc.dirty());
        assert_eq!(CONTENTS.take().len(), LARGE);
        assert!(a.tab().buf.message.contains("未剪下"));
    }
}

#[test]
fn only_a_successful_current_large_cut_removes_the_selection() {
    let _one = posted_alone();
    let mut a = large();
    copy(&mut a, true);
    assert!(!a.tab().buf.doc.dirty());
    finish(&mut a, 1);
    let s = a.tab().buf.doc.snapshot();
    assert_eq!(s.read(0, s.len(), Access::Block).unwrap(), b"new");
    assert_eq!(CONTENTS.take(), vec![97; LARGE]);
    assert!(a.tab().buf.message.is_empty());
    a.push(Cmd::Undo);
    assert_eq!(a.tab().buf.doc.snapshot().len(), (LARGE + 3) as u64);
}

#[test]
fn a_failed_read_or_unavailable_worker_never_offers_text_or_cuts() {
    let _one = posted_alone();
    let area = Area::new();
    let path = area.0.join("short");
    std::fs::write(&path, b"short").unwrap();
    let source = Source::from_pinned(&path, std::fs::File::open(&path).unwrap(), LARGE as u64, Arc::new(|| {}));
    let mut a = document(source);
    copy(&mut a, true);
    finish(&mut a, 1);
    assert!(a.tab().buf.message.contains("讀取失敗"));
    assert!(CONTENTS.take().is_empty() && !a.tab().buf.doc.dirty());
    let mut a = large();
    crate::resources::starved(|| a.push(Cmd::Copy { cut: true }));
    assert!(a.ready_for_paste());
    assert!(a.tab().buf.message.contains("沒有複製"));
    assert!(CONTENTS.take().is_empty() && !a.tab().buf.doc.dirty());
}

#[test]
fn the_clipboard_never_splits_a_character_at_32_kib_or_silently_truncates() {
    for (enc, character) in [(Enc::Utf8, "😀"), (Enc::Utf16Le, "😀"), (Enc::Utf16Be, "😀"), (Enc::Big5, "界")] {
        let prefix = "x".repeat(32 * 1024 / enc.unit() - 1);
        let text = format!("{prefix}{character}z");
        let bytes = enc.encode(&text).unwrap();
        for cut in [false, true] {
            assert_eq!(clipboard_text(enc, &bytes, cut).unwrap(), text.encode_utf16().collect::<Vec<_>>());
            let nul = enc.encode(&format!("{text}\0tail")).unwrap();
            assert!(clipboard_text(enc, &nul, cut).unwrap_err().contains("NUL"));
        }
    }
    for (enc, tail) in [(Enc::Utf8, &b"\xf0\x9f"[..]), (Enc::Utf16Le, b"X"), (Enc::Big5, b"\xa4")] {
        assert!(clipboard_text(enc, tail, true).unwrap_err().contains("沒有剪下"));
    }
}
