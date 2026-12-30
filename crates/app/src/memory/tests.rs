use super::*;
use crate::window::{posted_alone, run_posted};
use fastedit_core::EditKind;
use std::path::PathBuf;
use windows::Win32::Foundation::HWND;

struct TestFile(PathBuf);
impl TestFile {
    fn new(bytes: &[u8]) -> Self {
        use std::io::Write;
        let path = crate::session::tests::test_root().join(format!("fe-park-{}-{}.txt", std::process::id(), Tab::new().id));
        let mut f = std::fs::File::create_new(&path).unwrap();
        f.write_all(bytes).unwrap();
        Self(path)
    }

    fn open(&self) -> App {
        let mut a = App::new(HWND::default(), 96.0).unwrap();
        a.open_file(self.0.clone());
        run_posted(&mut a, |a| a.tab().buf.digest.is_some());
        assert_eq!(a.tab().buf.state, State::Ready);
        a
    }
}
impl Drop for TestFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[test]
fn reload_keeps_bytes_selection_encoding_and_pending_input() {
    let _one = posted_alone();
    let bytes = b"\xef\xbb\xbfab\r\nc\xff";
    let f = TestFile::new(bytes);
    let mut a = f.open();
    let first = a.id();
    let token = a.tab().buf.token;
    let enc = a.tab().buf.doc.snapshot().enc;
    a.tab_mut().view.caret = 5;
    a.tab_mut().view.anchor = 4;
    a.tab_mut().view.x = 42.;
    a.trim_to(0);
    assert!(a.tab().buf.parked.is_none());
    a.tab_mut().buf.open_notice("無法確認別名");
    a.new_tab();
    a.trim_to(0);
    assert!(matches!(a.tabs[0].buf.parked, Some(Parked::Verified(_))));
    assert!(a.tabs[0].buf.source.is_empty());
    assert!(!a.tabs[0].buf.can_save());
    assert!(!a.tabs[0].is(Version::Content(token)));
    a.activate(first);
    assert!(a.tab().buf.wanted().is_some());
    a.push(Cmd::Insert("K".into(), EditKind::Typing));
    assert!(a.tab().view.pending_edits());
    run_posted(&mut a, |a| a.tab().buf.parked.is_none());
    let t = a.tab();
    assert_eq!((t.view.caret, t.view.anchor, t.view.x), (5, 4, 42.));
    assert_eq!(t.buf.doc.snapshot().enc, enc);
    assert_eq!(t.buf.message.matches("無法確認別名").count(), 1);
    assert!(!t.buf.message.contains("正在重讀"));
    assert_eq!(t.buf.doc.snapshot().read(0, bytes.len() as u64, Access::Cached).unwrap(), bytes);
    a.pump();
    assert!(a.tab().buf.doc.dirty());
    assert_eq!(a.tab().buf.doc.snapshot().read(0, bytes.len() as u64, Access::Cached).unwrap(), b"\xef\xbb\xbfaK\r\nc\xff");
    assert_eq!(std::fs::read(&f.0).unwrap(), bytes);
    watch::unwatch(first);
}

#[test]
fn same_size_and_timestamp_are_not_enough_and_input_survives() {
    let _one = posted_alone();
    let f = TestFile::new(b"known");
    let mut a = f.open();
    let first = a.id();
    a.new_tab();
    a.trim_to(0);
    std::fs::write(&f.0, b"other").unwrap();
    // Simulate a replacement which also passes every metadata check.
    a.tabs[0].buf.stamp = Some(Stamp::of_path(&f.0).unwrap());
    a.activate(first);
    a.push(Cmd::Insert("保留\r\n".into(), EditKind::Single));
    a.push(Cmd::Delete);
    run_posted(&mut a, |a| a.tabs[0].buf.wanted().is_none());
    let b = &a.tabs[0].buf;
    assert!(b.parked.is_some() && !b.can_save() && b.message.contains("內容已變更"));
    assert!(b.doc.snapshot().is_empty());
    assert_eq!(a.tabs.len(), 3);
    let d = &a.tab().buf.doc;
    assert!(d.dirty() && a.tab().buf.path.is_none());
    assert_eq!(d.snapshot().read(0, d.snapshot().len(), Access::Cached).unwrap(), "保留\r\n".as_bytes());
    assert_eq!(std::fs::read(&f.0).unwrap(), b"other");
}

