//! Pasting: small at once, large made ready away from the screen.
use super::{Cmd, PASTE_NOW, UNPAIRED};
use crate::app::{App, Ask};
use crate::window::{posted_alone, run_posted};
use fastedit_core::{Access, Enc};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use windows::Win32::Foundation::HWND;

fn app(text: &str) -> App {
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    a.tab_mut().buf.doc.edit(0, 0, text.as_bytes(), 0, fastedit_core::EditKind::Single);
    a
}
fn bytes(a: &App) -> Vec<u8> {
    let s = a.tab().buf.doc.snapshot();
    s.read(0, s.len(), Access::Block).unwrap()
}
fn paste(a: &mut App, units: Vec<u16>) {
    a.push(Cmd::Paste(Arc::new(units)));
}
/// More than is pasted at once, with a line break to normalise.
fn large() -> Vec<u16> {
    "字\n".encode_utf16().cycle().take(PASTE_NOW / 2 + 2).chain([0]).collect()
}
fn waiting(a: &App) -> bool {
    a.tab().buf.message == "正在貼上…（按 Esc 取消）"
}

#[test]
fn a_lone_surrogate_is_refused_whatever_the_size() {
    let _one = posted_alone();
    // PASTE_NOW counts bytes, while the clipboard holds UTF-16 units.
    let limit = PASTE_NOW / 2;
    for len in [2, limit, limit + 1, PASTE_NOW] {
        for bad in [&[0xd800][..], &[0xdc00], &[0xdc00, 0xd800]] {
            let mut a = app("abc");
            let revision = a.tab().buf.doc.revision();
            let mut units = vec![b'x' as u16; len];
            // Keep both malformed text before a valid suffix and a dangling
            // surrogate at the end, including on the background path.
            let start = if len == PASTE_NOW { 1 } else { len - bad.len() };
            units[start..start + bad.len()].copy_from_slice(bad);
            paste(&mut a, units);
            assert_eq!(waiting(&a), len > limit);
            assert_eq!(matches!(a.tab().view.queue.front(), Some(Cmd::Pasting(_))), len > limit);
            run_posted(&mut a, settled);
            assert_eq!(bytes(&a), b"abc");
            assert_eq!(a.tab().buf.doc.revision(), revision);
            assert_eq!(a.tab().buf.message, UNPAIRED);
            assert!(a.modals.is_empty());
        }
    }
}

#[test]
fn a_large_paste_is_converted_elsewhere_and_then_applied_in_one_step() {
    let _one = posted_alone();
    let mut a = app("abc");
    paste(&mut a, large());
    // Nothing has changed yet, and the person is told why.
    assert_eq!(bytes(&a), b"abc");
    assert!(waiting(&a));
    run_posted(&mut a, |a| !waiting(a));
    let expected = "字\r\n".repeat((PASTE_NOW / 2 + 2) / 2);
    assert_eq!(bytes(&a), [expected.as_bytes(), b"abc"].concat());
    assert!(a.tab().buf.message.is_empty());
    a.push(Cmd::Undo);
    assert_eq!(bytes(&a), b"abc");
}

fn typing(a: &mut App, s: &str) {
    a.push(Cmd::Insert(s.into(), fastedit_core::EditKind::Typing));
}
fn pasted_text() -> String {
    "字\r\n".repeat((PASTE_NOW / 2 + 2) / 2)
}
fn settled(a: &App) -> bool {
    a.tabs.iter().all(|t| t.view.queue.is_empty())
}

#[test]
fn what_follows_a_large_paste_waits_for_it_and_then_runs_in_order() {
    let _one = posted_alone();
    let mut a = app("abc");
    a.push(Cmd::Select(3, 3));
    paste(&mut a, large());
    typing(&mut a, "!");
    a.push(Cmd::Backspace);
    typing(&mut a, "?");
    // None of it has run, and all of it counts as input not yet in the document.
    assert_eq!(bytes(&a), b"abc");
    assert!(a.tab().view.pending_edits() && a.unsaved());
    run_posted(&mut a, settled);
    assert_eq!(bytes(&a), format!("abc{}?", pasted_text()).as_bytes());
}

