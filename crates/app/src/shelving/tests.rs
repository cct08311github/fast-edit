use crate::app::{App, Ask};
use crate::files::SaveError;
use crate::opening::Load;
use crate::tab::{After, State};
use fastedit_core::shelf::{KEPT_DOC, KEPT_DOCS};
use fastedit_core::tabs::Which;
use fastedit_core::EditKind;
use windows::Win32::Foundation::HWND;

fn app() -> App {
    App::new(HWND::default(), 96.0).unwrap()
}
fn typed(a: &mut App, text: &str) {
    let t = a.tab_mut();
    let end = t.buf.doc.snapshot().len();
    t.buf.doc.edit(end, end, text.as_bytes(), end, EditKind::Single);
    (t.view.caret, t.view.anchor) = (end + 1, end + 1);
}
fn text(a: &App) -> Vec<u8> {
    let s = a.tab().buf.doc.snapshot();
    s.read(0, s.len(), crate::view::UI).unwrap()
}
/// Closes the tab on screen and gives up what was in it.
fn discard(a: &mut App) {
    let tab = a.id();
    a.close_tab(tab);
    if a.next_question(None).is_ok() {
        a.answer(|a| a.discard_then(tab, After::Close));
    }
    assert!(a.at(tab).is_none());
}

#[test]
fn closing_after_undo_waits_for_the_save_reply_and_keeps_the_visible_bytes() {
    use crate::edit::Cmd;
    use crate::files::interruption::before_reply;
    use crate::window::{posted_alone, run_posted};
    let _one = posted_alone();
    let area = crate::session::tests::Area::new();
    let path = area.0.join("before.txt");
    std::fs::write(&path, b"before").unwrap();
    let mut a = app();
    a.open_file(path.clone());
    run_posted(&mut a, |a| a.tab().buf.wanted().is_none() && a.tab().buf.state == State::Ready);
    let id = a.id();
    a.push(Cmd::Insert("change ".into(), EditKind::Single));
    before_reply(|| a.save(id, None, false));
    a.push(Cmd::Undo);
    assert_eq!(text(&a), b"before");
    assert!(a.tab().buf.writing() && !a.tab().buf.doc.dirty() && a.tab().buf.needs_backup());
    a.close_tab(id);
    assert!(a.at(id).is_some() && a.closed.is_empty());
    run_posted(&mut a, |a| !a.tab().buf.writing());
    assert!(a.tab().buf.doc.dirty());
    discard(&mut a);
    a.reopen();
    assert_eq!(text(&a), b"before");
    assert!(a.tab().buf.doc.dirty());
    assert_eq!(std::fs::read(&path).unwrap(), b"change before");
    crate::watch::unwatch(a.id());
}

#[test]
fn given_up_text_comes_back_unsaved_where_it_was() {
    let mut a = app();
    for s in ["one", "two", "three"] {
        if !a.tab().buf.is_blank() {
            a.new_tab();
        }
        typed(&mut a, s);
    }
    a.activate_at(1);
    a.set_color(4);
    discard(&mut a);
    assert_eq!(a.tabs.len(), 2);
    a.reopen();
    assert_eq!((a.tabs.len(), a.active, text(&a)), (3, 1, b"two".to_vec()));
    assert!(a.tab().buf.doc.dirty() && a.tab().buf.path.is_none() && a.tab().buf.state == State::Ready);
    assert_eq!((a.tab().mark.color, a.tab().view.caret, a.tab().buf.untitled), (4, 1, 2));
    // Nothing more to bring back.
    a.reopen();
    assert_eq!(a.tabs.len(), 3);
}

#[test]
fn several_closed_at_once_return_one_by_one_to_their_places() {
    let mut a = app();
    for s in ["a", "b", "c", "d"] {
        if !a.tab().buf.is_blank() {
            a.new_tab();
        }
        typed(&mut a, s);
    }
    a.toggle_pin(a.tabs[0].id);
    a.close(Which::All);
    while let Ok(m) = a.next_question(None) {
        a.answer(|a| a.discard_then(m.tab, After::Close));
    }
    assert_eq!(a.tabs.len(), 1);
    for _ in 0..3 {
        a.reopen();
    }
    let all: Vec<Vec<u8>> = (0..a.tabs.len()).map(|i| {
        let s = a.tabs[i].buf.doc.snapshot();
        s.read(0, s.len(), crate::view::UI).unwrap()
    }).collect();
    assert_eq!(all, [b"a", b"b", b"c", b"d"].map(|s| s.to_vec()));

    // The last one gone leaves an empty tab, which gives way again.
    a.toggle_pin(a.tabs[0].id);
    while a.tabs.iter().any(|t| t.buf.doc.dirty()) {
        a.activate_at(0);
        discard(&mut a);
    }
    assert!(a.tabs.len() == 1 && a.tab().buf.is_blank());
    a.reopen();
    assert_eq!((a.tabs.len(), text(&a)), (1, b"d".to_vec()));
}