#[test]
fn never_reclaim_uncertain_unsaved_or_redoable_bytes() {
    let _one = posted_alone();
    let f = TestFile::new(b"test");
    let mut a = f.open();
    a.new_tab();
    let id = a.tabs[0].id;
    let digest = a.tabs[0].buf.digest.take();
    a.trim_to(0);
    assert!(a.tabs[0].buf.parked.is_none());
    a.tabs[0].buf.digest = digest;
    a.tabs[0].buf.pretend_writing(None);
    a.trim_to(0);
    assert!(a.tabs[0].buf.parked.is_none());
    a.tabs[0].buf.pretend_idle();
    a.tabs[0].buf.external = Some("已變更");
    a.trim_to(0);
    assert!(a.tabs[0].buf.parked.is_none());
    a.tabs[0].buf.external = None;
    a.tabs[0].view.queue.push_back(Cmd::Delete);
    a.trim_to(0);
    assert!(a.tabs[0].buf.parked.is_none());
    a.tabs[0].view.queue.clear();
    a.tabs[0].buf.doc.edit(0, 0, b"text", 0, EditKind::Single);
    a.trim_to(0);
    assert!(a.tabs[0].buf.parked.is_none());
    assert!(a.tabs[0].buf.doc.undo(4).is_some());
    a.trim_to(0);
    assert!(a.tabs[0].buf.parked.is_none());
    assert!(a.tabs[0].buf.doc.redo(0).is_some());
    watch::unwatch(id);
}

#[test]
fn an_unwatched_file_and_an_edited_file_do_not_evict_another_small_file() {
    let _one = posted_alone();
    let f = TestFile::new(b"original");
    let other = TestFile::new(b"another");
    let mut a = f.open();
    let first = a.id();
    a.open_file(other.0.clone());
    run_posted(&mut a, |a| a.tabs.len() == 2 && a.tab().buf.digest.is_some());
    let second = a.id();
    a.new_tab();
    let b = &a.tabs[0].buf;
    let (token, stamp) = (b.token, b.stamp.unwrap());
    let group = format!(r"unwatched-{first}\file");
    crate::resources::starved(|| assert!(!watch::watch(first, token, group.into(), stamp, false)));
    assert!(watch::unavailable(first, token));
    std::fs::write(&f.0, b"external").unwrap();
    a.trim_to(7);
    assert!(a.tabs.iter().all(|t| t.buf.parked.is_none()));
    assert_eq!(a.tabs[0].buf.doc.snapshot().read(0, 8, Access::Cached).unwrap(), b"original");
    watch::unwatch(first);
    a.tabs[0].buf.doc.edit(0, 0, b"new", 0, EditKind::Single);
    a.trim_to(7);
    assert!(a.tabs.iter().all(|t| t.buf.parked.is_none()));
    a.trim_to(6);
    assert!(a.tabs[0].buf.parked.is_none());
    assert!(matches!(a.tabs[1].buf.parked, Some(Parked::Verified(_))));
    assert_eq!(a.tabs[1].id, second);
    assert_eq!(a.tabs[0].buf.doc.snapshot().read(0, 11, Access::Cached).unwrap(), b"neworiginal");
}

#[test]
fn an_unconfirmed_target_never_becomes_the_only_copy() {
    let _one = posted_alone();
    let f = TestFile::new(b"original");
    let mut a = f.open();
    let tab = a.id();
    a.new_tab();
    std::fs::write(&f.0, b"external").unwrap();
    let b = &mut a.tabs[0].buf;
    b.stamp = Some(Stamp::of_path(&f.0).unwrap());
    b.confirm_original = true;
    a.trim_to(0);
    assert!(a.tabs[0].buf.parked.is_none());
    assert_eq!(a.tabs[0].buf.doc.snapshot().read(0, 8, Access::Cached).unwrap(), b"original");
    watch::unwatch(tab);
}