#[test]
fn a_large_paste_still_goes_in_while_an_input_method_is_composing() {
    let _one = posted_alone();
    let mut a = app("");
    paste(&mut a, large());
    a.tab_mut().view.comp = Some((vec![0x3105], 1));
    run_posted(&mut a, settled);
    assert_eq!(bytes(&a), pasted_text().as_bytes());
    assert!(a.tab().view.comp.is_some());
}

#[test]
fn a_large_paste_is_given_up_when_the_line_ending_or_encoding_changes() {
    let _one = posted_alone();
    let changes: [fn(&mut App); 2] = [|a| a.tab_mut().buf.crlf = false, |a| a.tab_mut().set_encoding(Enc::Big5)];
    for change in changes {
        let mut a = App::new(HWND::default(), 96.0).unwrap();
        paste(&mut a, large());
        typing(&mut a, "x");
        change(&mut a);
        run_posted(&mut a, settled);
        // Only the paste is given up, and that is said where typing cannot clear it.
        assert_eq!(bytes(&a), b"x");
        assert!(a.modals.iter().any(|m| matches!(&m.ask, Ask::Error(t) if t.contains("沒有貼上"))));
    }
}

#[test]
fn a_refused_large_splice_stays_visible_after_the_next_key() {
    let _one = posted_alone();
    let mut a = app("");
    let source = fastedit_core::Source::from_bytes(b"\xa4 ".to_vec(), Enc::Big5);
    let snap = fastedit_core::Snapshot::from_source(source.clone(), Enc::Big5);
    a.tab_mut().reset(fastedit_core::Document::new(snap), source);
    a.push(Cmd::Select(1, 1));
    // The first @ would join the orphan Big5 lead, while ! is safe.
    let mut units = vec![b'@' as u16; PASTE_NOW / 2 + 1];
    units.push(0);
    paste(&mut a, units);
    assert!(waiting(&a));
    typing(&mut a, "!");
    run_posted(&mut a, settled);
    assert_eq!(bytes(&a), b"\xa4! ");
    assert_eq!(a.modals.len(), 1);
    assert!(matches!(&a.modals[0].ask, Ask::Error(s) if s.contains("保留原文") && s.contains("沒有貼上")));
}

#[test]
fn replacing_the_document_cancels_the_paste_and_says_so() {
    let _one = posted_alone();
    let mut a = app("abc");
    paste(&mut a, large());
    let source = fastedit_core::Source::from_bytes(b"new".to_vec(), Enc::Utf8);
    let doc = fastedit_core::Document::new(fastedit_core::Snapshot::from_source(source.clone(), Enc::Utf8));
    a.tab_mut().reset(doc, source);
    assert!(a.tab().view.queue.is_empty());
    assert!(a.tab().buf.message.contains("貼上已取消"), "{}", a.tab().buf.message);
    // The result of the cancelled one is let go, and the next paste is unaffected by it.
    paste(&mut a, large());
    run_posted(&mut a, settled);
    assert_eq!(bytes(&a), [pasted_text().as_bytes(), b"new"].concat());
}

#[test]
fn a_cancelled_paste_lets_what_follows_run() {
    let _one = posted_alone();
    let mut a = app("abc");
    assert!(!a.cancel_paste());
    paste(&mut a, large());
    typing(&mut a, "!");
    assert!(a.cancel_paste());
    assert!(a.tab().view.queue.is_empty());
    assert_eq!(bytes(&a), b"!abc");
}

fn stop_flag(a: &App) -> Arc<AtomicBool> {
    match a.tab().view.queue.front() {
        Some(Cmd::Pasting(p)) => p.stop.0.clone(),
        _ => panic!("no paste on the way"),
    }
}

