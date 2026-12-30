//! Which tab a file ends up in.
use super::*;
use crate::app::Modal;
use crate::edit::Cmd;
use crate::files::Stamp;
use crate::session::tests::Area;
use crate::window::{posted_alone, run_posted};
use fastedit_core::{EditKind, Enc, Source};
use windows::Win32::Foundation::HWND;

thread_local! {
    /// What asking the disk whether two files are one answers on this thread.
    pub(super) static VERDICT: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(Some(true)) };
}

fn app() -> App {
    App::new(HWND::default(), 96.0).unwrap()
}
/// A file as the background thread would bring it, with identity `id`.
fn file(name: &str, id: u64) -> io::Result<Opened> {
    let source = Source::from_bytes(b"from disk".to_vec(), Enc::Utf8);
    let stamp = Stamp { len: 9, modified: 1, id: (7, id), identity: None, encrypted: false };
    Ok(Opened { prefetch_tail: false, local_only: false, path: path(name), stamp, source, head_hash: None, enc: Enc::Utf8, guess: false, readonly: false })
}
fn path(name: &str) -> PathBuf {
    std::path::absolute(name).unwrap()
}
const ASKED: Load = Load::Asked { made: true };
/// The result of the latest request made in the tab arrives.
fn arrive(a: &mut App, tab: u64, r: io::Result<Opened>, name: &str, how: Load) {
    let i = a.at(tab).unwrap();
    a.open_ended(i, r, path(name), 0, (0, 0), how);
}

#[test]
fn an_empty_tab_is_used_and_further_files_get_their_own() {
    let mut a = app();
    let first = a.id();
    a.open_file("a.txt".into());
    assert_eq!((a.tabs.len(), a.id()), (1, first));
    a.open_file("b.txt".into());
    a.open_file("c.txt".into());
    assert_eq!((a.tabs.len(), a.active), (3, 2));
    assert!(a.tab().title().starts_with("c.txt"));
}

#[test]
fn asking_for_the_same_path_twice_gives_one_tab() {
    let mut a = app();
    a.open_file("a.txt".into());
    a.open_file("b.txt".into());
    a.open_file("a.txt".into());
    assert_eq!((a.tabs.len(), a.active, a.tabs[0].buf.opening), (2, 0, 1));
}

#[test]
fn raw_windows_names_are_distinct_in_a_batch_and_when_opened_separately() {
    use std::os::windows::ffi::OsStringExt;
    let name = |u| PathBuf::from(std::ffi::OsString::from_wide(&[u]));
    let names = [name(0xd800), name(0xdc00), name(0xfffd)];
    for batch in [false, true] {
        let mut a = app();
        if batch {
            a.open_now(names.to_vec());
        } else {
            for p in &names {
                a.open_file(p.clone());
            }
        }
        assert_eq!(a.tabs.len(), 3);
        for (t, p) in a.tabs.iter().zip(&names) {
            assert_eq!(a.holder_path(&std::path::absolute(p).unwrap()), Some(t.id));
        }
    }
}

#[test]
fn a_long_only_alias_is_still_confirmed_before_reusing_a_tab() {
    for verdict in [Some(false), None, Some(true)] {
        VERDICT.set(verdict);
        let mut a = app();
        for name in ["first", "second"] {
            a.open_file(name.into());
            let tab = a.id();
            let mut o = file(name, 0).unwrap();
            o.stamp.identity = Some((45, [1; 16]));
            arrive(&mut a, tab, Ok(o), name, ASKED);
        }
        assert_eq!(a.tabs.len(), if verdict == Some(true) { 1 } else { 2 });
    }
    VERDICT.set(Some(true));
}