#[test]
fn failure_to_start_never_makes_a_placeholder_writable() {
    let _one = posted_alone();
    let f = TestFile::new(b"test");
    let mut a = f.open();
    let first = a.id();
    a.new_tab();
    a.trim_to(0);
    background::FAIL.set(true);
    a.activate(first);
    background::FAIL.set(false);
    assert!(a.tab().buf.parked.is_some());
    assert!(a.tab().buf.wanted().is_none() && !a.tab().buf.can_save());
    assert!(a.tab().buf.message.contains("F5"));
    assert!(a.tab().buf.message.contains("無法確認與原檔相同"));
    assert!(!a.tab().buf.message.contains("正在重讀"));
    a.push(Cmd::Insert("draft".into(), EditKind::Single));
    assert!(a.tab().buf.doc.dirty());
    a.activate(first);
    run_posted(&mut a, |a| a.tab().buf.parked.is_none());
    assert!(a.tab().buf.can_save());
    assert_eq!(a.tab().buf.doc.snapshot().len(), 4);
    watch::unwatch(first);
}

#[test]
fn typing_during_manual_reload_of_a_parked_tab_never_gets_stuck() {
    let _one = posted_alone();
    for ok in [true, false] {
        let f = TestFile::new(b"source");
        let mut a = f.open();
        let first = a.id();
        a.new_tab();
        a.trim_to(0);
        a.tabs[0].buf.stamp.as_mut().unwrap().encrypted = true;
        a.activate(first);
        // As if F5 superseded the automatic read and the user typed while it ran.
        a.tab_mut().buf.opening += 1;
        a.push(Cmd::Insert("kept".into(), EditKind::Typing));
        let result = if ok { files::open(&f.0, repaint_later()) } else { Err(io::ErrorKind::NotFound.into()) };
        a.open_ended(0, result, f.0.clone(), 0, (0, 0), crate::opening::Load::Here);
        assert!(a.tabs[0].buf.parked.is_some() && a.tabs[0].buf.wanted().is_none());
        assert!(!a.tabs[0].view.pending_edits());
        assert!(a.tab().buf.doc.dirty() && a.tab().buf.stamp.unwrap().encrypted);
        assert_eq!(a.tab().buf.doc.snapshot().read(0, 4, Access::Cached).unwrap(), b"kept");
        assert_eq!(std::fs::read(&f.0).unwrap(), b"source");
    }
}

#[test]
fn closing_the_source_of_a_temporary_file_does_not_lose_its_bytes() {
    let _one = posted_alone();
    let area = crate::session::tests::Area::new();
    let path = area.0.join("temporary.txt");
    std::fs::write(&path, b"kept").unwrap();
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    a.open_requested(path.clone(), crate::instance::Destination { temporary: true, ..Default::default() });
    run_posted(&mut a, |a| a.tab().buf.digest.is_some());
    let (id, token) = (a.id(), a.tab().buf.token);
    a.new_tab();
    a.trim_to(0);
    assert!(a.tabs[0].buf.parked.is_none() && watch::registered(id, token, &path));
    std::fs::remove_file(&path).unwrap();
    a.activate(id);
    assert_eq!(a.tab().buf.token, token);
    assert!(a.tab().buf.wanted().is_none() && a.tab().buf.temporary_file());
    assert!(a.recent_files.files.is_empty() && a.tab().session_entry().unwrap().is_none());
    assert_eq!(a.tab().buf.doc.snapshot().read(0, 4, Access::Cached).unwrap(), b"kept");
}