#[test]
fn a_paste_given_up_is_told_to_stop_and_only_the_next_one_goes_in() {
    let _one = posted_alone();
    let mut a = app("abc");
    paste(&mut a, large());
    let first = stop_flag(&a);
    assert!(!first.load(Ordering::Relaxed));
    assert!(a.cancel_paste());
    assert!(first.load(Ordering::Relaxed));
    paste(&mut a, large());
    run_posted(&mut a, settled);
    assert_eq!(bytes(&a), [pasted_text().as_bytes(), b"abc"].concat());
    // Dropped with its command, as when the document is replaced or the tab goes.
    paste(&mut a, large());
    let dropped = stop_flag(&a);
    a.tab_mut().view.queue.clear();
    assert!(dropped.load(Ordering::Relaxed));
}

#[test]
fn a_tab_with_a_paste_on_the_way_is_kept_and_receives_it_behind_another() {
    let _one = posted_alone();
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    paste(&mut a, large());
    // Still an empty document, but not one to give to another or to close.
    assert!(a.tab().buf.is_blank() && !a.tab().is_unused());
    let first = a.id();
    a.close_tab(first);
    a.quit_asked();
    assert!(a.at(first).is_some() && !a.quit);
    assert!(a.tab().buf.message.contains("仍有輸入尚未完成"), "{}", a.tab().buf.message);
    a.show_builtin("測試", "text");
    assert_ne!(a.id(), first);
    run_posted(&mut a, settled);
    let i = a.at(first).unwrap();
    assert_eq!(a.tabs[i].buf.doc.snapshot().len(), pasted_text().len() as u64);
}

#[test]
fn a_paste_that_cannot_be_prepared_does_not_hold_the_queue() {
    let _one = posted_alone();
    let mut a = app("abc");
    crate::resources::starved(|| paste(&mut a, large()));
    assert!(a.tab().view.queue.is_empty());
    assert!(a.tab().buf.message.contains("沒有貼上"));
    assert_eq!(bytes(&a), b"abc");
    paste(&mut a, large());
    assert!(waiting(&a));
    run_posted(&mut a, settled);
    assert_eq!(bytes(&a), format!("{}abc", pasted_text()).as_bytes());
}

fn click(start: u64, x: f32) -> Cmd {
    Cmd::Click { point: crate::view::Point::Row { start, x }, extend: false }
}

#[test]
fn a_click_behind_a_large_paste_stays_with_the_text_it_pointed_at() {
    let _one = posted_alone();
    let mut a = app("abc");
    let x = a.here().row(0).unwrap().x(2);
    paste(&mut a, large());
    a.push(click(0, x));
    typing(&mut a, "!");
    run_posted(&mut a, settled);
    assert_eq!(bytes(&a), format!("{}ab!c", pasted_text()).as_bytes());
}

#[test]
fn typing_is_rescued_when_a_click_cannot_be_followed_after_a_large_paste() {
    use fastedit_core::{convert::Eol, tree::Format, Snapshot, Source};

    let _one = posted_alone();
    let mut a = app("abc");
    // A conversion whose positions cannot be proved: undoing it loses the click.
    let next = Snapshot::from_source(Source::from_bytes(b"x\n\n".to_vec(), Enc::Utf8), Enc::Utf8);
    let format = Format { start: 0, eol: Eol::Lf };
    let t = a.tab_mut();
    let current = t.buf.doc.snapshot().clone();
    t.buf.doc.converted(&current, next, format, format, 0).unwrap();
    t.buf.follow_format(&mut t.view);
    let original = a.id();
    paste(&mut a, large());
    for c in [Cmd::Undo, Cmd::Undo, click(0, 0.0)] {
        a.push(c);
    }
    typing(&mut a, "kept");
    run_posted(&mut a, settled);
    let old = &a.tabs[a.at(original).unwrap()];
    let snap = old.buf.doc.snapshot();
    assert_eq!(snap.read(0, snap.len(), Access::Block).unwrap(), b"x\n\n");
    assert_ne!(a.id(), original);
    assert_eq!(bytes(&a), b"kept");
}