#[test]
fn a_late_foreground_open_never_parks_before_its_first_scan() {
    for composing in [false, true] {
        let mut a = app();
        // Reserve the resident budget for an unrelated reload in flight.
        a.add_tab();
        let busy = &mut a.tabs[1].buf;
        busy.parked = Some(crate::memory::Parked::First([0; 32]));
        busy.pretend_opening(path("busy"), false);
        busy.stamp = Some(Stamp { len: crate::memory::RESIDENT_LIMIT, ..file("busy", 2).unwrap().stamp });
        let first = a.id();
        a.open_file("arriving".into());
        a.tab_mut().buf.doc.edit(0, 0, b"typed", 0, EditKind::Single);
        if composing {
            a.tab_mut().view.comp = Some((vec![0x3105], 1));
        }
        let mut o = file("arriving", 1).unwrap();
        o.head_hash = Some([1; 32]);
        arrive(&mut a, first, Ok(o), "arriving", Load::Asked { made: false });
        assert!(a.tabs[0].buf.doc.dirty());
        assert_eq!(a.tabs[0].view.comp.is_some(), composing);
        assert_eq!(a.tabs.len(), 3);
        assert_eq!(a.active, if composing { 0 } else { 2 });
        assert_eq!(a.tabs[2].buf.parked.is_some(), composing);
        assert!(a.tabs[2].buf.wanted().is_none());
    }
}

#[test]
fn disposing_a_test_window_retires_loaded_file_watches() {
    let mut a = app();
    let first = a.id();
    a.open_file("watch".into());
    arrive(&mut a, first, file("watch", 1), "watch", Load::Asked { made: false });
    let token = a.tab().buf.token;
    assert!(watch::registered(first, token, &path("watch")));
    drop(a);
    assert!(!watch::registered(first, token, &path("watch")));
}

#[test]
fn a_batch_matches_individual_requests_for_loaded_pending_and_new_names() {
    for batch in [false, true] {
        let mut a = app();
        let first = a.id();
        a.open_file("one.txt".into());
        arrive(&mut a, first, file("one.txt", 1), "one.txt", Load::Asked { made: false });
        a.tab_mut().buf.pretend_writing(Some(path("save.txt")));
        a.open_file("pending.txt".into());
        let pending = a.id();
        let names = ["new.txt", "PENDING.TXT", "ONE.txt", "New.txt", "SAVE.TXT"];
        if batch {
            a.open_now(names.map(PathBuf::from).into());
        } else {
            for name in names {
                a.open_file(name.into());
            }
        }
        assert_eq!(a.tabs.len(), 3);
        assert_eq!(a.id(), first);
        assert_eq!(a.tabs[1].id, pending);
        assert_eq!(a.tabs[1].buf.wanted(), Some(&path("pending.txt")));
        assert_eq!(a.tabs[2].buf.wanted(), Some(&path("new.txt")));
        assert!(a.tabs.iter().all(|t| t.buf.opening == 1));
        a.cycle(false);
        assert_eq!(a.id(), a.tabs[2].id);
    }
}

#[test]
fn the_same_file_under_another_name_goes_to_its_tab() {
    let mut a = app();
    a.open_file("a.txt".into());
    let first = a.id();
    arrive(&mut a, first, file("a.txt", 1), "a.txt", Load::Asked { made: false });
    a.open_file("link.txt".into());
    let second = a.id();
    arrive(&mut a, second, file("link.txt", 1), "link.txt", ASKED);
    assert_eq!((a.tabs.len(), a.id()), (1, first));
    assert!(a.modals.is_empty());
}

#[test]
fn two_names_asked_at_once_give_one_tab_whichever_arrives_first() {
    let mut a = app();
    a.open_file("a.txt".into());
    let first = a.id();
    a.open_file("link.txt".into());
    let second = a.id();
    arrive(&mut a, second, file("link.txt", 1), "link.txt", ASKED);
    arrive(&mut a, first, file("a.txt", 1), "a.txt", Load::Asked { made: false });
    // The tab that was there before is left empty rather than taken away.
    assert_eq!(a.tabs.len(), 2);
    assert_eq!(a.tabs.iter().filter(|t| t.buf.path.is_some()).count(), 1);
}