#[test]
fn a_deferred_first_scan_rechecks_the_header_and_detects_the_final_encoding() {
    let _one = posted_alone();
    let mut bytes = vec![b'x'; 64 * 1024];
    bytes.extend_from_slice(&[0xa4, 0x40, b'Z']);
    let f = TestFile::new(&bytes);
    for temporary in [false, true] {
        let mut a = App::new(HWND::default(), 96.0).unwrap();
        let first = a.id();
        let o = files::open(&f.0, repaint_later()).unwrap();
        assert!(o.guess && o.enc == Enc::Utf8);
        let head = o.head_hash.unwrap();
        a.tab_mut().buf.destination.temporary = temporary;
        a.new_tab();
        // Reserve the budget with an unrelated foreground read in progress.
        let busy = &mut a.tab_mut().buf;
        busy.parked = Some(Parked::First([0; 32]));
        busy.pretend_opening(f.0.with_extension("busy"), false);
        busy.stamp = Some(Stamp { len: RESIDENT_LIMIT, ..o.stamp });
        a.open_ended(0, Ok(o), f.0.clone(), 0, (0, 0), crate::opening::Load::Asked { made: false });
        assert_eq!(a.tabs[0].buf.parked, (!temporary).then_some(Parked::First(head)));
        a.tabs[0].buf.open_notice("無法確認是否為同一個檔案");
        a.tab_mut().buf.pretend_arrived();
        a.activate(first);
        run_posted(&mut a, |a| a.tab().buf.state == State::Ready);
        let b = &a.tab().buf;
        assert!(b.wanted().is_none() && b.parked.is_none());
        assert_eq!(b.temporary, temporary);
        assert_eq!(b.message.matches("無法確認是否為同一個檔案").count(), 1);
        assert_eq!(b.doc.snapshot().enc, Enc::Big5);
        assert_eq!(b.digest, Some(sha256(&bytes).unwrap()));
        assert_eq!(b.doc.snapshot().read(0, bytes.len() as u64, Access::Cached).unwrap(), bytes);
    }
}

#[test]
fn a_resumed_scan_keeps_watch_failure_and_encoding_notices_together() {
    let _one = posted_alone();
    for (enc, stray, expected) in [
        (Enc::Utf8, true, "無法辨識的位元組"),
        (Enc::Big5, false, "已改用"),
    ] {
        let mut a = App::new(HWND::default(), 96.0).unwrap();
        let f = TestFile::new(b"text");
        let mut o = files::open(&f.0, repaint_later()).unwrap();
        // No worker can start for this unique group. Never probe this path.
        o.path = format!(r"unused-{}\file", a.id()).into();
        crate::resources::starved(|| a.resumed(0, Ok((o, Scan::Done { enc, stray }, None))));
        let b = &a.tab().buf;
        assert!(watch::unavailable(a.id(), b.token));
        assert!(b.message.find("無法監看").unwrap() < b.message.find(expected).unwrap());
    }
}

#[test]
fn a_deferred_header_cannot_be_swapped_even_with_the_same_metadata() {
    let f = TestFile::new(b"\xef\xbb\xbftext");
    let first = files::open(&f.0, repaint_later()).unwrap();
    let why = Parked::First(first.head_hash.unwrap());
    std::fs::write(&f.0, b"newtext").unwrap();
    let stamp = Stamp::of_path(&f.0).unwrap();
    let result = checked(&f.0, stamp, why, first.enc, &AtomicBool::new(false), false);
    assert!(matches!(result, Err(e) if e.to_string().contains("開頭已變更")));
}

#[test]
fn deferred_checks_cover_the_last_byte_read_beyond_the_encoding_sample() {
    let mut bytes = vec![b'x'; fastedit_core::source::PAGE + 1];
    let f = TestFile::new(&bytes);
    let first = files::open(&f.0, repaint_later()).unwrap();
    let why = Parked::First(first.head_hash.unwrap());
    bytes[fastedit_core::source::PAGE - 1] = b'y';
    std::fs::write(&f.0, &bytes).unwrap();
    // Even if the stamp is indistinguishable, the full first page was observed.
    let stamp = Stamp::of_path(&f.0).unwrap();
    let result = checked(&f.0, stamp, why, first.enc, &AtomicBool::new(false), false);
    assert!(matches!(result, Err(e) if e.to_string().contains("開頭已變更")));
}