#[test]
fn empty_clipboard_keeps_the_selection_and_undo_history() {
    for units in [vec![], vec![0, 65], vec![0; PASTE_NOW / 2 + 1]] {
        let mut a = app("abc");
        a.push(Cmd::Select(2, 0));
        let revision = a.tab().buf.doc.revision();
        paste(&mut a, units);
        assert_eq!(bytes(&a), b"abc");
        assert_eq!((a.tab().view.anchor, a.tab().view.caret), (2, 0));
        assert_eq!(a.tab().buf.doc.revision(), revision);
        assert!(settled(&a) && a.tab().buf.message.contains("沒有貼上"));
    }
}

#[test]
fn small_failures_survive_queued_and_immediate_typing() {
    use fastedit_core::EditKind;
    for queued in [true, false] {
        for bad in [
            Cmd::Paste(Arc::new(vec![0xd800])),
            Cmd::Paste(Arc::new("🙂".encode_utf16().collect())),
            Cmd::Insert("🙂".into(), EditKind::Typing),
        ] {
            let mut a = App::new(HWND::default(), 96.0).unwrap();
            a.tab_mut().set_encoding(Enc::Big5);
            assert_eq!(a.tab().buf.doc.snapshot().enc, Enc::Big5);
            let reason = if matches!(bad, Cmd::Paste(_)) { "沒有貼上" } else { "未輸入" };
            if queued {
                a.tab_mut().view.queue.push_back(bad);
            } else {
                a.push(bad);
            }
            typing(&mut a, "!");
            assert_eq!(bytes(&a), b"!");
            assert!(a.modals.iter().any(|m| matches!(&m.ask, Ask::Error(s) if s.contains(reason))));
        }
    }
}

#[test]
fn cancelled_or_failed_paste_does_not_apply_dependent_edits_to_the_original() {
    let _one = posted_alone();
    for cancel in [true, false] {
        for cmd in [Cmd::Undo, Cmd::Redo, Cmd::Backspace, Cmd::Delete, Cmd::Copy { cut: true }] {
            let mut a = app("abc");
            let end = if matches!(cmd, Cmd::Copy { .. }) { 2 } else { 1 };
            a.push(Cmd::Select(1, end));
            let id = a.id();
            let revision = a.tab().buf.doc.revision();
            let mut units = large();
            units[0] = 0xdc00;
            paste(&mut a, units);
            a.push(cmd);
            typing(&mut a, "kept");
            if cancel {
                assert!(a.cancel_paste());
            } else {
                run_posted(&mut a, settled);
            }
            let old = &a.tabs[a.at(id).unwrap()];
            assert_eq!(old.buf.doc.revision(), revision);
            assert_eq!(old.view.selection(), (1, end));
            assert_eq!(old.buf.doc.snapshot().read(0, 3, Access::Block).unwrap(), b"abc");
            assert_ne!(a.id(), id);
            assert_eq!(bytes(&a), b"kept");
            assert!(a.modals.iter().any(|m| matches!(&m.ask, Ask::Error(s) if s.contains("停止"))));
        }
    }
}

#[test]
fn successful_undo_and_redo_clear_expired_notices() {
    let mut a = app("abc");
    for c in [Cmd::Undo, Cmd::Redo] {
        a.tab_mut().buf.message = "old".into();
        a.push(c);
        assert!(a.tab().buf.message.is_empty());
    }
}

#[test]
fn failed_paste_alone_cannot_make_the_next_queued_key_replace_the_selection() {
    let mut a = app("abc");
    a.push(Cmd::Select(0, 3));
    let original = a.id();
    a.tab_mut().view.queue.push_back(Cmd::Paste(Arc::new(vec![0xd800])));
    typing(&mut a, "!");
    let old = &a.tabs[a.at(original).unwrap()];
    assert_eq!(old.view.selection(), (0, 3));
    assert_eq!(old.buf.doc.snapshot().read(0, 3, Access::Block).unwrap(), b"abc");
    assert_ne!(a.id(), original);
    assert_eq!(bytes(&a), b"!");
}