#[test]
fn a_file_system_without_identities_tells_nothing_apart() {
    let mut a = app();
    a.open_file("a.txt".into());
    let first = a.id();
    arrive(&mut a, first, file("a.txt", 0), "a.txt", Load::Asked { made: false });
    a.open_file("b.txt".into());
    let second = a.id();
    arrive(&mut a, second, file("b.txt", 0), "b.txt", ASKED);
    assert_eq!(a.tabs.len(), 2);
}

#[test]
fn failed_open_leaves_a_newer_message_intact() {
    let mut a = app();
    for (old, kept) in [
        (OPENING, ""),
        ("輸入未完成", "輸入未完成"),
        ("正在開啟…；別名提醒；輸入未完成", "別名提醒；輸入未完成"),
        ("正在開啟…稍後", "正在開啟…稍後"),
    ] {
        a.tab_mut().buf.message = old.into();
        a.open_ended(0, Err(io::ErrorKind::PermissionDenied.into()), path("refused"), 0, (0, 0), Load::Here);
        assert_eq!(a.tab().buf.message, kept);
    }
}

#[test]
fn an_alias_notice_outlives_a_concurrent_reload() {
    let _one = posted_alone();
    for failed in [true, false] {
        let mut a = app();
        let first = a.id();
        a.open_file("a.txt".into());
        arrive(&mut a, first, file("a.txt", 1), "a.txt", Load::Asked { made: false });
        a.open(first, path("a.txt"), true);
        a.open_file("link.txt".into());
        let second = a.id();
        assert_ne!(first, second);
        arrive(&mut a, second, file("link.txt", 1), "link.txt", ASKED);
        assert_eq!((a.tabs.len(), a.id()), (1, first));
        assert!(a.tab().buf.message.starts_with(OPENING));
        let result = if failed { Err(io::ErrorKind::PermissionDenied.into()) } else { file("a.txt", 1) };
        arrive(&mut a, first, result, "a.txt", Load::Here);
        assert!(!a.tab().buf.message.contains(OPENING));
        assert_eq!(a.tab().buf.message.matches("沒有另開頁籤").count(), 1);
        assert_eq!(a.tab().buf.path.as_ref(), Some(&path("a.txt")));
    }
}

#[test]
fn a_file_that_cannot_be_opened_leaves_no_tab() {
    let mut a = app();
    let first = a.id();
    a.tabs[0].buf.doc.edit(0, 0, b"mine", 0, EditKind::Single);
    a.open_file("gone.txt".into());
    let second = a.id();
    arrive(&mut a, second, Err(io::Error::other("no")), "gone.txt", ASKED);
    assert_eq!((a.tabs.len(), a.id()), (1, first));
    assert!(matches!(a.modals.pop_front(), Some(Modal { ask: Ask::Error(t), .. }) if t.contains("gone.txt")));
}

#[test]
fn a_tab_that_was_there_before_stays_after_a_failure() {
    let mut a = app();
    let first = a.id();
    a.open_file("gone.txt".into());
    arrive(&mut a, first, Err(io::Error::other("no")), "gone.txt", Load::Asked { made: false });
    assert_eq!((a.tabs.len(), a.id()), (1, first));
    assert!(a.tab().buf.is_blank());
}

#[test]
fn typing_in_the_waiting_tab_is_kept_and_the_file_gets_another() {
    let mut a = app();
    let first = a.id();
    a.open_file("a.txt".into());
    a.tabs[0].buf.doc.edit(0, 0, b"typed", 0, EditKind::Single);
    arrive(&mut a, first, file("a.txt", 1), "a.txt", Load::Asked { made: false });
    assert_eq!((a.tabs.len(), a.active), (2, 1));
    assert!(a.tabs[0].buf.doc.dirty() && a.tabs[0].buf.path.is_none());
    assert!(a.tabs[0].buf.message.is_empty());
    assert_eq!(a.tabs[1].buf.path, Some(path("a.txt")));
    assert!(a.modals.is_empty());
}