#[test]
fn incomplete_scans_keep_queued_typing_private_and_block_writes_until_reload() {
    let _one = posted_alone();
    let f = TestFile::new(b"original");
    let mut a = f.open();
    let first = a.id();
    let b = &mut a.tab_mut().buf;
    // Simulate a temporary encrypted source while the result is in flight.
    b.state = State::Loading;
    b.temporary = true;
    b.stamp.as_mut().unwrap().encrypted = true;
    a.push(Cmd::Insert("甲".into(), EditKind::Single));
    a.push(Cmd::Delete);
    a.push(Cmd::Insert("乙".into(), EditKind::Single));
    assert!(a.tab().view.pending_edits());
    a.scanned(0, Scan::Failed, None);
    assert_eq!(a.tabs.len(), 2);
    assert_ne!(a.id(), first);
    let d = &a.tab().buf;
    assert!(d.temporary && d.stamp.unwrap().encrypted && d.path.is_none() && d.doc.dirty());
    assert_eq!(d.doc.snapshot().read(0, 6, Access::Cached).unwrap(), "甲乙".as_bytes());
    assert!(a.tab().session_entry().unwrap().is_none());
    a.activate(first);
    // Even with a complete index, no command may turn an unverified
    // source into a copy that the user can save over the original.
    assert!(!a.tab().buf.can_save() && !a.can_manage_file());
    a.make_copy(first);
    a.save(first, Some(f.0.with_extension("copy")), true);
    a.push(Cmd::Delete);
    let t = a.tab();
    assert_eq!(t.buf.state, State::Incomplete);
    assert!(!t.buf.writing() && !t.buf.doc.dirty() && !t.view.pending_edits());
    assert!(!t.buf.copy_asked && a.modals.is_empty());
    assert_eq!(std::fs::read(&f.0).unwrap(), b"original");
    a.leave(first, crate::tab::After::Open(f.0.clone()));
    run_posted(&mut a, |a| a.tab().buf.state == State::Ready);
    assert_eq!(a.id(), first);
    assert!(a.tab().buf.can_save());
    assert_eq!(a.tab().buf.doc.snapshot().read(0, 8, Access::Cached).unwrap(), b"original");
    watch::unwatch(first);
}

#[test]
fn incomplete_open_without_a_scan_worker_rescues_later_typing() {
    let _one = posted_alone();
    let f = TestFile::new(b"text");
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    let o = files::open(&f.0, repaint_later()).unwrap();
    let first = a.id();
    let revision = a.tab().buf.doc.revision();
    background::FAIL.set(true);
    a.open_ended(0, Ok(o), f.0.clone(), revision, (0, 0), crate::opening::Load::Here);
    background::FAIL.set(false);
    assert_eq!(a.tab().buf.state, State::Incomplete);
    assert!(!a.tab().buf.can_save());
    assert_eq!(a.tab().session_entry().unwrap().unwrap().enc, None);
    a.push(Cmd::Insert("kept".into(), EditKind::Typing));
    assert_ne!(a.id(), first);
    assert!(a.tab().buf.doc.dirty() && !a.tab().buf.temporary);
    assert_eq!(a.tab().buf.doc.snapshot().read(0, 4, Access::Cached).unwrap(), b"kept");
    assert_eq!(std::fs::read(&f.0).unwrap(), b"text");
    watch::unwatch(first);
}

#[test]
fn an_explicit_move_or_edit_during_counting_retires_the_original_destination() {
    let _one = posted_alone();
    let f = TestFile::new(b"one\ntwo\nthree");
    for change in 0..4 {
        let mut a = f.open();
        assert_eq!(a.tab().buf.doc.snapshot().newlines(), None);
        a.request_position(0, Some((3, 2)));
        match change {
            0 => a.push(Cmd::Select(1, 2)),
            1 => a.push(Cmd::Insert("X".into(), EditKind::Single)),
            // A view change that did not go through App::push.
            2 => a.tab_mut().view.top = 4,
            _ => a.tab_mut().buf.doc.edit(0, 0, b"Y", 0, EditKind::Single),
        }
        let v = &a.tab().view;
        let here = (v.top, v.caret, v.anchor);
        a.position_if_ready(0);
        assert!(a.tab().buf.destination.at.is_none());
        run_posted(&mut a, |a| a.tab().buf.doc.snapshot().newlines().is_some());
        let v = &a.tab().view;
        assert_eq!((v.top, v.caret, v.anchor), here);
        assert!(a.tab().buf.location_pending.is_none());
        watch::unwatch(a.id());
    }
}

