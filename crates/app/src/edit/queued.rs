//! Commands typed while line numbers are unknown must keep their destination.
use super::{Cmd, Move};
use crate::app::{App, Ask};
use crate::session::tests::Area;
use crate::tab::State;
use crate::window::{posted_alone, pump_queued};
use fastedit_core::{Access, Document, EditKind, Enc, Snapshot, Source};
use std::sync::Arc;
use windows::Win32::Foundation::HWND;

fn loading(area: &Area) -> App {
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    let path = area.0.join(format!("lines-{}", a.id()));
    let text = "z\n".repeat(128);
    std::fs::write(&path, &text).unwrap();
    let source = Source::from_pinned(&path, std::fs::File::open(&path).unwrap(), text.len() as u64, Arc::new(|| {}));
    let doc = Document::new(Snapshot::from_source(source.clone(), Enc::Utf8));
    assert!(doc.snapshot().newlines().is_none());
    a.tab_mut().reset(doc, source);
    a.tab_mut().buf.state = State::Loading;
    a
}

fn ready(a: &mut App) {
    let b = &mut a.tab_mut().buf;
    let old = b.doc.snapshot().clone();
    assert!(b.source.build_index(Enc::Utf8, 1, &Default::default(), &|_| {}));
    assert!(b.doc.counted(&old, old.resolve(&Default::default()).unwrap()));
    b.state = State::Ready;
    pump_queued(a);
}

fn bytes(a: &App, i: usize) -> Vec<u8> {
    let s = a.tabs[i].buf.doc.snapshot();
    s.read(0, s.len(), Access::Block).unwrap()
}

#[test]
fn a_paste_waits_for_the_original_line_endings_then_preserves_the_following_key() {
    let _one = posted_alone();
    let area = Area::new();
    for (original, expected) in [("a\rb", "x\ry!a\rb"), ("a\nb", "x\ny!a\nb")] {
        let mut a = App::new(HWND::default(), 96.0).unwrap();
        let path = area.0.join(format!("paste-{}", a.id()));
        std::fs::write(&path, original).unwrap();
        let source = Source::from_pinned(&path, std::fs::File::open(&path).unwrap(), original.len() as u64, Arc::new(|| {}));
        a.tab_mut().reset(Document::new(Snapshot::from_source(source.clone(), Enc::Utf8)), source);
        a.tab_mut().buf.state = State::Loading;
        a.tab_mut().buf.crlf = false;
        a.push(Cmd::Paste(Arc::new("x\ny".encode_utf16().collect())));
        a.push(Cmd::Insert("!".into(), EditKind::Typing));
        assert!(!a.tab().buf.doc.has_history());
        assert!(a.tab().view.pending_edits());
        ready(&mut a);
        assert_eq!(bytes(&a, 0), expected.as_bytes());
        assert_eq!(a.tab().buf.doc.snapshot().cr_only(), original.contains('\r'));
        let mut backup = Vec::new();
        fastedit_core::backup::write(&mut backup, a.tab().buf.doc.snapshot(), None).unwrap();
        let (snap, _) = fastedit_core::backup::read(&backup[..], backup.len() as u64, None).unwrap();
        assert_eq!(snap.read(0, snap.len(), Access::Block).unwrap(), expected.as_bytes());
        assert_eq!(snap.newlines(), Some(2));
        assert_eq!(std::fs::read(&path).unwrap(), original.as_bytes());
    }
}

#[test]
fn queued_edits_exclude_attribute_changes_until_they_finish() {
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    let src = Source::from_bytes(b"abc".to_vec(), Enc::Utf8);
    let t = a.tab_mut();
    t.reset(Document::new(Snapshot::from_source(src.clone(), Enc::Utf8)), src);
    t.buf.path = Some("sample.txt".into());
    t.buf.stamp = Some(fastedit_core::session::FileState::default().into());
    assert!(a.can_manage_file());
    for cmd in [
        Cmd::Insert("x".into(), EditKind::Single), Cmd::Paste(Arc::new(vec![65])),
        Cmd::Copy { cut: true }, Cmd::Undo, Cmd::Redo,
    ] {
        a.tab_mut().view.queue.push_back(cmd);
        assert!(!a.can_manage_file());
        a.tab_mut().view.queue.clear();
    }
    a.tab_mut().view.queue.push_back(Cmd::Copy { cut: false });
    assert!(a.can_manage_file());
}