#[test]
fn input_in_the_last_slot_cannot_overflow_the_session_when_the_file_arrives() {
    use fastedit_core::session::{MAX_TABS, SPARE_TABS};
    let mut a = app();
    let first = a.id();
    a.tabs.resize_with(MAX_TABS - SPARE_TABS, Tab::new);
    a.open_file("last.txt".into());
    assert_eq!(a.tab().buf.wanted(), Some(&path("last.txt")));
    a.tab_mut().buf.doc.edit(0, 0, b"typed", 0, EditKind::Single);
    arrive(&mut a, first, file("last.txt", 9), "last.txt", Load::Asked { made: false });
    assert_eq!((a.tabs.len(), a.id()), (MAX_TABS - SPARE_TABS, first));
    let b = &a.tab().buf;
    assert!(b.doc.dirty() && b.path.is_none() && b.wanted().is_none());
    assert_eq!(b.doc.snapshot().read(0, 5, crate::view::UI).unwrap(), b"typed");
    assert!(a.modals.iter().any(|m| matches!(&m.ask, Ask::Error(t) if t.contains("最多同時開啟"))));
}

#[test]
fn moving_the_open_to_a_new_tab_keeps_newer_messages_and_composition() {
    for composing in [false, true] {
        let mut a = app();
        let first = a.id();
        a.open_file("arriving.txt".into());
        a.push(Cmd::Insert("typed".into(), EditKind::Typing));
        if composing {
            a.tab_mut().view.comp = Some((vec![0x3105], 1));
            a.tab_mut().buf.message = "newer".into();
        }
        arrive(&mut a, first, file("arriving.txt", 1), "arriving.txt", Load::Asked { made: false });
        assert_eq!(a.tabs.len(), 2);
        assert_eq!(a.active, if composing { 0 } else { 1 });
        assert_eq!(a.tabs[0].buf.message, if composing { "newer" } else { "" });
        assert_eq!(a.tabs[0].view.comp.is_some(), composing);
        assert_eq!(a.tabs[0].buf.doc.snapshot().read(0, 5, UI).unwrap(), b"typed");
    }
}

#[test]
fn a_reload_uses_the_position_chosen_while_the_file_was_opening() {
    let _one = posted_alone();
    let area = Area::new();
    let path = area.0.join("latest.txt");
    std::fs::write(&path, b"first\r\nsecond").unwrap();
    let mut a = app();
    a.open_file(path.clone());
    run_posted(&mut a, |a| a.tab().buf.state == State::Ready && a.tab().buf.digest.is_some());
    for (top, caret) in [(7, 9), (0, 0)] {
        let token = a.tab().buf.token;
        a.open(a.id(), path.clone(), true);
        assert!(a.tab().buf.wanted().is_some());
        let v = &mut a.tab_mut().view;
        (v.top, v.caret, v.anchor) = (top, caret, caret);
        run_posted(&mut a, |a| a.tab().buf.token != token && a.tab().buf.state == State::Ready);
        assert_eq!((a.tab().view.top, a.tab().view.caret), (top, caret));
    }
    watch::unwatch(a.id());
}