#[test]
fn a_revision_change_after_dispatch_cannot_leave_a_jump_for_later() {
    let _one = posted_alone();
    let f = TestFile::new(b"one\ntwo\nthree");
    let mut a = f.open();
    run_posted(&mut a, |a| a.tab().buf.doc.snapshot().newlines().is_some());
    a.request_position(0, Some((3, 2)));
    assert!(a.tab().buf.location_pending.is_some());
    a.tab_mut().buf.doc.edit(0, 0, b"Y", 0, EditKind::Single);
    run_posted(&mut a, |a| a.tab().buf.location_pending.is_none());
    assert_eq!(a.tab().view.caret, 0);
    assert!(a.tab().buf.destination.at.is_none());
    watch::unwatch(a.id());
}

#[test]
fn repeated_readiness_does_not_resubmit_or_consume_a_newer_position() {
    let _one = posted_alone();
    let f = TestFile::new(b"first\nsecond\nthird");
    let mut a = f.open();
    a.request_position(0, Some((2, 3)));
    // The scan produced the digest. Its line counts still have to reach the
    // document via lines_counted, which dispatches the waiting position.
    assert_eq!(a.tab().buf.doc.snapshot().newlines(), None);
    assert_eq!(a.tab().buf.destination.at, Some((2, 3)));
    assert!(a.tab().buf.location_pending.is_none());
    run_posted(&mut a, |a| a.tab().buf.doc.snapshot().newlines().is_some());
    assert_eq!(a.tab().buf.doc.snapshot().newlines(), Some(2));
    let pending = a.tab().buf.location_pending.expect("counting starts the waiting request");
    // A duplicate dispatch would fail here and clear the pending request.
    crate::resources::starved(|| a.position_if_ready(0));
    assert_eq!(a.tab().buf.destination.at, Some((2, 3)));
    assert_eq!(a.tab().buf.location_pending, Some(pending));
    a.request_position(0, Some((3, 2)));
    assert_eq!(a.tab().buf.destination.at, Some((3, 2)));
    assert!(a.tab().buf.location_pending.is_some());
    assert_ne!(a.tab().buf.location_pending, Some(pending));
    run_posted(&mut a, |a| a.tab().buf.destination.at.is_none());
    assert_eq!(a.tab().view.selection(), (14, 14));
    assert!(a.tab().buf.location_pending.is_none());
    crate::resources::starved(|| a.request_position(0, Some((1, 1))));
    assert!(a.tab().buf.destination.at.is_none() && a.tab().buf.location_pending.is_none());
    assert_eq!(a.tab().view.caret, 14);
}

#[test]
fn a_parked_request_retries_its_position_but_a_recoded_one_drops_it() {
    let _one = posted_alone();
    let f = TestFile::new("一二三\n4".as_bytes());
    let mut a = f.open();
    let first = a.id();
    a.request_position(0, Some((2, 1)));
    a.new_tab();
    a.trim_to(0);
    assert!(matches!(a.tabs[0].buf.parked, Some(Parked::Verified(_))));
    assert_eq!(a.tabs[0].buf.destination.at, Some((2, 1)));
    a.activate(first);
    run_posted(&mut a, |a| a.tab().buf.destination.at.is_none());
    assert_eq!(a.tab().view.caret, 10);
    a.request_position(0, Some((1, 2)));
    a.tab_mut().set_encoding(Enc::Big5);
    assert_eq!(a.tab().buf.doc.snapshot().enc, Enc::Big5);
    run_posted(&mut a, |a| a.tab().buf.destination.at.is_none());
    assert_eq!(a.tab().view.caret, 10);
    watch::unwatch(first);
}