#[test]
fn a_pinned_tab_returns_among_the_pinned() {
    let mut a = app();
    typed(&mut a, "x");
    a.new_tab();
    typed(&mut a, "y");
    let y = a.id();
    a.toggle_pin(y);
    discard(&mut a);
    a.reopen();
    assert!(a.active == 0 && a.tab().mark.pinned && a.pinned() == 1);
}

#[test]
fn a_file_that_changed_since_is_not_written_over() {
    let dir = crate::session::tests::test_root().join(format!("fastedit-reopen-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("a.txt");
    std::fs::write(&file, "theirs").unwrap();
    let was = crate::files::Stamp::of_path(&file).unwrap();
    let mut a = app();
    // As if opened, then edited.
    a.tab_mut().buf.path = Some(file.clone());
    a.tab_mut().buf.stamp = Some(was);
    typed(&mut a, "mine");
    discard(&mut a);
    assert_eq!(a.recent_files.files, [file.clone()]);
    // Someone else writes it while the tab is closed.
    std::fs::write(&file, "theirs, newer").unwrap();
    a.reopen();
    assert_eq!((a.tab().buf.path.as_ref(), a.tab().buf.stamp), (Some(&file), Some(was)));
    assert!(a.tab().buf.doc.dirty());
    let saved = crate::files::save(a.tab().buf.doc.snapshot(), &file, a.tab().buf.stamp.map(Into::into), false);
    assert!(matches!(saved, Err(SaveError::Changed)));
    assert_eq!(std::fs::read(&file).unwrap(), b"theirs, newer");

    // Already open elsewhere: the kept text must not claim the same file.
    let kept = a.id();
    a.close_tab(kept);
    a.next_question(None).ok().unwrap();
    a.answer(|a| a.discard_then(kept, After::Close));
    a.tab_mut().buf.path = Some(file.clone());
    a.reopen();
    assert!(a.tab().buf.path.is_none() && a.tab().buf.doc.dirty());
    assert_eq!(text(&a), b"mine");
    crate::watch::unwatch(kept);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_draft_does_not_claim_another_tabs_file_under_a_different_name() {
    let mut a = app();
    let stamp = crate::files::Stamp { len: 1, modified: 1, id: (3, 5), identity: None, encrypted: true };
    a.tab_mut().buf.path = Some(r"X:\letter.txt".into());
    a.tab_mut().buf.stamp = Some(stamp);
    typed(&mut a, "draft");
    discard(&mut a);
    a.tab_mut().buf.path = Some(r"\\server\share\letter.txt".into());
    a.tab_mut().buf.stamp = Some(stamp);
    a.reopen();
    assert_eq!(text(&a), b"draft");
    assert!(a.tab().buf.doc.dirty() && a.tab().buf.path.is_none());
    // Only the requirement to encrypt survives detaching from the file.
    let detached = fastedit_core::session::FileState { encrypted: stamp.encrypted, ..Default::default() };
    assert_eq!(a.tab().buf.stamp, Some(detached.into()));
}

#[test]
fn an_unreachable_file_still_allows_the_previous_draft_to_return() {
    let mut a = app();
    typed(&mut a, "older");
    discard(&mut a);
    a.tab_mut().buf.path = Some(r"X:\unavailable.txt".into());
    a.close_tab(a.id());
    crate::background::FAIL.set(true);
    a.reopen();
    crate::background::FAIL.set(false);
    a.reopen();
    assert_eq!(text(&a), b"older");
    assert!(!a.closed.is_empty());
}

#[test]
fn a_clean_file_is_asked_for_again_and_an_open_one_is_only_shown() {
    let mut a = app();
    a.tab_mut().buf.path = Some(r"X:\dir\a.txt".into());
    a.new_tab();
    let other = a.id();
    let first = a.tabs[0].id;
    a.close_tab(first);
    assert_eq!(a.tabs.len(), 1);
    // Opened again by other means: reopening only goes to it.
    a.tab_mut().buf.path = Some(r"x:\DIR\a.txt".into());
    a.new_tab();
    a.reopen();
    assert_eq!((a.tabs.len(), a.id()), (2, other));
    a.close_tab(other);
    crate::background::FAIL.set(true);
    a.reopen();
    crate::background::FAIL.set(false);
    // It could not be read: the tab made for it is gone and the failure is told.
    assert_eq!(a.tabs.len(), 1);
    assert!(a.modals.iter().any(|m| matches!(m.ask, Ask::Error(_))));
}

#[test]
fn recent_files_keep_their_usual_order_when_all_fit() {
    let _one = crate::window::posted_alone();
    let area = crate::session::tests::Area::new();
    let mut a = app();
    let names = ["old", "middle", "new"].map(|name| area.0.join(name));
    for name in &names {
        std::fs::write(name, "text").unwrap();
        a.recent_files.add(name);
    }
    a.open_all_recent();
    assert_eq!(a.tabs.len(), 3);
    assert_eq!(a.active, 2);
    for (t, name) in a.tabs.iter().zip(&names) {
        assert_eq!(t.buf.wanted(), Some(name));
    }
    crate::window::run_posted(&mut a, |a| a.tabs.iter().all(|t| t.buf.wanted().is_none() && t.buf.state == State::Ready));
    for t in &a.tabs {
        crate::watch::unwatch(t.id);
    }
    assert!(a.modals.is_empty());
}

#[test]
fn the_last_slot_goes_to_the_newest_recent_file_that_needs_it() {
    use fastedit_core::session::{MAX_TABS, SPARE_TABS};
    let _one = crate::window::posted_alone();
    for already_open in [false, true] {
        let area = crate::session::tests::Area::new();
        let mut a = app();
        let [old, middle, new] = ["old", "middle", "new"].map(|name| area.0.join(name));
        for name in [&old, &middle, &new] {
            std::fs::write(name, "text").unwrap();
            a.recent_files.add(name);
        }
        if already_open {
            a.tab_mut().buf.path = Some(new.clone());
        } else {
            typed(&mut a, "draft");
        }
        while a.tabs.len() < MAX_TABS - SPARE_TABS - 1 {
            a.add_tab();
        }
        a.open_all_recent();
        assert_eq!(a.tabs.len(), MAX_TABS - SPARE_TABS);
        assert_eq!(a.holder_path(&new), Some(a.id()));
        assert_eq!(a.holder_path(&middle).is_some(), already_open);
        assert!(a.holder_path(&old).is_none());
        assert!(matches!(&a.modals.front().unwrap().ask, Ask::Error(s) if s.contains("最多同時開啟")));
        assert_eq!(a.modals.len(), 1);
        crate::window::run_posted(&mut a, |a| a.tabs.iter().all(|t| t.buf.wanted().is_none() && t.buf.state == State::Ready));
        let opened = a.holder_path(if already_open { &middle } else { &new }).unwrap();
        crate::watch::unwatch(opened);
    }
}

#[test]
fn open_all_from_the_menu_uses_only_the_names_it_showed() {
    let _one = crate::window::posted_alone();
    let dir = crate::session::tests::Area::new();
    for menu in [true, false] {
        let mut a = app();
        let [old, newest, later] = ["old", "newest", "later"].map(|name| dir.0.join(name));
        for name in [&old, &newest, &later] {
            std::fs::write(name, name.file_name().unwrap().to_string_lossy().as_bytes()).unwrap();
            a.recent_files.add(name);
            if name == &newest {
                a.recent_shown = a.recent_files.files.clone();
            }
        }
        if menu {
            a.open_shown_recent();
        } else {
            a.open_all_recent();
        }
        assert_eq!(a.tab().buf.wanted(), Some(if menu { &newest } else { &later }));
        assert_eq!(a.tabs.len(), if menu { 2 } else { 3 });
        assert_eq!(a.holder_path(&later).is_some(), !menu);
        crate::window::run_posted(&mut a, |a| a.tabs.iter().all(|t| t.buf.wanted().is_none() && t.buf.state == State::Ready));
        assert_eq!(text(&a), if menu { b"newest".as_slice() } else { b"later" });
        for t in &a.tabs {
            crate::watch::unwatch(t.id);
        }
    }
}

#[test]
fn the_recent_list_opens_what_was_shown() {
    let mut a = app();
    a.open_recent(0);
    assert!(a.tab().buf.is_blank());
    a.recent_files.add(std::path::Path::new(r"X:\one.txt"));
    a.recent_shown = a.recent_files.files.clone();
    a.recent_files.add(std::path::Path::new(r"X:\two.txt"));
    crate::background::FAIL.set(true);
    a.open_recent(0);
    crate::background::FAIL.set(false);
    assert!(a.modals.iter().any(|m| matches!(&m.ask, Ask::Error(e) if e.contains("one.txt"))));
}

/// A tab with `n` bytes typed into it.
fn filled(a: &mut App, n: usize) -> u64 {
    if !a.tab().buf.is_blank() {
        a.new_tab();
    }
    typed(a, &"x".repeat(n));
    a.id()
}

#[test]
fn text_too_large_to_keep_is_said_not_passed_over() {
    let mut a = app();
    filled(&mut a, 3);
    let big = filled(&mut a, KEPT_DOC + 1);
    a.new_tab();
    typed(&mut a, "last");
    assert!(a.unrecoverable(big).unwrap().contains("16 MB"));
    assert_eq!(a.unrecoverable(a.id()), None);
    a.activate_at(0);
    discard(&mut a);
    a.activate(big);
    discard(&mut a);
    let tabs = a.tabs.len();
    a.reopen();
    assert_eq!(a.tabs.len(), tabs, "the older one must not take its place");
    assert!(matches!(a.modals.pop_back().map(|m| m.ask), Some(Ask::Error(t)) if t.contains("未命名 2")));
    a.reopen();
    assert_eq!(text(&a), b"xxx");
}

#[test]
fn a_tab_that_closing_many_would_push_out_is_told_beforehand() {
    let mut a = app();
    let ids: Vec<u64> = (0..KEPT_DOCS + 2).map(|_| filled(&mut a, 1)).collect();
    a.close(Which::All);
    let may: Vec<bool> = ids.iter().map(|&t| a.unrecoverable(t).is_some()).collect();
    assert_eq!(may, (0..ids.len()).map(|i| i >= KEPT_DOCS).collect::<Vec<_>>());
    let mut actual = super::Shelf::default();
    super::shelve(&mut actual, &a.tabs, &ids);
    for warned in may {
        let (_, content) = actual.pop().unwrap();
        assert_eq!(content, if warned { super::Content::Lost } else { super::Content::Kept(vec![b'x']) });
    }
    assert!(actual.is_empty());
    a.call_off();
    a.quit_asked();
    assert_eq!(a.unrecoverable(ids[KEPT_DOCS]), None);
}

#[test]
fn an_offline_drive_or_share_can_be_retried_but_a_missing_file_cannot() {
    for code in [15, 21, 53, 55, 67, 1167, 2, 3] {
        let mut a = app();
        shelve_file(&mut a, r"X:\missing.txt");
        let (g, _) = a.closed.pop().unwrap();
        let back = g.back(false, a.closed.generation());
        a.not_brought_back(0, g.path.as_ref().unwrap(), back, &std::io::Error::from_raw_os_error(code));
        assert_eq!(a.closed.is_empty(), code == 2, "{code}");
    }
}

#[test]
fn a_missing_folder_on_a_reachable_drive_does_not_hold_up_earlier_tabs() {
    let dir = crate::session::tests::Area::new();
    let path = dir.0.join("missing").join("missing.txt");
    let mut a = app();
    shelve_file(&mut a, path.to_str().unwrap());
    let (g, _) = a.closed.pop().unwrap();
    let back = g.back(false, a.closed.generation());
    let error = std::fs::File::open(&path).unwrap_err();
    assert_eq!(error.raw_os_error(), Some(3));
    let error = crate::watch::check_absence(&path, false, error);
    assert_eq!(crate::watch::error_code(&error), Some(3));
    a.not_brought_back(0, &path, back, &error);
    assert!(a.closed.is_empty());
}

#[test]
fn deleting_the_last_typed_byte_while_reopening_preserves_the_pending_entry() {
    let mut a = app();
    let path = r"X:\waiting.txt";
    shelve_file(&mut a, path);
    let (g, _) = a.closed.pop().unwrap();
    let back = g.back(true, a.closed.generation());
    a.tab_mut().buf.pending_back = Some(back);
    a.tab_mut().buf.pretend_opening(g.path.clone().unwrap(), false);
    typed(&mut a, "a");
    a.tab_mut().buf.doc.try_edit(0, 1, b"", 1, EditKind::Single).unwrap();
    assert!(a.tab().buf.doc.dirty() && a.tab().buf.doc.snapshot().is_empty());
    let id = a.id();
    super::shelve(&mut a.closed, &a.tabs, &[id]);
    let (remembered, content) = a.closed.pop().unwrap();
    assert_eq!(remembered.path, g.path);
    assert_eq!(content, fastedit_core::shelf::Content::Lost);
    a.closed.clear();
    super::shelve(&mut a.closed, &a.tabs, &[id]);
    assert!(a.closed.is_empty());
}

#[test]
fn a_file_that_cannot_be_read_again_stays_to_be_tried() {
    let mut a = app();
    a.tab_mut().buf.path = Some(r"X:\dir\a.txt".into());
    a.set_color(2);
    let tab = a.id();
    a.close_tab(tab);
    for _ in 0..2 {
        crate::background::FAIL.set(true);
        a.reopen();
        crate::background::FAIL.set(false);
        assert!(a.tabs.len() == 1 && !a.closed.is_empty());
    }
    // Certainly gone: kept, it would stand in the way of everything closed earlier.
    let (g, _) = a.closed.pop().unwrap();
    assert_eq!(g.mark.color, 2);
    let back = g.back(false, a.closed.generation());
    a.open_file(r"X:\dir\a.txt".into());
    let i = a.at(a.id()).unwrap();
    a.open_ended(i, Err(std::io::ErrorKind::NotFound.into()), r"X:\dir\a.txt".into(), 0, (0, 0), Load::Back(back));
    assert!(a.closed.is_empty());
}

#[test]
fn a_retry_reads_the_current_file_attribute_instead_of_the_closed_tabs_lock() {
    let _one = crate::window::posted_alone();
    for old in [false, true] {
        let d = crate::session::tests::Area::new();
        let path = d.0.join("flags.txt");
        std::fs::write(&path, b"ok").unwrap();
        let mut a = app();
        a.new_tab();
        a.tab_mut().buf.path = Some(path.clone());
        a.tab_mut().buf.locked = old;
        a.close_tab(a.id());
        crate::background::FAIL.set(true);
        a.reopen();
        crate::background::FAIL.set(false);
        assert!(!a.closed.is_empty());
        a.modals.clear();
        let (g, _) = a.closed.pop().unwrap();
        let back = g.back(false, a.closed.generation());
        let mut o = crate::files::open(&path, std::sync::Arc::new(|| {})).unwrap();
        o.readonly = !old;
        a.tab_mut().buf.pretend_opening(path.clone(), false);
        a.open_ended(a.active, Ok(o), path, 0, (0, 0), Load::Back(back));
        assert_eq!(a.tab().buf.locked, !old);
        assert!(a.closed.is_empty());
        crate::watch::unwatch(a.id());
    }
}

#[test]
fn a_late_reopen_that_no_longer_fits_is_retryable_without_losing_input() {
    use fastedit_core::session::{MAX_TABS, SPARE_TABS};
    let _one = crate::window::posted_alone();
    let d = crate::session::tests::Area::new();
    let path = d.0.join("waiting.txt");
    std::fs::write(&path, b"on disk").unwrap();
    let mut a = app();
    shelve_file(&mut a, path.to_str().unwrap());
    let (g, _) = a.closed.pop().unwrap();
    let back = g.back(false, a.closed.generation());
    let o = crate::files::open(&path, std::sync::Arc::new(|| {})).unwrap();
    a.tabs.resize_with(MAX_TABS - SPARE_TABS, crate::tab::Tab::new);
    a.tab_mut().buf.pretend_opening(path.clone(), false);
    a.tab_mut().buf.pending_back = Some(back);
    typed(&mut a, "mine");
    a.open_ended(a.active, Ok(o), path.clone(), 0, (0, 0), Load::Back(back));
    assert_eq!(text(&a), b"mine");
    assert_eq!(a.tabs.len(), MAX_TABS - SPARE_TABS);
    assert_eq!(a.closed.pop().unwrap().0.path, Some(path));
}

#[test]
fn a_file_brought_back_gets_its_caret_and_scroll_again() {
    let _one = crate::window::posted_alone();
    let dir = crate::session::tests::Area::new();
    let file = dir.0.join("a.txt");
    std::fs::write(&file, "one\ntwo\nthree\n").unwrap();
    let mut a = app();
    a.open_file(file.clone());
    crate::window::run_posted(&mut a, |a| a.tab().buf.wanted().is_none() && a.tab().buf.state == State::Ready);
    assert_eq!(text(&a), b"one\ntwo\nthree\n");
    let v = &mut a.tab_mut().view;
    (v.top, v.caret, v.anchor) = (4, 9, 5);
    let tab = a.id();
    a.close_tab(tab);
    a.reopen();
    let id = a.id();
    assert_eq!(a.tab().buf.wanted(), Some(&file));
    crate::window::run_posted(&mut a, |a| a.tab().buf.wanted().is_none() && a.tab().buf.state == State::Ready);
    assert_eq!(a.tab().buf.path.as_ref(), Some(&file));
    assert_eq!(text(&a), b"one\ntwo\nthree\n");
    let v = &a.tab().view;
    assert_eq!((a.id(), v.top, v.caret, v.anchor), (id, 4, 9, 5));
    crate::watch::unwatch(id);
}

#[test]
fn reopening_and_closing_while_waiting_preserves_the_position_and_lost_notice() {
    let _one = crate::window::posted_alone();
    let area = crate::session::tests::Area::new();
    let path = area.0.join("waiting.txt");
    std::fs::write(&path, b"unchanged").unwrap();
    let mut a = app();
    a.open_file(path.clone());
    crate::window::run_posted(&mut a, |a| a.tab().buf.digest.is_some());
    let stamp = a.tab().buf.stamp;
    let v = &mut a.tab_mut().view;
    (v.top, v.caret, v.anchor) = (0, 6, 2);
    a.close_tab(a.id());
    let (g, _) = a.closed.pop().unwrap();
    a.closed.push(g, fastedit_core::shelf::Content::Lost);
    a.reopen();
    assert_eq!(a.tab().buf.wanted(), Some(&path));
    a.close_tab(a.id());
    let (g, content) = a.closed.peek().unwrap();
    assert_eq!((g.stamp, g.top, g.caret, g.anchor), (stamp, 0, 6, 2));
    assert!(matches!(content, fastedit_core::shelf::Content::Lost));
    a.reopen();
    crate::window::run_posted(&mut a, |a| a.tab().buf.digest.is_some());
    assert!(a.tab().buf.message.contains("沒有保留"));
    crate::watch::unwatch(a.id());
}

#[test]
fn reopening_keeps_other_notices_alongside_every_reason_for_a_missing_position() {
    let mut a = app();
    let stamp = crate::files::Stamp { len: 20, modified: 1, id: (1, 2), identity: None, encrypted: false };
    for (lost, unaligned, reason) in [(true, false, "沒有保留"), (false, false, "與關閉時不同"), (false, true, "無法確認文字位置")] {
        a.tab_mut().buf.message = "檔案通知".into();
        a.restored(0, super::Back {
            local_only: false, top: 0, caret: 0, anchor: 0, stamp: Some(stamp), enc: fastedit_core::Enc::Utf8, unaligned, lost, generation: 0,
        });
        assert!(a.tab().buf.message.contains(reason) && a.tab().buf.message.contains("檔案通知"));
    }
}

#[test]
fn a_deferred_restore_bounds_offsets_against_the_file_not_the_placeholder() {
    let mut a = app();
    let stamp = crate::files::Stamp { len: 20, modified: 1, id: (1, 2), identity: None, encrypted: false };
    let b = &mut a.tab_mut().buf;
    b.stamp = Some(stamp);
    b.start = 3;
    b.parked = Some(crate::memory::Parked::First([1; 32]));
    let back = super::Back {
        local_only: false, top: 6, caret: 11, anchor: 8, stamp: Some(stamp), enc: fastedit_core::Enc::Utf8, unaligned: false, lost: false, generation: 0,
    };
    a.restored(0, back);
    let v = &a.tab().view;
    assert_eq!((v.top, v.caret, v.anchor), (6, 11, 8));
    a.restored(0, super::Back { top: 0, caret: 0, anchor: 0, ..back });
    let v = &a.tab().view;
    assert_eq!((v.top, v.caret, v.anchor), (0, 3, 3));
}

#[test]
fn clearing_needs_consent_only_if_there_is_still_text_to_lose() {
    let mut a = app();
    a.recent_files.add(std::path::Path::new(r"X:\one.txt"));
    assert!(a.forget_if_safe(false));
    filled(&mut a, 3);
    discard(&mut a);
    a.recent_files.add(std::path::Path::new(r"X:\two.txt"));
    a.recent_shown = a.recent_files.files.clone();
    assert!(a.closed.has_content());
    assert!(!a.forget_if_safe(false));
    assert!(a.closed.has_content());
    assert_eq!(a.recent_files.files, a.recent_shown);
    assert!(!a.recent_shown.is_empty());
    assert!(a.forget_if_safe(true));
    assert!(a.closed.is_empty() && a.recent_files.files.is_empty() && a.recent_shown.is_empty());
}

#[test]
fn clearing_the_lists_forgets_the_content_too() {
    let mut a = app();
    filled(&mut a, 3);
    discard(&mut a);
    a.recent_files.add(std::path::Path::new(r"X:\one.txt"));
    a.recent_shown = a.recent_files.files.clone();
    a.tab_mut().buf.path = Some(r"X:\pending.txt".into());
    a.close_tab(a.id());
    let (g, _) = a.closed.pop().unwrap();
    let back = g.back(false, a.closed.generation());
    a.forget();
    a.not_brought_back(0, g.path.as_ref().unwrap(), back, &std::io::ErrorKind::TimedOut.into());
    assert!(a.closed.is_empty() && a.recent_files.files.is_empty() && a.recent_shown.is_empty());
}

#[test]
fn reopening_aligns_positions_when_the_bytes_changed_behind_the_same_stamp() {
    let _one = crate::window::posted_alone();
    let path = crate::session::tests::test_root()
        .join(format!("fe-align-{}.txt", crate::files::unique()));
    std::fs::write(&path, "abcdef\n").unwrap();
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    a.open_file(path.clone());
    crate::window::run_posted(&mut a, |a| a.tab().buf.wanted().is_none() && a.tab().buf.state == State::Ready);
    (a.tab_mut().view.caret, a.tab_mut().view.anchor) = (1, 1);
    a.close_tab(a.id());
    let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
    std::fs::write(&path, "中文\n").unwrap();
    std::fs::OpenOptions::new().write(true).open(&path).unwrap().set_modified(modified).unwrap();
    a.reopen();
    crate::window::run_posted(&mut a, |a| a.tab().buf.wanted().is_none() && a.tab().buf.state == State::Ready);
    assert_eq!((a.tab().view.caret, a.tab().view.anchor), (0, 0));
    crate::watch::unwatch(a.id());
    let _ = std::fs::remove_file(path);
}

/// Takes `bytes` of the room for paths, without any file.
fn filler(a: &mut App, bytes: usize) {
    let id = a.add_tab();
    let i = a.at(id).unwrap();
    a.tabs[i].buf.path = Some(format!(r"C:\{}", "f".repeat(bytes)).into());
}

/// Closes a tab that had a file of this name.
fn shelve_file(a: &mut App, path: &str) {
    a.new_tab();
    a.tab_mut().buf.path = Some(path.into());
    let tab = a.id();
    a.close_tab(tab);
    assert!(a.at(tab).is_none());
}

#[test]
fn going_to_an_open_tab_takes_no_room() {
    let mut a = app();
    a.recent_files.on = false;
    typed(&mut a, "first");
    let path = r"C:\there\open.txt";
    shelve_file(&mut a, path);
    a.new_tab();
    a.tab_mut().buf.path = Some(path.into());
    let held = a.id();
    filler(&mut a, fastedit_core::session::MAX_BYTES);
    a.modals.clear();
    a.reopen();
    assert!(a.id() == held && a.modals.is_empty() && a.closed.is_empty());
}

#[test]
fn a_pristine_tab_reserves_one_entry_at_the_exact_reopen_limit() {
    use fastedit_core::session::{fits, MAX_BYTES, SPARE_TABS};
    let mut limit = MAX_BYTES;
    while !fits(SPARE_TABS + 1, limit) {
        limit -= 1;
    }
    for extra in [0, 1] {
        let mut a = app();
        a.recent_files.set_on(false);
        let path = format!(r"C:\{}", "x".repeat(limit + extra - 3));
        // Bring back an in-memory draft. No synthetic oversized name is opened.
        a.tab_mut().buf.path = Some(path.into());
        typed(&mut a, "kept");
        discard(&mut a);
        assert!(a.pristine() && !a.closed.is_empty());
        a.reopen();
        if extra == 0 {
            assert!(a.closed.is_empty() && a.modals.is_empty());
            assert_eq!(text(&a), b"kept");
        } else {
            assert!(a.pristine() && !a.closed.is_empty());
            assert!(matches!(&a.modals.front().unwrap().ask, Ask::Error(why) if why.contains("最多同時開啟")));
        }
    }
}

#[test]
fn a_long_name_is_counted_before_it_is_brought_back() {
    let mut a = app();
    a.recent_files.on = false;
    typed(&mut a, "first");
    let path = format!(r"C:\{}", "p".repeat(30_000));
    shelve_file(&mut a, &path);
    filler(&mut a, fastedit_core::session::MAX_BYTES - 30_000);
    a.modals.clear();
    let tabs = a.tabs.len();
    a.reopen();
    assert_eq!((a.tabs.len(), a.modals.len()), (tabs, 1));
    assert!(!a.closed.is_empty());
}

#[test]
fn failed_header_alignment_never_restores_a_byte_inside_a_character() {
    use crate::files;
    use fastedit_core::{Document, Enc, Snapshot, Source};
    use std::sync::Arc;
    let d = crate::session::tests::Area::new();
    let path = d.0.join("short.txt");
    let text = "中文";
    std::fs::write(&path, text).unwrap();
    let mut opened = files::open(&path, Arc::new(|| {})).unwrap();
    let file = std::fs::File::open(&path).unwrap();
    opened.source = Source::from_pinned(&path, file, opened.stamp.len, Arc::new(|| {}));
    std::fs::write(&path, b"").unwrap();
    let back = super::Back {
        local_only: false, top: 1, caret: 2, anchor: 4, stamp: Some(opened.stamp),
        enc: opened.enc, unaligned: false, lost: false, generation: 0,
    };
    let mut a = app();
    let b = &mut a.tab_mut().buf;
    b.stamp = Some(opened.stamp);
    b.message = "檔案通知".into();
    b.source = Source::from_bytes(text.as_bytes().to_vec(), Enc::Utf8);
    b.doc = Document::new(Snapshot::from_source(b.source.clone(), Enc::Utf8));
    assert_eq!(opened.enc, Enc::Utf8);
    a.restored(0, back.aligned(&opened));
    let v = &a.tab().view;
    assert_eq!((v.top, v.caret, v.anchor), (0, 0, 0));
    assert!(a.tab().buf.message.starts_with("檔案通知") && a.tab().buf.message.contains("位置沒有還原"));
}

#[test]
fn a_taken_name_or_a_long_id_detaches_the_draft_but_not_its_protection() {
    use fastedit_core::session::FileState;
    let d = crate::session::tests::Area::new();
    for same_name in [false, true] {
        for (encrypted, inherited) in [(false, false), (true, false), (false, true)] {
            let mut a = app();
            let path = d.0.join("first.txt");
            let stamp = crate::files::Stamp {
                id: (0, 0), identity: Some((2, [3; 16])), len: 12, modified: 34, encrypted,
            };
            let b = &mut a.tab_mut().buf;
            b.path = Some(path.clone());
            b.stamp = Some(stamp);
            b.digest = Some([8; 32]);
            b.confirm_original = true;
            b.local_only = true;
            if inherited {
                b.protection.require();
            }
            typed(&mut a, "draft");
            a.tab_mut().buf.locked = true;
            discard(&mut a);
            let holder = &mut a.tab_mut().buf;
            holder.path = Some(if same_name { path } else { d.0.join("alias.txt") });
            holder.stamp = (!same_name).then_some(stamp);
            a.reopen();
            assert_eq!(text(&a), b"draft");
            let b = &a.tab().buf;
            assert!(b.path.is_none() && b.doc.dirty() && b.digest.is_none());
            assert!(!b.local_only && !b.confirm_original && !b.locked);
            let protection = FileState { encrypted: true, ..Default::default() };
            assert_eq!(b.stamp.map(FileState::from), (encrypted || inherited).then_some(protection));
        }
    }
}

#[test]
fn temporary_tabs_and_unread_drafts_take_no_space_from_a_close_round() {
    let mut a = app();
    let ids: Vec<_> = (0..KEPT_DOCS + 3).map(|_| filled(&mut a, 1)).collect();
    a.tabs[0].buf.temporary = true;
    a.tabs[1].buf.parked = Some(crate::memory::Parked::Draft([1; 16]));
    a.close(Which::All);
    assert!(a.round.is_some());
    assert!(a.unrecoverable(ids[0]).is_some());
    assert!(a.unrecoverable(ids[1]).unwrap().contains("草稿"));
    assert!(a.unrecoverable(ids[KEPT_DOCS + 1]).is_none());
    assert!(a.unrecoverable(ids[KEPT_DOCS + 2]).is_some());
    let mut actual = fastedit_core::shelf::Shelf::default();
    super::shelve(&mut actual, &a.tabs, &ids);
    for _ in 0..KEPT_DOCS {
        assert!(matches!(actual.pop(), Some((_, fastedit_core::shelf::Content::Kept(_)))));
    }
    assert!(matches!(actual.pop(), Some((_, fastedit_core::shelf::Content::Lost))));
    assert!(actual.is_empty());
}

#[test]
fn two_unpaired_surrogates_do_not_make_the_same_closed_file_name() {
    use std::os::windows::ffi::OsStringExt;
    let d = crate::session::tests::Area::new();
    let name = |u| d.0.join(std::ffi::OsString::from_wide(&[0x61, u, 0x62]));
    for (was, now) in [(0xd800, 0xd801), (0xd801, 0xd800), (0xd800, 0xd800)] {
        let mut a = app();
        a.tab_mut().buf.path = Some(name(was));
        typed(&mut a, "draft");
        discard(&mut a);
        a.tab_mut().buf.path = Some(name(now));
        a.reopen();
        assert_eq!(a.tab().buf.path, (was != now).then(|| name(was)));
        assert_eq!(text(&a), b"draft");
    }
}