#[test]
fn a_reload_restores_the_row_and_an_editable_character_boundary() {
    let _one = posted_alone();
    let area = Area::new();
    let path = area.0.join("reload.txt");
    for (bytes, top, caret, expected) in [
        (&b"first\r\nsecond"[..], 7, 9, (7, 9)),
        (b"short", 7, 9, (0, 5)),
        ("a你x".as_bytes(), 0, 2, (0, 1)),
        (b"\xef\xbb\xbfx", 0, 1, (0, 3)),
        (b"a\r\nb", 0, 2, (0, 1)),
        (b"\xff\xfe\x3d\xd8\x00\xdeX\0", 0, 4, (0, 2)),
    ] {
        std::fs::write(&path, b"first\r\nsecond").unwrap();
        let mut a = app();
        a.open_file(path.clone());
        run_posted(&mut a, |a| a.tab().buf.digest.is_some());
        let t = a.tab_mut();
        let token = t.buf.token;
        (t.view.top, t.view.caret, t.view.anchor) = (top, caret, 0);
        std::fs::write(&path, bytes).unwrap();
        a.open(a.id(), path.clone(), true);
        run_posted(&mut a, |a| a.tab().buf.token != token && a.tab().buf.state == State::Ready);
        a.pump();
        let t = a.tab();
        assert_eq!((t.view.top, t.view.caret), expected, "{bytes:?}");
        assert_eq!(t.view.anchor, expected.1);
        assert!(!t.buf.doc.dirty() && t.view.queue.is_empty());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }
}