#[test]
fn late_encoding_detection_does_not_reorder_queued_typing() {
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    a.tab_mut().buf.state = State::Loading;
    a.push(Cmd::Insert("A".into(), EditKind::Typing));
    assert!(a.tab().view.pending_edits());
    a.scanned(0, Scan::Done { enc: Enc::Big5, stray: false }, None);
    a.pump();
    a.push(Cmd::Insert("B".into(), EditKind::Typing));
    assert_eq!(a.tab().buf.doc.snapshot().read(0, 2, Access::Cached).unwrap(), b"AB");
    assert_eq!(a.tab().view.caret, 2);
}

#[test]
fn system_digest_covers_the_whole_binary_input() {
    assert_eq!(sha256(b"").unwrap(), [
        0xe3, 0xb0, 0xc4, 0x42, 0x98, 0xfc, 0x1c, 0x14, 0x9a, 0xfb, 0xf4, 0xc8, 0x99, 0x6f, 0xb9, 0x24,
        0x27, 0xae, 0x41, 0xe4, 0x64, 0x9b, 0x93, 0x4c, 0xa4, 0x95, 0x99, 0x1b, 0x78, 0x52, 0xb8, 0x55,
    ]);
    assert_eq!(
        sha256(b"abc").unwrap(),
        [
            0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d, 0xae, 0x22, 0x23, 0xb0, 0x03, 0x61, 0xa3,
            0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10, 0xff, 0x61, 0xf2, 0x00, 0x15, 0xad,
        ]
    );
    assert_ne!(sha256(b"a\0b").unwrap(), sha256(b"a\0c").unwrap());
}

#[test]
fn a_digest_covers_every_block_of_a_large_input() {
    let bytes: Vec<u8> = (0..(2 << 20) + 5).map(|i: u32| (i % 251) as u8).collect();
    let expected = [0x00, 0x44, 0x05, 0x5b, 0x55, 0xbf, 0xc0, 0x9c, 0x69, 0x30, 0xac, 0x1b, 0x80, 0x58, 0xf7, 0x4a, 0x52, 0x0b, 0x41, 0x01, 0x93, 0xa8, 0x3b, 0x86, 0x19, 0x91, 0x13, 0x04, 0x32, 0x53, 0x77, 0xa6];
    assert_eq!(sha256(&bytes).unwrap(), expected);
    let mut split = Fingerprint::new().unwrap();
    for part in bytes.chunks((1 << 20) + 1) {
        split.update(part).unwrap();
    }
    assert_eq!(split.finish().unwrap(), expected);
}

#[test]
fn a_near_limit_resident_chunk_is_fingerprinted_through_its_last_byte() {
    let mut bytes = vec![b'x'; SMALL_FILE as usize - 1];
    *bytes.last_mut().unwrap() = b'y';
    let expected = sha256(&bytes).unwrap();
    let source = Source::from_bytes(bytes, Enc::Utf8);
    assert_eq!(source.chunk(0, Access::Cached).unwrap().len() as u64, source.len());
    assert_eq!(fingerprint(&source), Some(expected));
}

#[test]
#[allow(clippy::mem_replace_option_with_some, clippy::mem_replace_option_with_none)]
fn only_a_clean_checked_unused_file_is_reclaimable() {
    let _one = posted_alone();
    let f = TestFile::new(b"test");
    let mut a = f.open();
    let id = a.id();
    assert!(a.tabs[0].reclaimable());
    macro_rules! held {
        ($field:ident, $value:expr) => {{
            let was = std::mem::replace(&mut a.tabs[0].buf.$field, $value);
            assert!(!a.tabs[0].reclaimable(), stringify!($field));
            a.tabs[0].buf.$field = was;
        }};
    }
    held!(parked, Some(Parked::Session(None)));
    held!(path, None);
    held!(stamp, None);
    held!(fixed, Some("built in"));
    held!(temporary, true);
    a.tabs[0].buf.pretend_opening(f.0.clone(), false);
    assert!(!a.tabs[0].reclaimable(), "wanted");
    a.tabs[0].buf.pretend_arrived();
    held!(after, Some(crate::tab::After::Close));
    a.tabs[0].buf.pretend_writing(None);
    assert!(!a.tabs[0].reclaimable(), "writing");
    a.tabs[0].buf.pretend_idle();
    a.tabs[0].buf.pretend_comparing();
    assert!(!a.tabs[0].reclaimable(), "comparing");
    a.tabs[0].buf.pretend_checked();
    held!(confirm_original, true);
    held!(external, Some("changed"));
    a.tabs[0].view.queue.push_back(Cmd::Delete);
    assert!(!a.tabs[0].reclaimable());
    a.tabs[0].view.queue.clear();
    assert!(a.tabs[0].reclaimable());
    a.tabs[0].buf.doc.edit(0, 0, b"x", 0, EditKind::Single);
    assert!(!a.tabs[0].reclaimable());
    // Saved but edited: clean, yet not the bytes first read.
    let revision = a.tabs[0].buf.doc.revision();
    a.tabs[0].buf.doc.saved(revision);
    assert!(!a.tabs[0].reclaimable());
    watch::unwatch(id);
}