#[test]
fn a_failed_line_count_does_not_promise_a_later_jump() {
    let _one = posted_alone();
    let area = Area::new();
    let mut a = loading(&area);
    a.push(Cmd::GotoLine(3));
    assert_eq!(a.tab().view.queue.len(), 1);
    a.tab_mut().buf.state = State::Incomplete;
    a.pump();
    assert!(a.tab().view.queue.is_empty());
    assert_eq!(a.tab().view.caret, 0);
    assert!(a.tab().buf.message.contains("未跳轉"));
    assert!(!a.tab().buf.message.contains("計算中"));
}

#[test]
fn the_sixty_fifth_key_keeps_the_jump_and_every_relative_move() {
    let _one = posted_alone();
    let area = Area::new();
    for (selected, extra_move, composing) in [(false, false, false), (true, false, false), (false, true, false), (true, true, true)] {
        let mut a = loading(&area);
        if selected {
            a.push(Cmd::Select(0, 1));
        }
        a.push(Cmd::GotoLine(3));
        for _ in 0..63 {
            a.push(Cmd::Move(Move::Down, false));
        }
        assert!(!a.tab().view.pending_edits());
        if composing {
            a.tab_mut().view.comp = Some((vec![0x3105], 1));
        }
        if extra_move {
            a.push(Cmd::Move(Move::Down, false));
        }
        a.push(Cmd::Insert("K".into(), EditKind::Typing));
        assert!(a.tab().view.pending_edits());
        ready(&mut a);
        let mut expected = "z\n".repeat(128).into_bytes();
        let pos = if extra_move { 132 } else { 130 };
        expected.insert(pos, b'K');
        assert_eq!(bytes(&a, 0), expected);
        assert_eq!(a.tab().view.caret, pos as u64 + 1);
        assert_eq!(a.tab().view.comp.is_some(), composing);
    }
}

fn full_navigation(area: &Area) -> App {
    let mut a = loading(area);
    a.push(Cmd::GotoLine(3));
    a.push(Cmd::Copy { cut: false });
    for _ in 0..31 {
        a.push(Cmd::Move(Move::Down, false));
        a.push(Cmd::Move(Move::Up, false));
    }
    assert_eq!(a.tab().view.queue.len(), 64);
    a
}

#[test]
fn a_full_queue_keeps_the_copy_and_the_position_for_the_first_edit() {
    let _one = posted_alone();
    let area = Area::new();
    let mut a = full_navigation(&area);
    a.push(Cmd::Paste(Arc::new(vec![75, 0])));
    assert!(matches!(a.tab().view.queue.get(1), Some(Cmd::QueuedCopy { cut: false, .. })));
    ready(&mut a);
    let mut expected = "z\n".repeat(128).into_bytes();
    expected.insert(4, b'K');
    assert_eq!(bytes(&a, 0), expected);
}

#[test]
fn an_unrepresentable_move_reports_the_limit_and_rescues_later_text() {
    let _one = posted_alone();
    let area = Area::new();
    let mut a = full_navigation(&area);
    for _ in 0..10 {
        a.push(Cmd::Move(Move::Right, false));
    }
    assert_eq!(a.tab().view.queue.len(), 64);
    assert_eq!(a.modals.len(), 1);
    assert!(matches!(&a.modals[0].ask, Ask::Error(s) if s.contains("操作過多")));
    a.push(Cmd::Insert("K".into(), EditKind::Typing));
    a.push(Cmd::Paste(Arc::new(vec![90, 0])));
    ready(&mut a);
    assert_eq!(a.tabs[0].view.selection(), (4, 4));
    assert_eq!(bytes(&a, 0), "z\n".repeat(128).as_bytes());
    assert_eq!(a.tabs.len(), 2);
    assert_eq!(bytes(&a, 1), b"KZ");
    assert!(a.tabs[1].buf.doc.dirty());
}

#[test]
fn the_last_click_is_still_visible_to_position_tracking() {
    use crate::view::Point;

    let _one = posted_alone();
    let area = Area::new();
    let mut a = full_navigation(&area);
    let queue = &mut a.tab_mut().view.queue;
    queue.pop_back();
    queue.push_back(Cmd::Click { point: Point::tracked(7), extend: false });
    a.push(Cmd::Move(Move::Right, false));
    let cmd = a.tab_mut().view.queue.back_mut().unwrap();
    assert_eq!(cmd.point().unwrap().offset(0), Some(7));
}

#[test]
fn extending_and_nonextending_moves_preserve_their_own_anchor() {
    let _one = posted_alone();
    let area = Area::new();
    let mut a = loading(&area);
    a.push(Cmd::GotoLine(3));
    for extend in [false, true] {
        for _ in 0..40 {
            a.push(Cmd::Move(Move::Down, extend));
        }
    }
    assert!(a.tab().view.queue.len() <= 64);
    ready(&mut a);
    assert_eq!((a.tab().view.anchor, a.tab().view.caret), (84, 164));
}