#[test]
fn reload_uses_the_final_encoding_before_typing_and_never_replays_the_old_position() {
    let _one = posted_alone();
    let area = Area::new();
    let path = area.0.join("late.txt");
    let prefix = 64 * 1024;
    let mut bytes = vec![b'x'; prefix];
    bytes.extend_from_slice(&[0xa4, 0x40, b'Z']);
    std::fs::write(&path, &bytes).unwrap();
    let mut a = app();
    let o = files::open(&path, repaint_later()).unwrap();
    assert!(o.guess && o.enc == Enc::Utf8);
    a.open_ended(0, Ok(o), path.clone(), 0, (0, prefix as u64 + 1), Load::Here);
    a.push(Cmd::Insert("K".into(), EditKind::Typing));
    assert!(a.tab().view.pending_edits());
    run_posted(&mut a, |a| a.tab().buf.state == State::Ready);
    assert!(!a.tab().view.reveal && !a.tab().view.reload_position);
    a.pump();
    let snap = a.tab().buf.doc.snapshot();
    assert_eq!(snap.enc, Enc::Big5);
    assert_eq!(snap.read(prefix as u64, snap.len(), UI).unwrap(), [b'K', 0xa4, 0x40, b'Z']);
    assert_eq!(a.tab().view.selection(), (prefix as u64 + 1, prefix as u64 + 1));
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

#[test]
fn new_navigation_and_composition_win_while_the_reload_is_scanning() {
    let _one = posted_alone();
    let area = Area::new();
    let path = area.0.join("move.txt");
    std::fs::write(&path, b"first\nsecond").unwrap();
    for selection in [None, Some(0), Some(2)] {
        let mut a = app();
        let o = files::open(&path, repaint_later()).unwrap();
        a.open_ended(0, Ok(o), path.clone(), 0, (6, 9), Load::Here);
        if let Some(n) = selection {
            a.push(Cmd::Select(n, n));
            // Painting the selection has consumed the reveal request.
            a.tab_mut().view.reveal = false;
            a.push(Cmd::Insert("K".into(), EditKind::Typing));
        } else {
            a.tab_mut().view.comp = Some((vec![0x3105], 1));
        }
        run_posted(&mut a, |a| a.tab().buf.state == State::Ready);
        let n = selection.unwrap_or(0);
        assert_eq!(a.tab().view.selection(), (n, n));
        assert_eq!(a.tab().view.comp.is_some(), selection.is_none());
        if selection.is_some() {
            a.pump();
            assert_eq!(a.tab().buf.doc.snapshot().read(n, n + 1, UI).unwrap(), b"K");
        }
    }
}

#[test]
fn a_stale_scan_cannot_consume_the_new_reload_position() {
    let mut a = app();
    let stale = Version::Content(a.tab().buf.token);
    a.tab_mut().view.reload_position = true;
    a.new_file(a.id());
    assert!(!a.tab().view.reload_position);
    a.tab_mut().view.reload_position = true;
    a.receive(a.id(), stale, |a, i| {
        a.finish_scan(i, Scan::Done { enc: Enc::Utf8, stray: false }, None, Reload::Unreadable);
    });
    assert!(a.tab().view.reload_position);
    assert_eq!(a.tab().buf.state, State::Ready);
}

#[test]
fn an_unreadable_reload_position_never_puts_queued_input_at_the_start() {
    let mut a = app();
    let o = file("document", 1).unwrap();
    a.tab_mut().reset(Document::new(Snapshot::from_source(o.source.clone(), o.enc)), o.source);
    a.tab_mut().buf.state = State::Loading;
    a.tab_mut().view.reload_position = true;
    a.push(Cmd::Insert("draft".into(), EditKind::Typing));
    a.finish_scan(0, Scan::Done { enc: Enc::Utf8, stray: false }, None, Reload::Unreadable);
    assert_eq!(a.tabs[0].buf.state, State::Incomplete);
    assert!(!a.tabs[0].view.reload_position);
    assert!(a.tabs[0].buf.message.contains("無法核對游標位置"));
    assert_eq!(a.tabs[0].buf.doc.snapshot().read(0, 9, UI).unwrap(), b"from disk");
    assert!(!a.tabs[0].buf.can_save());
    assert_eq!(a.tabs.len(), 2);
    assert_eq!(a.tab().buf.doc.snapshot().read(0, 5, UI).unwrap(), b"draft");
}

#[test]
fn real_alias_checks_return_to_the_right_tab_or_release_the_stale_result() {
    let _one = posted_alone();
    let area = Area::new();
    let (first, link) = (area.0.join("first"), area.0.join("link"));
    std::fs::write(&first, b"kept").unwrap();
    std::fs::hard_link(&first, &link).unwrap();
    for close in [false, true] {
        let mut a = app();
        a.open_file(first.clone());
        run_posted(&mut a, |a| a.tab().buf.digest.is_some());
        let original = a.id();
        a.new_tab();
        let second = a.id();
        let o = files::open(&link, repaint_later()).unwrap();
        let source = std::sync::Arc::downgrade(&o.source);
        a.open_ended(1, Ok(o), link.clone(), 0, (0, 0), ASKED);
        assert_eq!(a.tabs[1].buf.wanted(), Some(&link));
        if close {
            a.close_tab(second);
            assert!(a.at(second).is_none());
        }
        run_posted(&mut a, |_| source.upgrade().is_none());
        assert_eq!((a.tabs.len(), a.id()), (1, original));
        assert_eq!(a.tab().buf.message.contains("沒有另開頁籤"), !close);
        assert_eq!(a.tab().buf.doc.snapshot().read(0, 4, UI).unwrap(), b"kept");
    }
}

#[test]
fn failed_identification_and_scan_keep_the_actionable_failure_first() {
    let _one = posted_alone();
    let area = Area::new();
    let path = area.0.join("file.txt");
    std::fs::write(&path, b"sample").unwrap();
    let mut a = app();
    a.open_file(path.clone());
    run_posted(&mut a, |a| a.tab().buf.digest.is_some());
    a.new_tab();
    let o = files::open(&path, repaint_later()).unwrap();
    crate::resources::starved(|| a.open_ended(1, Ok(o), path, 0, (0, 0), ASKED));
    let b = &a.tabs[1].buf;
    assert!(b.wanted().is_none() && b.state == State::Incomplete && !b.can_save());
    assert!(b.message.find("F5").unwrap() < b.message.find("無法確認是否與").unwrap());
}

#[test]
fn a_result_for_a_closed_tab_is_dropped() {
    let mut a = app();
    a.open_file("a.txt".into());
    a.open_file("b.txt".into());
    let gone = a.id();
    let of = Version::Opening(a.tab().buf.opening);
    a.close_tab(gone);
    let ran = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let r = ran.clone();
    a.receive(gone, of, move |_, _| r.store(true, std::sync::atomic::Ordering::Relaxed));
    assert!(!ran.load(std::sync::atomic::Ordering::Relaxed) && a.tabs.len() == 1);
}

#[test]
fn another_spelling_of_a_path_goes_to_its_tab_without_asking_the_disk() {
    let mut a = app();
    a.open_file(r"C:\dir\a.txt".into());
    a.open_file(r"C:\dir\b.txt".into());
    a.open_file(r"c:/DIR/A.TXT".into());
    assert_eq!((a.tabs.len(), a.active, a.tabs[0].buf.opening), (2, 0, 1));
}

#[test]
fn a_second_file_differing_only_in_case_is_said_to_be_refused() {
    let _one = crate::window::posted_alone();
    let dir = std::env::current_dir().unwrap().join(format!("spelling-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (one, two) = (dir.join("one"), dir.join("two"));
    std::fs::write(&one, b"1").unwrap();
    std::fs::write(&two, b"2").unwrap();
    // The same file spelled otherwise, or one that cannot be asked about, is not.
    for other in [dir.join("ONE"), dir.join("missing")] {
        assert!(!Probe::new(&one, false).certainly_another(&Probe::new(&other, false)));
    }
    let mut a = app();
    let tab = a.id();
    // Two names that only a case-sensitive folder can hold are stood in for.
    a.tell_if_another(tab, Probe::new(&one, false), two, false);
    crate::window::run_posted(&mut a, |a| !a.modals.is_empty());
    assert!(matches!(&a.modals[0].ask, Ask::Error(why) if why.contains("大小寫")));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_identity_alone_does_not_merge_two_files() {
    // Another file with the same identity, or no answer from whoever has it.
    for (answer, told) in [(Some(false), false), (None, true), (Some(true), true)] {
        VERDICT.set(answer);
        let mut a = app();
        a.open_file("a.txt".into());
        let first = a.id();
        arrive(&mut a, first, file("a.txt", 1), "a.txt", Load::Asked { made: false });
        a.open_file("b.txt".into());
        let second = a.id();
        let before = RELEASED.get();
        arrive(&mut a, second, file("b.txt", 1), "b.txt", ASKED);
        assert_eq!(a.tabs.len(), if answer == Some(true) { 1 } else { 2 });
        assert_eq!(!a.tab().buf.message.is_empty(), told);
        assert!(a.tabs.iter().all(|t| t.buf.wanted().is_none()));
        // The file not taken in is let go away from the screen.
        assert_eq!(RELEASED.get() - before, (answer == Some(true)) as u32);
    }
    VERDICT.set(Some(true));
}

#[test]
fn several_failures_to_open_share_one_box() {
    let mut a = app();
    let names: Vec<String> = (0..12).map(|i| format!("gone{i:02}.txt")).collect();
    for name in &names {
        a.open_file(name.into());
    }
    // One more that never answers.
    a.open_file("stuck.txt".into());
    let tabs: Vec<u64> = a.tabs.iter().map(|t| t.id).collect();
    for (tab, name) in tabs.iter().zip(&names) {
        let of = Version::Opening(a.tabs[a.at(*tab).unwrap()].buf.opening);
        let name = name.clone();
        a.receive(*tab, of, move |a, i| a.open_ended(i, Err(io::Error::other("no")), path(&name), 0, (0, 0), ASKED));
    }
    assert_eq!(a.modals.len(), 1);
    // It waits a moment for the others, not for as long as they take.
    use fastedit_core::timing::GATHER;
    use std::time::Duration;
    assert!(matches!(a.question_after(None, Duration::ZERO), Err(Some(w)) if w == GATHER));
    let last = Duration::from_millis(1);
    assert!(matches!(a.question_after(None, GATHER - last), Err(Some(w)) if w == last));
    let Ok(Modal { ask: Ask::Error(t), .. }) = a.question_after(None, GATHER) else { panic!("the list") };
    assert!(t.contains("有 12 個") && t.contains("gone00.txt") && t.contains("gone09.txt"));
    assert!(!t.contains("gone10.txt") && t.contains("另有 2 個"));
    // What fails after that box has been shown starts a new list.
    a.open_failed("late.txt".into(), "no".into(), None);
    assert!(matches!(&a.modals[0].ask, Ask::Error(t) if t.contains("late.txt") && !t.contains("gone00")));
}

#[test]
fn opening_notices_keeps_an_undone_draft_and_its_redo() {
    let mut a = app();
    let draft = a.id();
    a.tab_mut().buf.doc.edit(0, 0, b"draft", 0, EditKind::Single);
    assert_eq!(a.tab_mut().buf.doc.undo(5), Some(0));
    a.show_builtin("notices", "text");
    assert_ne!(a.id(), draft);
    for name in ["file.save", "file.save_as"] {
        assert!(!(crate::commands::by_name(name).unwrap().enabled)(&a));
    }
    a.activate(draft);
    assert_eq!(a.tab_mut().buf.doc.redo(0), Some(5));
    assert_eq!(a.tab().buf.doc.snapshot().read(0, 5, crate::view::UI).unwrap(), b"draft");
}

#[test]
fn a_built_in_text_is_read_only_and_never_asks_to_be_saved() {
    use crate::edit::Cmd;
    let mut a = app();
    let blank = a.id();
    a.show_builtin("notices", "one\ntwo\n");
    assert_eq!((a.tabs.len(), a.id(), a.tab().name().as_str()), (1, blank, "notices"));
    assert_eq!((a.tab().view.selection(), a.tab().buf.doc.snapshot().len()), ((0, 0), 8));
    for c in [Cmd::Insert("x".into(), EditKind::Single), Cmd::Delete, Cmd::Backspace, Cmd::Undo, Cmd::SelectAll, Cmd::Delete, Cmd::Copy { cut: true }] {
        // Cutting all of it would otherwise go to the clipboard first and then remove it.
        a.push(c);
    }
    a.save(blank, None, false);
    a.save(blank, Some(path("copy.txt")), false);
    assert_eq!((a.tab().buf.doc.snapshot().len(), a.tab().buf.doc.dirty(), a.tab().buf.writing()), (8, false, false));
    assert!(a.tab().buf.path.is_none() && a.modals.is_empty() && !a.unsaved());
    assert!(!(crate::commands::by_name("encoding.read_big5").unwrap().enabled)(&a));
    // It keeps its tab: a new tab and an opened file go elsewhere, and asking again returns.
    a.new_tab();
    assert_eq!(a.tab().name(), "未命名 1");
    a.open_file("a.txt".into());
    a.show_builtin("notices", "one\ntwo\n");
    assert_eq!((a.tabs.len(), a.id()), (2, blank));
    // Closing asks nothing and keeps nothing to bring back.
    a.close_tab(blank);
    assert!(a.at(blank).is_none() && a.closed.is_empty() && a.modals.is_empty());
    a.show_builtin("notices", "again");
    assert_eq!(a.tabs.len(), 2);
    a.quit_asked();
    assert!(a.quit && a.modals.is_empty());
}

#[test]
fn reading_the_same_file_again_keeps_it_read_only_and_another_document_does_not() {
    let mut a = app();
    let tab = a.id();
    a.open_file("kept.txt".into());
    arrive(&mut a, tab, file("kept.txt", 1), "kept.txt", ASKED);
    a.tab_mut().buf.read_only = true;
    arrive(&mut a, tab, file("kept.txt", 1), "kept.txt", Load::Here);
    assert!(a.tab().buf.read_only);
    arrive(&mut a, tab, file("other.txt", 2), "other.txt", Load::Here);
    assert!(!a.tab().buf.read_only);
}