#[test]
fn rescuing_keeps_the_failure_and_adds_the_paste_that_was_lost() {
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    let t = a.tab_mut();
    t.buf.message = "讀取失敗".into();
    t.view.queue.push_back(Cmd::Paste(std::sync::Arc::new(vec![0xd800])));
    a.rescue_typing(0);
    assert_eq!(a.tab().buf.message, "讀取失敗；剪貼簿文字含有不成對的代理字元，沒有貼上");
}

#[test]
fn incomplete_pastes_keep_valid_input_and_show_any_loss_in_both_tabs() {
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    let original = a.id();
    let t = a.tab_mut();
    t.buf.state = State::Incomplete;
    t.buf.protection.require();
    t.buf.message = "讀取失敗".into();
    t.view.queue.push_back(Cmd::Insert("前".into(), EditKind::Single));
    for unit in [0xd800, 0xdc00] {
        t.view.queue.push_back(Cmd::Paste(std::sync::Arc::new(vec![unit])));
    }
    let units = "後\r\n😀\0略過".encode_utf16().collect();
    a.push(Cmd::Paste(std::sync::Arc::new(units)));
    assert_eq!(a.tabs.len(), 2);
    assert_ne!(a.id(), original);
    let expected = "前後\r\n😀";
    let t = a.tab();
    assert_eq!(t.view.caret, expected.len() as u64);
    assert_eq!(t.view.anchor, t.view.caret);
    assert_eq!(t.buf.doc.snapshot().read(0, t.view.caret, Access::Cached).unwrap(), expected.as_bytes());
    assert!(t.buf.doc.dirty() && t.buf.doc.has_history() && t.buf.path.is_none());
    assert!(t.buf.message.contains("尚未寫入磁碟") && a.tabs[0].buf.message.starts_with("讀取失敗"));
    for tab in &a.tabs {
        assert_eq!(tab.buf.message.matches("沒有貼上").count(), 1);
        assert!(!tab.view.pending_edits());
    }
    assert!(t.buf.stamp.is_some_and(|s| s.encrypted && s.len == 0 && s.id == (0, 0) && s.identity.is_none()));
    assert!(!a.tabs[0].buf.doc.dirty());
}

#[test]
fn a_rescue_without_an_undo_step_keeps_the_exact_unsaved_utf8() {
    let input = "甲\r\n乙😀";
    let (doc, source) = rescue_snapshot(input.to_owned());
    assert!(doc.dirty() && !doc.has_history());
    assert_eq!(source.len(), input.len() as u64);
    assert_eq!(doc.snapshot().read(0, source.len(), Access::Cached).unwrap(), input.as_bytes());
}

#[test]
fn requesting_exit_defers_the_card_switch_until_cancelled() {
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    let quiet = std::time::Duration::MAX;
    assert!(a.may_switch_card(quiet, false));
    a.quit = true;
    assert!(!a.may_switch_card(quiet, false));
    a.push(Cmd::Insert("保留".into(), EditKind::Single));
    assert!(!a.may_quit());
    assert!(!a.quit && a.may_switch_card(quiet, false));
}
