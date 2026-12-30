//! Results and answers that arrive late: after their tab is gone, has moved on, or is
//! no longer the one on screen.
use super::*;
use crate::app::Modal;
use crate::files::Opened;
use crate::edit::Cmd;
use crate::opening::Load;
use crate::view::UI;
use fastedit_core::EditKind;
use windows::Win32::Foundation::HWND;

/// Two tabs with something typed into each; the second is on screen.
fn two() -> (App, u64, u64) {
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    let second = a.add_tab();
    a.activate(second);
    for (i, text) in [b"first", b"other"].iter().enumerate() {
        a.tabs[i].buf.doc.edit(0, 0, *text, 0, EditKind::Single);
    }
    let (first, other) = (a.tabs[0].id, a.tabs[1].id);
    (a, first, other)
}
fn content(a: &App, tab: u64) -> Vec<u8> {
    let s = a.tabs[a.at(tab).unwrap()].buf.doc.snapshot();
    s.read(0, s.len(), UI).unwrap()
}
fn untouched(a: &App, tab: u64) {
    let t = &a.tabs[a.at(tab).unwrap()];
    assert_eq!(content(a, tab), b"other");
    assert!(t.buf.doc.dirty() && !t.buf.writing());
    assert!(t.buf.after.is_none() && t.buf.path.is_none() && t.buf.message.is_empty());
}
fn ran(a: &mut App, tab: u64, of: Version) -> bool {
    let ran = Arc::new(AtomicBool::new(false));
    let r = ran.clone();
    a.receive(tab, of, move |_, _| r.store(true, Ordering::Relaxed));
    ran.load(Ordering::Relaxed)
}
fn asked(a: &mut App) -> Modal {
    let m = a.modals.pop_front().expect("a question");
    assert!(a.modals.is_empty());
    m
}
const STAMP: Stamp = Stamp { len: 0, modified: 0, id: (0, 0), identity: None, encrypted: false };

#[test]
fn closing_cancels_both_the_document_and_its_line_count() {
    let mut tab = Tab::new();
    let stop = Arc::new(AtomicBool::new(false));
    let cancel = tab.buf.cancel.clone();
    tab.buf.counting = Counting::Running(stop.clone(), tab.buf.doc.revision());
    tab.buf.close();
    assert!(stop.load(Ordering::Relaxed));
    assert!(cancel.load(Ordering::Relaxed));
}

#[test]
fn a_failed_private_copy_cancels_the_save_and_reports_the_original_error_once() {
    for same in [false, true] {
        let (mut a, first, other) = two();
        a.close_tab(first);
        assert!(matches!(asked(&mut a).ask, Ask::Dirty(After::Close)));
        let b = &mut a.tabs[0].buf;
        b.after = Some(After::Close);
        b.state = State::Copying;
        b.pretend_copy_first("target".into(), false);
        a.copy_ended(0, Err(io::Error::other("copy failure")), same);
        assert!(matches!(asked(&mut a).ask, Ask::Error(why) if why.contains("copy failure")));
        let b = &a.tabs[0].buf;
        assert!(!b.writing() && b.saving_to().is_none() && !b.copy_waits());
        assert!(b.after.is_none() && a.round.is_none() && b.doc.dirty());
        assert_eq!(b.state, State::ReadOnly);
        assert_eq!(content(&a, first), b"first");
        untouched(&a, other);
    }
}

#[test]
fn a_blocked_answer_cannot_reload_after_the_save_or_cancel_another_operation() {
    for save in [true, false] {
        for input in [true, false] {
            let (mut a, first, other) = two();
            let path = PathBuf::from("sample");
            let request = After::Open(path.clone());
            a.leave(first, request.clone());
            assert!(matches!(asked(&mut a).ask, Ask::Dirty(After::Open(_))));
            if !input {
                a.tabs[0].buf.pretend_writing(None);
            }
            if input {
                a.tabs[0].view.comp = Some((vec![0x3105], 1));
            }
            let answer = |a: &mut App| if save {
                a.save_then(first, request.clone())
            } else {
                a.discard_then(first, request.clone())
            };
            answer(&mut a);
            assert!(a.tabs[0].buf.after.is_none());
            a.tabs[0].buf.after = Some(After::Close);
            answer(&mut a);
            assert!(matches!(a.tabs[0].buf.after, Some(After::Close)));
            a.tabs[0].buf.after = Some(After::Open("later".into()));
            answer(&mut a);
            assert!(matches!(&a.tabs[0].buf.after, Some(After::Open(p)) if p == Path::new("later")));
            a.tabs[0].buf.after = None;
            if !input {
                let b = &a.tabs[0].buf;
                let (id, token, opening) = (b.doc.revision(), b.token, b.opening);
                a.save_ended(0, Ok(STAMP.into()), path, false, id, token);
                assert_eq!(a.tabs[0].buf.opening, opening);
                assert!(a.tabs[0].buf.wanted().is_none());
            }
            assert_eq!(content(&a, first), b"first");
            untouched(&a, other);
        }
    }
}

#[test]
fn a_different_spelling_keeps_local_checks_but_does_not_extend_owner_consent() {
    let (mut a, first, _) = two();
    let old = PathBuf::from(r"C:\Dir\Name");
    let new = PathBuf::from(r"c:/dir/name");
    let b = &mut a.tabs[0].buf;
    b.path = Some(old.clone());
    b.local_only = true;
    b.pretend_opening(new.clone(), false);
    b.owner_consent = Some((old, files::OwnerSid::example()));
    assert!(b.local_only_for(&new));
    assert!(b.owner_approval(b.path.as_deref().unwrap()).is_some());
    assert!(b.owner_approval(&new).is_none());
    assert!(b.owner_approval(Path::new("C:/Dir/Name")).is_none());
    b.pretend_arrived();
    let (id, token) = (b.doc.revision(), b.token);
    a.save_ended(0, Ok(STAMP.into()), new.clone(), false, id, token);
    let b = &a.tabs[0].buf;
    assert!(b.local_only && b.owner_consent.is_none());
    assert!(watch::registered(first, token, &new));
    a.save_ended(0, Ok(STAMP.into()), "different".into(), false, id, token);
    assert!(!a.tabs[0].buf.local_only);
}

#[test]
fn a_stale_or_blocked_save_answer_cannot_reload_after_a_later_save() {
    for state in [State::Ready, State::Incomplete] {
        let mut a = App::new(HWND::default(), 96.0).unwrap();
        let tab = a.id();
        a.push(Cmd::Insert("draft".into(), EditKind::Single));
        if state == State::Ready {
            a.save_all();
            assert!(matches!(asked(&mut a).ask, Ask::SaveAs));
            a.push(Cmd::Insert("!".into(), EditKind::Single));
            assert!(!a.save_answer_is_current(tab));
        }
        let after = After::Open("old.txt".into());
        a.leave(tab, after.clone());
        assert!(matches!(asked(&mut a).ask, Ask::Dirty(After::Open(_))));
        a.tab_mut().buf.state = state;
        a.save_then(tab, after);
        assert!(a.tab().buf.after.is_none() && !a.tab().buf.writing());
        a.continue_saves();
        a.tab_mut().buf.state = State::Ready;
        let b = &a.tab().buf;
        let (id, token, opening) = (b.doc.revision(), b.token, b.opening);
        a.save_ended(0, Ok(STAMP.into()), "new.txt".into(), false, id, token);
        assert!(a.tab().buf.wanted().is_none() && a.tab().buf.opening == opening);
        watch::unwatch(tab);
    }
}

#[test]
fn cancelling_one_save_does_not_stop_another_tabs_close() {
    for comparing in [false, true] {
        let (mut a, first, other) = two();
        a.close_tab(other);
        assert!(a.being_asked(other));
        a.tabs[0].buf.after = Some(After::Close);
        if comparing {
            let b = &mut a.tabs[0].buf;
            b.pretend_comparing();
            b.pretend_compare_first(None);
            b.doc.edit(0, 0, b"!", 0, EditKind::Single);
            a.compared(0, true);
        } else {
            a.tabs[0].view.queue.push_back(Cmd::Insert("!".into(), EditKind::Single));
            a.save(first, None, false);
        }
        assert!(a.tabs[0].buf.after.is_none() && !a.tabs[0].buf.writing());
        assert!(a.round.as_ref().unwrap().plan.covers(other));
        let m = asked(&mut a);
        assert_eq!(m.tab, other);
        assert!(a.present(m.tab, &m.ask));
        a.discard_then(other, After::Close);
        assert_eq!(a.tabs.len(), 1);
        assert_eq!(a.id(), first);
    }
}

#[test]
fn an_unverified_paged_original_becomes_editable_before_overwrite_is_offered() {
    let _one = crate::window::posted_alone();
    let area = crate::session::tests::Area::new();
    let path = area.0.join("original.txt");
    std::fs::write(&path, b"original").unwrap();
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    let id = a.id();
    let t = a.tab_mut();
    let source = Source::from_bytes(b"original".to_vec(), Enc::Utf8);
    t.reset(Document::new(Snapshot::from_source(source.clone(), Enc::Utf8)), source);
    t.buf.path = Some(path.clone());
    t.buf.stamp = Some(Stamp::of_path(&path).unwrap());
    t.buf.state = State::ReadOnly;
    t.buf.confirm_original = true;
    a.save(id, None, false);
    assert!(a.tab().buf.state == State::Copying && a.tab().buf.writing());
    crate::window::run_posted(&mut a, |a| !a.tab().buf.writing());
    assert_eq!(a.tab().buf.state, State::Ready);
    let Ask::SaveChanged(request) = asked(&mut a).ask else { panic!("missing confirmation") };
    assert_eq!(std::fs::read(&path).unwrap(), b"original");
    std::fs::write(&path, b"unrelated bytes").unwrap();
    a.replace_named_file(id, *request);
    crate::window::run_posted(&mut a, |a| !a.tab().buf.writing());
    assert!(matches!(asked(&mut a).ask, Ask::Error(_)));
    assert_eq!(std::fs::read(path).unwrap(), b"unrelated bytes");
    assert!(a.tab().buf.confirm_original);
}

#[test]
fn a_copy_never_takes_an_existing_name_and_explains_what_to_do() {
    let _one = crate::window::posted_alone();
    let area = crate::session::tests::Area::new();
    let to = area.0.join("copy.txt");
    std::fs::write(&to, b"already here").unwrap();
    let (mut a, first, other) = two();
    a.save(first, Some(to.clone()), true);
    crate::window::run_posted(&mut a, |a| !a.tabs[0].buf.writing());
    let m = asked(&mut a);
    assert_eq!(m.tab, first);
    assert!(matches!(m.ask, Ask::Error(why) if why.contains("換一個名稱")));
    assert_eq!(std::fs::read(to).unwrap(), b"already here");
    assert!(a.tabs[0].buf.doc.dirty() && a.tabs[0].buf.path.is_none());
    untouched(&a, other);
}

#[test]
fn rechecking_a_different_save_as_name_uses_the_scope_of_that_name() {
    let _one = crate::window::posted_alone();
    let area = crate::session::tests::Area::new();
    let old = area.0.join("old.txt");
    let new = area.0.join("new.txt");
    std::fs::write(&old, b"old").unwrap();
    std::fs::write(&new, b"new").unwrap();
    let (mut a, _, _) = two();
    let b = &mut a.tabs[0].buf;
    b.local_only = true;
    b.path = Some(old.clone());
    assert!(b.restrict_destination(&old));
    assert!(!b.restrict_destination(&new));
    let version = Version::Revision(b.token, b.doc.revision());
    a.changed_target(0, new.clone(), version, a.recent_files.generation());
    crate::window::run_posted(&mut a, |a| !a.tabs[0].buf.writing());
    let Ask::SaveChanged(request) = asked(&mut a).ask else { panic!() };
    assert_eq!(request.original, Some(old));
    assert_eq!(request.path, new);
    assert!(a.tabs[0].buf.local_only);
}

#[test]
#[cfg(panic = "unwind")]
fn an_interrupted_writer_releases_waiters_and_leaves_the_selected_revision_unsaved() {
    let _one = crate::window::posted_alone();
    for copy in [false, true] {
        let (mut a, first, other) = two();
        let b = &mut a.tabs[0].buf;
        let op = b.pretend_saving("selected.txt".into(), copy);
        b.after = Some(After::Close);
        let job = SaveAttempt { tab: first, op };
        job.start(|| panic!("interrupted test writer")).unwrap();
        crate::window::run_posted(&mut a, |a| !a.tabs[0].buf.writing());
        assert!(a.tabs[0].buf.after.is_none() && a.tabs[0].buf.saving_to().is_none());
        assert!(a.tabs[0].buf.doc.dirty());
        assert_eq!(content(&a, first), b"first");
        assert!(matches!(asked(&mut a).ask, Ask::Error(why) if why.contains("無法確認") && !why.contains("interrupted")));
        untouched(&a, other);
    }
}

#[test]
fn a_dirty_unready_original_is_never_written_or_replaced_by_a_local_copy() {
    let _one = crate::window::posted_alone();
    let dir = crate::session::tests::Area::new();
    let path = dir.0.join("original.txt");
    std::fs::write(&path, b"original").unwrap();
    for state in [State::Loading, State::Copying, State::ReadOnly, State::Incomplete] {
        let (mut a, first, other) = two();
        let b = &mut a.tabs[0].buf;
        b.path = Some(path.clone());
        b.stamp = Some(Stamp::of_path(&path).unwrap());
        b.state = state;
        b.confirm_original = true;
        b.after = Some(After::Open("later.txt".into()));
        a.save(first, None, false);
        let b = &a.tabs[0].buf;
        assert!(!b.writing() && b.after.is_none() && !b.copy_waits());
        assert!(b.message.contains("未寫入") && b.doc.dirty());
        assert_eq!(content(&a, first), b"first");
        assert_eq!(std::fs::read(&path).unwrap(), b"original");
        untouched(&a, other);
    }
}

#[test]
fn copy_confirmation_requires_two_matching_stamps() {
    assert!(same_original(Some(STAMP), Some(STAMP)));
    assert!(!same_original(None, None));
    assert!(!same_original(None, Some(STAMP)));
    assert!(!same_original(Some(STAMP), None));
    assert!(!same_original(Some(STAMP), Some(Stamp { len: 1, ..STAMP })));
}

#[test]
#[cfg(panic = "unwind")]
fn an_interrupted_copy_or_probe_releases_its_reservation_for_retry() {
    for copy in [true, false] {
        let (mut a, first, other) = two();
        let b = &mut a.tabs[0].buf;
        b.after = Some(After::Close);
        if copy {
            b.state = State::Copying;
            b.pretend_copy_first("target".into(), false);
            a.copy_ended(0, file_read(|| panic!("copy interrupted")), false);
        } else {
            let op = b.pretend_checking("target".into());
            let err = file_read::<()>(|| panic!("probe interrupted")).unwrap_err();
            a.cannot_confirm(0, op, err);
        }
        let b = &a.tabs[0].buf;
        assert!(b.can_save() && b.after.is_none() && b.saving_to().is_none() && !b.copy_waits());
        assert!(b.doc.dirty() && !b.writing());
        assert!(matches!(asked(&mut a).ask, Ask::Error(s) if s.contains("工作中斷")));
        assert_eq!(content(&a, first), b"first");
        untouched(&a, other);
    }
}

#[test]
fn an_unusable_large_file_destination_never_starts_a_local_copy() {
    for (copy, locked, taken) in [(false, false, false), (true, false, false), (false, true, false), (false, false, true)] {
        let mut a = App::new(HWND::default(), 96.0).unwrap();
        let first = a.id();
        let b = &mut a.tab_mut().buf;
        b.path = Some(r"C:\test\original.txt".into());
        b.stamp = Some(STAMP);
        b.state = State::ReadOnly;
        b.locked = locked;
        let mut to = b.path.clone().unwrap();
        if taken {
            to = to.with_file_name("taken.txt");
            let other = a.add_tab();
            let i = a.at(other).unwrap();
            a.tabs[i].buf.pretend_opening(to.clone(), false);
        }
        crate::resources::starved(|| a.save(first, Some(to), copy));
        let b = &a.tabs[a.at(first).unwrap()].buf;
        assert_eq!(b.state, State::ReadOnly);
        assert!(!b.writing() && b.saving_to().is_none() && !b.copy_waits());
        if copy || locked || taken {
            let Ask::Error(why) = asked(&mut a).ask else { panic!("missing refusal") };
            assert!(why.contains("複本不能") || why.contains("唯讀") || why.contains("頁籤使用"), "{why}");
        } else {
            assert!(a.modals.is_empty());
        }
    }
}

#[test]
fn even_an_empty_parked_draft_is_not_a_spare_tab() {
    let mut t = Tab::new();
    assert!(t.is_unused());
    t.buf.parked = Some(crate::memory::Parked::Draft([7; 16]));
    assert!(!t.buf.is_blank() && !t.is_unused());
}

#[test]
fn waiting_for_a_comparison_preserves_save_and_save_as() {
    let _one = crate::window::posted_alone();
    let area = crate::session::tests::Area::new();
    let original = area.0.join("big.txt");
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    let b = &mut a.tab_mut().buf;
    b.path = Some(original.clone());
    b.stamp = Some(STAMP);
    b.pretend_comparing();
    b.state = State::ReadOnly;
    assert!(b.source.index().is_some());
    a.save(a.id(), None, false);
    assert!(a.tab().buf.writing() && a.tab().buf.saving_to() == Some(&original));
    // Dispatching a copy would be observable as an unnecessary failure.
    crate::resources::starved(|| a.compared(0, true));
    assert!(a.modals.is_empty() && !a.tab().buf.writing() && a.tab().buf.saving_to().is_none());
    assert_eq!(a.tab().buf.state, State::ReadOnly);
    let to = area.0.join("new.txt");
    a.tab_mut().buf.state = State::Ready;
    a.tab_mut().buf.pretend_comparing();
    a.push(Cmd::Insert("draft".into(), EditKind::Single));
    a.save(a.id(), Some(to.clone()), false);
    assert_eq!(a.tab().buf.saving_to(), Some(&to));
    a.compared(0, true);
    crate::window::run_posted(&mut a, |a| !a.tab().buf.writing());
    assert_eq!(std::fs::read(&to).unwrap(), b"draft");
    assert!(!original.try_exists().unwrap());
    watch::unwatch(a.id());
}

#[test]
fn an_empty_placeholder_is_never_saved_even_with_an_explicit_destination() {
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    let path: PathBuf = r"X:\pending.txt".into();
    a.tab_mut().buf.pretend_opening(path.clone(), false);
    crate::resources::starved(|| {
        for to in [None, Some(path)] {
            a.save(a.id(), to, false);
            assert!(!a.tab().buf.writing() && a.modals.is_empty());
        }
    });
    a.tab_mut().buf.doc.edit(0, 0, b"draft", 0, EditKind::Single);
    a.save(a.id(), None, false);
    assert!(matches!(asked(&mut a).ask, Ask::SaveAs));
}

#[test]
fn changing_encoding_never_brings_back_the_source_from_before_a_save() {
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    let first = a.id();
    let source = Source::from_bytes(b"old".to_vec(), Enc::Utf8);
    a.tab_mut().reset(Document::new(Snapshot::from_source(source.clone(), Enc::Utf8)), source);
    a.tab_mut().buf.doc.edit(0, 3, b"first", 0, EditKind::Single);
    let (id, token) = (a.tab().buf.doc.revision(), a.tab().buf.token);
    a.save_ended(0, Ok(STAMP.into()), "a.txt".into(), false, id, token);
    let t = &mut a.tabs[0];
    t.set_encoding(Enc::Big5);
    assert!(t.buf.doc.has_history() && !t.buf.doc.dirty());
    assert_eq!(content(&a, first), b"first");
}

#[test]
fn changed_encoding_and_new_copy_retire_searches_even_at_the_same_revision() {
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    let bytes = Enc::Big5.encode("中文").unwrap();
    let source = Source::from_bytes(bytes.clone(), Enc::Utf8);
    a.tab_mut().reset(Document::new(Snapshot::from_source(source.clone(), Enc::Utf8)), source);
    let id = a.id();
    let of = Version::Revision(a.tab().buf.token, 0);
    for copying in [false, true] {
        let t = a.tab_mut();
        t.view.find_cancel = Default::default();
        t.view.find_note = "計算筆數…".into();
        let cancel = t.view.find_cancel.clone();
        if copying {
            t.buf.state = State::Copying;
            a.push(Cmd::Insert("字".into(), EditKind::Single));
            a.copy_ended(0, Ok(Source::from_bytes(bytes.clone(), Enc::Big5)), true);
        } else {
            t.buf.guessing = true;
            t.buf.state = State::Loading;
            a.scanned(0, files::Scan::Done { enc: Enc::Big5, stray: false }, None);
        }
        assert_eq!(a.tab().buf.doc.snapshot().enc, Enc::Big5);
        assert!(a.tab().is(of));
        assert!(cancel.load(Ordering::Relaxed));
        assert!(a.tab().view.find_note.is_empty());
        assert_eq!(a.tab().view.selection(), (0, 0));
        assert_eq!(content(&a, id), bytes);
    }
    assert_eq!(a.tab().view.queue.len(), 1);
    a.pump();
    assert_eq!(content(&a, id), Enc::Big5.encode("字中文").unwrap());
    assert_eq!(a.tab().view.selection(), (2, 2));
    a.push(Cmd::Undo);
    assert_eq!(content(&a, id), bytes);
}

#[test]
fn numbers_are_not_used_twice() {
    let (a, first, other) = two();
    let new = Tab::new().id;
    assert!(first != other && new != first && new != other && a.at(new).is_none());
}

#[test]
fn nothing_reaches_a_tab_that_is_gone() {
    let (mut a, first, other) = two();
    a.tabs.remove(0);
    a.active = 0;
    assert!(!ran(&mut a, first, Version::Any));
    // Answers to dialogs that were open for it.
    a.save_then(first, After::Close);
    a.discard_then(first, After::Close);
    a.close_tab(first);
    a.stay(first);
    a.save(first, Some("x.txt".into()), false);
    a.make_copy(first);
    a.new_file(first);
    a.open(first, "x.txt".into(), false);
    assert!(a.modals.is_empty() && !a.quit);
    untouched(&a, other);
}

#[test]
fn an_older_version_is_dropped() {
    let (mut a, first, _) = two();
    let buf = &a.tabs[0].buf;
    let opening = Version::Opening(buf.opening);
    let held = Version::Content(buf.token);
    let exact = Version::Revision(buf.token, buf.doc.revision());
    assert!(ran(&mut a, first, opening) && ran(&mut a, first, held) && ran(&mut a, first, exact));
    a.tabs[0].buf.doc.edit(0, 0, b"x", 0, EditKind::Single);
    assert!(ran(&mut a, first, held) && !ran(&mut a, first, exact));
    a.tabs[0].buf.opening += 1;
    assert!(!ran(&mut a, first, opening));
    a.new_file(first);
    assert!(!ran(&mut a, first, held) && ran(&mut a, first, Version::Any));
}

#[test]
fn even_a_discarded_reply_advances_a_waiting_quit_without_applying_its_result() {
    for closed in [false, true] {
        let mut a = App::new(HWND::default(), 96.0).unwrap();
        let tab = a.id();
        let version = Version::Content(a.tab().buf.token);
        if closed {
            let remaining = a.add_tab();
            a.activate(remaining);
            a.close_tab(tab);
            assert!(a.at(tab).is_none());
        } else {
            a.new_file(tab);
            assert!(!a.tab().is(version));
        }
        a.tab_mut().buf.pretend_writing(None);
        assert!(a.unsaved());
        a.quit_asked();
        assert!(a.closing_after_save() && !a.quit);
        a.tab_mut().buf.pretend_idle();
        assert!(!a.unsaved());
        assert!(!ran(&mut a, tab, version));
        assert!(a.quit && a.may_quit());
        assert_eq!(a.tabs.len(), 1);
        assert!(a.modals.is_empty() && !a.unsaved());
    }
}

#[test]
fn a_result_reaches_its_tab_when_another_is_on_screen() {
    let (mut a, first, other) = two();
    a.receive(first, Version::Any, |a, i| a.copy_ended(i, Err(io::Error::other("full")), true));
    assert!(a.tabs[0].buf.state == State::ReadOnly && a.tabs[1].buf.state == State::Ready);
    assert_eq!(asked(&mut a).tab, first);
    a.receive(first, Version::Any, |a, i| a.pane(i).push(Cmd::Select(1, 3)));
    assert_eq!(a.tabs[0].view.selection(), (1, 3));
    assert_eq!(a.tabs[1].view.selection(), (0, 0));
    untouched(&a, other);
}

/// A file as a background thread would bring it for a reload of `first`.
fn reloaded() -> Opened {
    let source = Source::from_bytes(b"from disk".to_vec(), Enc::Utf8);
    Opened { prefetch_tail: false, local_only: false, path: "late.txt".into(), stamp: STAMP, source, head_hash: None, enc: Enc::Utf8, guess: false, readonly: false }
}

#[test]
fn typing_while_reloading_keeps_what_was_typed_without_a_question() {
    let (mut a, first, other) = two();
    // Revision 0 is what was there when the file was asked for.
    a.open_ended(0, Ok(reloaded()), "late.txt".into(), 0, (0, 0), Load::Here);
    assert!(a.modals.is_empty());
    assert!(a.tabs[0].buf.message.contains("沒有重新載入"));
    assert!(a.tabs[0].buf.doc.dirty() && a.tabs[0].buf.path.is_none());
    assert_eq!(content(&a, first), b"first");
    untouched(&a, other);
}

#[test]
fn a_reload_older_than_a_save_is_not_put_back_over_it() {
    let _one = crate::window::posted_alone();
    let area = crate::session::tests::Area::new();
    let path = area.0.join("late.txt");
    std::fs::write(&path, b"from disk").unwrap();
    let (mut a, first, _) = two();
    let (id, token) = (a.tabs[0].buf.doc.revision(), a.tabs[0].buf.token);
    a.tabs[0].buf.path = Some(path.clone());
    a.open(first, path.clone(), true);
    let of = Version::Opening(a.tabs[0].buf.opening);
    // While the save is still under way the result is refused too.
    a.tabs[0].buf.pretend_writing(None);
    crate::window::run_posted(&mut a, |a| a.tabs[0].buf.wanted().is_none());
    assert!(a.tabs[0].buf.message.contains("正在存檔") && a.modals.is_empty());
    assert_eq!(content(&a, first), b"first");
    a.tabs[0].buf.pretend_opening(path.clone(), true);
    a.save_ended(0, Ok(STAMP.into()), path.clone(), false, id, token);
    assert!(a.tabs[0].buf.wanted().is_none());
    a.receive(first, of, move |a, i| {
        let opened = Opened { path: path.clone(), ..reloaded() };
        a.open_ended(i, Ok(opened), path, id, (0, 0), Load::Here);
    });
    crate::watch::unwatch(first);
    assert_eq!(content(&a, first), b"first");
    assert!(!a.tabs[0].buf.doc.dirty() && a.tabs[0].buf.token == token);
}

#[test]
fn a_save_of_a_document_since_replaced_still_reports_its_failure() {
    let (mut a, first, _) = two();
    let (id, token) = (a.tabs[0].buf.doc.revision(), a.tabs[0].buf.token);
    a.save_ended(0, Err(SaveError::Io(std::io::Error::other("full"))), "a.txt".into(), false, id, token + 1);
    let m = asked(&mut a);
    assert!(m.tab == first && matches!(m.ask, Ask::Error(t) if t.contains("full")));
    // A late discard answer cannot hide a failed write or reload over edits.
    let after = After::Open("other.txt".into());
    a.leave(first, after.clone());
    assert!(matches!(asked(&mut a).ask, Ask::Dirty(After::Open(_))));
    a.tabs[0].buf.pretend_writing(None);
    a.discard_then(first, after);
    a.save_ended(0, Err(SaveError::Io(std::io::Error::other("gone"))), "a.txt".into(), false, id, token);
    assert!(matches!(asked(&mut a).ask, Ask::Error(t) if t.contains("gone")));
    assert!(a.tabs[0].buf.wanted().is_none() && a.tabs[0].buf.after.is_none());
    assert_eq!(content(&a, first), b"first");
}

#[test]
fn a_dialog_answer_applies_to_the_tab_it_was_asked_for() {
    let (mut a, first, other) = two();
    a.close_tab(first);
    let m = asked(&mut a);
    assert!(m.tab == first && matches!(m.ask, Ask::Dirty(After::Close)));
    a.save_then(first, After::Close);
    let m = asked(&mut a);
    assert!(m.tab == first && matches!(m.ask, Ask::SaveAs));
    a.stay(first);
    assert!(a.tabs[0].buf.after.is_none() && a.round.is_none());
    a.close_tab(first);
    asked(&mut a);
    a.discard_then(first, After::Close);
    assert!(a.at(first).is_none());
    untouched(&a, other);
}

#[test]
fn a_tab_is_not_left_while_it_is_being_saved() {
    let (mut a, first, other) = two();
    let (id, token) = (a.tabs[0].buf.doc.revision(), a.tabs[0].buf.token);
    // Neither tab has changes: only the save under way, or input still
    // waiting, may count.
    for t in &mut a.tabs {
        t.buf.doc.saved(t.buf.doc.revision());
    }
    assert!(!a.unsaved());
    a.tabs[0].view.queue.push_back(Cmd::Insert("x".into(), EditKind::Single));
    assert!(a.unsaved());
    a.tabs[0].view.queue.clear();
    a.tabs[0].buf.pretend_writing(None);
    assert!(a.unsaved());
    a.tabs[0].buf.pretend_idle();
    a.tabs[0].buf.doc.unsaved();
    a.tabs[1].buf.doc.unsaved();
    a.close_tab(first);
    asked(&mut a);
    a.tabs[0].buf.pretend_writing(None);
    a.discard_then(first, After::Close);
    assert_eq!(content(&a, first), b"first");
    a.save_ended(0, Ok(STAMP.into()), "a.txt".into(), false, id, token);
    assert!(a.at(first).is_none());
    untouched(&a, other);
}

#[test]
fn typing_during_a_save_is_still_unsaved() {
    let (mut a, first, other) = two();
    let (id, token) = (a.tabs[0].buf.doc.revision(), a.tabs[0].buf.token);
    a.close_tab(first);
    asked(&mut a);
    a.tabs[0].buf.pretend_writing(None);
    a.tabs[0].buf.doc.edit(0, 0, b"more ", 0, EditKind::Single);
    a.tabs[0].buf.after = Some(After::Close);
    a.save_ended(0, Ok(STAMP.into()), "a.txt".into(), false, id, token);
    let buf = &a.tabs[0].buf;
    assert!(buf.doc.dirty() && buf.path == Some("a.txt".into()) && !buf.writing());
    let m = asked(&mut a);
    assert!(m.tab == first && matches!(m.ask, Ask::Dirty(After::Close)));
    assert_eq!(content(&a, first), b"more first");
    untouched(&a, other);
}

#[test]
fn a_failed_save_asks_in_that_tab() {
    let _one = crate::window::posted_alone();
    let (mut a, first, other) = two();
    let (id, token) = (a.tabs[0].buf.doc.revision(), a.tabs[0].buf.token);
    let dir = crate::session::tests::Area::new();
    a.save_ended(0, Err(SaveError::Changed), dir.0.join("a.txt"), false, id, token);
    crate::window::run_posted(&mut a, |a| !a.tabs[0].buf.writing());
    let m = asked(&mut a);
    assert!(m.tab == first && matches!(m.ask, Ask::SaveChanged(_)));
    a.save_ended(0, Err(SaveError::Io(std::io::Error::other("full"))), "a.txt".into(), false, id, token);
    assert_eq!(asked(&mut a).tab, first);
    assert!(a.tabs[0].buf.doc.dirty() && a.tabs[0].buf.path.is_none());
    untouched(&a, other);
}

#[test]
fn alias_probes_keep_dormant_files_local_even_with_a_pending_open() {
    let (mut a, _, _) = two();
    let b = &mut a.tabs[0].buf;
    b.path = Some("open.txt".into());
    b.pretend_opening("pending.txt".into(), false);
    b.pretend_writing(Some("writing.txt".into()));
    b.local_only = false;
    b.destination.local_only = false;
    assert!(b.held_paths().map(PathBuf::as_path).eq(["open.txt", "pending.txt", "writing.txt"].map(Path::new)));
    assert!(b.held_paths().all(|p| b.probe(p) == Probe::new(p, false)));
    b.parked = Some(crate::memory::Parked::Session(None));
    assert!(b.held_paths().all(|p| b.probe(p) == Probe::new(p, true)));
}

#[test]
fn saving_over_another_tabs_file_under_another_name_is_refused() {
    let _one = crate::window::posted_alone();
    let area = crate::session::tests::Area::new();
    let (held, link) = (area.0.join("held.txt"), area.0.join("link.txt"));
    std::fs::write(&held, "theirs").unwrap();
    std::fs::hard_link(&held, &link).unwrap();
    for stamp in [Some(Stamp::of_path(&held).unwrap()), None] {
        let (mut a, _, other) = two();
        a.tabs[0].buf.path = Some(held.clone());
        a.tabs[0].buf.stamp = stamp;
        a.save(other, Some(link.clone()), false);
        crate::window::run_posted(&mut a, |a| !a.tabs[1].buf.writing());
        let m = asked(&mut a);
        assert!(m.tab == other && matches!(m.ask, Ask::Error(t) if t.contains("另一個頁籤")));
        assert_eq!(std::fs::read(&held).unwrap(), b"theirs");
        assert!(a.tabs[1].buf.doc.dirty() && a.tabs[1].buf.path.is_none());
    }
}

#[test]
fn consent_to_recreate_a_missing_file_never_replaces_a_new_arrival() {
    let _one = crate::window::posted_alone();
    for restricted in [false, true] {
        let area = crate::session::tests::Area::new();
        let path = area.0.join("missing");
        let (mut a, first, other) = two();
        let b = &mut a.tabs[0].buf;
        b.path = Some(path.clone());
        b.confirm_original = true;
        b.local_only = restricted;
        a.save(first, None, false);
        crate::window::run_posted(&mut a, |a| !a.tabs[0].buf.writing());
        let Ask::SaveChanged(request) = asked(&mut a).ask else { panic!("missing original") };
        assert!(request.missing());
        std::fs::write(&path, b"new arrival").unwrap();
        let before = Stamp::of_path(&path).unwrap();
        a.replace_named_file(first, *request);
        crate::window::run_posted(&mut a, |a| !a.tabs[0].buf.writing());
        assert!(matches!(asked(&mut a).ask, Ask::Error(_)));
        assert_eq!(Stamp::of_path(&path).unwrap(), before);
        assert_eq!(std::fs::read(&path).unwrap(), b"new arrival");
        assert_eq!(std::fs::read_dir(&area.0).unwrap().count(), 1);
        assert!(a.tabs[0].buf.doc.dirty());
        assert_eq!(content(&a, first), b"first");
        untouched(&a, other);
    }
}

#[test]
fn an_unverifiable_source_allows_only_a_new_name_without_confirmation() {
    let _one = crate::window::posted_alone();
    for read_only in [true, false] {
        for copy in [true, false] {
            let area = crate::session::tests::Area::new();
            let to = area.0.join("new.txt");
            // A directory cannot be opened as a file. This fails the source
            // probe without depending on a network or a particular ACL.
            let old = &area.0;
            let same = || Probe::new(&to, false).same_file(&Probe::new(old, false));
            std::fs::write(&to, b"untouched").unwrap();
            assert_eq!(same(), None);
            let (mut a, first, _) = two();
            let b = &mut a.tabs[0].buf;
            b.path = Some(old.clone());
            b.read_only = read_only;
            b.confirm_original = !read_only;
            a.save(first, Some(to.clone()), copy);
            crate::window::run_posted(&mut a, |a| !a.tabs[0].buf.writing());
            assert!(matches!(asked(&mut a).ask, Ask::Error(t) if t.contains("無法確認") && !t.contains("唯讀文件的另一個名稱")));
            assert_eq!(std::fs::read(&to).unwrap(), b"untouched");
            std::fs::remove_file(&to).unwrap();
            assert_eq!(same(), Some(false));
            // The new name is safe, but the source is still a directory.
            // Unknown protection also blocks creation of a new plaintext file.
            a.save(first, Some(to.clone()), copy);
            crate::window::run_posted(&mut a, |a| !a.tabs[0].buf.writing());
            assert!(matches!(asked(&mut a).ask, Ask::Error(t) if t.contains("無法確認原檔目前的加密狀態")));
            assert!(!to.try_exists().unwrap());
            assert!(a.tabs[0].buf.doc.dirty());
            // A known missing original still permits a new name.
            a.tabs[0].buf.path = Some(area.0.join("missing"));
            a.save(first, Some(to.clone()), copy);
            crate::window::run_posted(&mut a, |a| !a.tabs[0].buf.writing());
            assert!(a.modals.is_empty());
            assert!(a.tabs[0].buf.message.contains("無法確認原檔目前的加密狀態"));
            assert_eq!(std::fs::read(&to).unwrap(), b"first");
            assert_eq!(a.tabs[0].buf.doc.dirty(), copy);
            watch::unwatch(first);
        }
    }
}

#[test]
fn only_a_missing_or_disconnected_source_can_use_the_previous_protection_with_notice() {
    use crate::files::interruption::{before_reply, fail_at, Point};
    let _one = crate::window::posted_alone();
    for copy in [false, true] {
        for code in [2, 3, 5, 32, 53, 64, 87] {
            let area = crate::session::tests::Area::new();
            let old = area.0.join("source");
            let to = area.0.join("new");
            std::fs::write(&old, b"original").unwrap();
            let before = Stamp::of_path(&old).unwrap();
            let (mut a, first, other) = two();
            a.tabs[0].buf.path = Some(old.clone());
            a.tabs[0].buf.stamp = Some(before);
            fail_at(Point::SourceEncryption, code, || before_reply(|| a.save(first, Some(to.clone()), copy)));
            crate::window::run_posted(&mut a, |a| !a.tabs[0].buf.writing());
            assert_eq!(std::fs::read(&old).unwrap(), b"original");
            assert_eq!(Stamp::of_path(&old).unwrap(), before);
            assert_eq!(content(&a, first), b"first");
            if matches!(code, 2 | 3 | 53 | 64) {
                assert!(a.modals.is_empty());
                assert!(a.tabs[0].buf.message.contains("無法確認原檔目前的加密狀態"));
            } else {
                assert!(matches!(asked(&mut a).ask, Ask::Error(t) if t.contains("無法確認原檔目前的加密狀態")));
                assert_eq!(a.tabs[0].buf.path.as_ref(), Some(&old));
                assert!(a.tabs[0].buf.doc.dirty() && !to.try_exists().unwrap());
                assert_eq!(std::fs::read_dir(&area.0).unwrap().count(), 1);
                a.save(first, Some(to.clone()), copy);
                crate::window::run_posted(&mut a, |a| !a.tabs[0].buf.writing());
                assert!(a.modals.is_empty());
                assert!(!a.tabs[0].buf.message.contains("無法確認原檔目前的加密狀態"));
            }
            assert_eq!(std::fs::read(&to).unwrap(), b"first");
            assert_eq!(a.tabs[0].buf.doc.dirty(), copy);
            assert_eq!(a.tabs[0].buf.path.as_ref(), Some(if copy { &old } else { &to }));
            untouched(&a, other);
            watch::unwatch(first);
        }
    }
}

#[test]
fn a_missing_target_does_not_let_a_disconnected_destination_probe_pass() {
    use crate::files::interruption::{before_reply, fail_at, Point};
    let _one = crate::window::posted_alone();
    let area = crate::session::tests::Area::new();
    let (mut a, first, other) = two();
    let old = area.0.join("original");
    let to = area.0.join("new");
    std::fs::write(&old, b"old").unwrap();
    a.tabs[0].buf.path = Some(old.clone());
    a.tabs[0].buf.stamp = Some(Stamp::of_path(&old).unwrap());
    // Save As captures the destination before checking source encryption.
    fail_at(Point::Inspect, 64, || before_reply(|| a.save(first, Some(to.clone()), false)));
    crate::window::run_posted(&mut a, |a| !a.tabs[0].buf.writing());
    assert!(matches!(asked(&mut a).ask, Ask::Error(t) if !t.contains("無法確認原檔目前的加密狀態")));
    assert!(!to.try_exists().unwrap());
    assert_eq!(std::fs::read(&old).unwrap(), b"old");
    assert!(a.tabs[0].buf.doc.dirty() && a.tabs[0].buf.path.as_ref() == Some(&old));
    untouched(&a, other);
}

#[test]
fn a_read_only_documents_own_alias_cannot_be_overwritten() {
    let _one = crate::window::posted_alone();
    let area = crate::session::tests::Area::new();
    let (old, alias) = (area.0.join("old.txt"), area.0.join("alias.txt"));
    std::fs::write(&old, b"untouched").unwrap();
    std::fs::hard_link(&old, &alias).unwrap();
    for copy in [false, true] {
        let (mut a, first, _) = two();
        a.tabs[0].buf.path = Some(old.clone());
        a.tabs[0].buf.read_only = true;
        a.save(first, Some(alias.clone()), copy);
        crate::window::run_posted(&mut a, |a| !a.tabs[0].buf.writing());
        assert!(matches!(asked(&mut a).ask, Ask::Error(t) if t.contains("唯讀文件的另一個名稱")));
        assert_eq!(std::fs::read(&old).unwrap(), b"untouched");
    }
}

#[test]
fn an_independent_copy_inherits_but_cannot_retire_the_documents_efs_requirement() {
    use crate::files::interruption::{before_reply, fail_at, Point};
    let _one = crate::window::posted_alone();
    let area = crate::session::tests::Area::new();
    let to = area.0.join("copy.txt");
    let (mut a, first, _) = two();
    let b = &mut a.tabs[0].buf;
    b.path = Some(area.0.clone());
    b.stamp = Some(STAMP);
    b.protection.require();
    let original = b.protection.clone();
    fail_at(Point::Encrypt, 6004, || before_reply(|| a.save(first, Some(to.clone()), true)));
    crate::window::run_posted(&mut a, |a| !a.tabs[0].buf.writing());
    assert!(matches!(asked(&mut a).ask, Ask::Error(_)));
    assert!(!to.try_exists().unwrap());
    let b = &a.tabs[0].buf;
    assert!(b.doc.dirty() && b.protection.required() && Arc::ptr_eq(&original, &b.protection));
    let (id, token) = (b.doc.revision(), b.token);
    a.save_ended(0, Ok(Stamp { encrypted: true, ..STAMP }.into()), to, true, id, token);
    assert!(Arc::ptr_eq(&original, &a.tabs[0].buf.protection));
    assert_eq!(content(&a, first), b"first");
}

#[test]
fn a_failed_write_retains_new_source_encryption_for_an_offline_retry() {
    use crate::files::interruption::{before_reply, fail_at, Point};
    use crate::session::tests::{Area, encrypt_fixture};
    let _one = crate::window::posted_alone();
    for copy in [false, true] {
        let area = Area::new();
        let old = area.0.join("original.txt");
        let to = area.0.join("copy.txt");
        std::fs::write(&old, b"original").unwrap();
        let opened = Stamp::of_path(&old).unwrap();
        assert!(!opened.encrypted);
        let (mut a, first, _) = two();
        a.tabs[0].buf.path = Some(old.clone());
        a.tabs[0].buf.stamp = Some(opened);
        let encrypted = encrypt_fixture(&old);
        if !encrypted {
            // CI requires real EFS. Where the volume cannot supply it,
            // an inherited requirement must still prevent plaintext.
            a.tabs[0].buf.protection.require();
        }
        for retry in [false, true] {
            if retry {
                std::fs::remove_file(&old).unwrap();
            }
            fail_at(Point::Encrypt, 6004, || before_reply(|| a.save(first, Some(to.clone()), copy || retry)));
            assert!(a.tabs[0].buf.backup_stamp().is_some_and(|s| s.encrypted));
            crate::window::run_posted(&mut a, |a| !a.tabs[0].buf.writing());
            assert!(matches!(asked(&mut a).ask, Ask::Error(_)));
            assert!(!to.try_exists().unwrap());
            let b = &a.tabs[0].buf;
            assert_eq!(b.path.as_ref(), Some(&old));
            assert!(b.protection.checkpoint().unwrap().is_none());
            assert!(b.protection.before_rename(false).is_err());
            if encrypted {
                assert_eq!(b.stamp, Some(Stamp { encrypted: true, ..opened }));
                assert!(b.confirm_original);
            } else {
                assert!(b.protection.required());
            }
            assert!(b.doc.dirty());
            assert_eq!(content(&a, first), b"first");
        }
    }
}

#[test]
fn a_source_encryption_observation_applies_only_to_the_original_document_and_version() {
    let mut t = Tab::new();
    let b = &mut t.buf;
    b.path = Some("original.txt".into());
    b.stamp = Some(STAMP);
    let original = Some(Path::new("original.txt"));
    b.observed_encryption(t.id, b.token + 1, original, b.stamp);
    b.observed_encryption(t.id, b.token, Some(Path::new("other.txt")), b.stamp);
    b.observed_encryption(t.id, b.token, original, None);
    assert_eq!(b.stamp, Some(STAMP));
    assert!(!b.confirm_original);
    b.observed_encryption(t.id, b.token, original, b.stamp);
    assert_eq!(b.stamp, Some(Stamp { encrypted: true, ..STAMP }));
    assert!(b.confirm_original);
}

#[test]
fn a_retry_keeps_a_confirmed_source_policy_but_retires_a_destinations_policy() {
    for encrypted in [false, true] {
        let mut t = Tab::new();
        let b = &mut t.buf;
        b.path = Some("source.txt".into());
        b.stamp = Some(Stamp { encrypted, ..STAMP });
        let publishing = Some((b.doc.revision(), false));
        let old = b.protection.clone();
        old.require();
        b.end_publication(publishing);
        assert!(old.checkpoint().unwrap().is_none());
        assert_eq!(b.protection.checkpoint().unwrap().is_none(), encrypted);
        assert_eq!(b.protection.before_rename(false).is_err(), encrypted);
    }
}

#[test]
fn a_new_save_cannot_retire_an_inherited_requirement_after_a_failed_dispatch() {
    let (mut a, first, _) = two();
    a.tabs[0].buf.protection.require();
    crate::resources::starved(|| a.save(first, Some("another.txt".into()), false));
    assert!(!a.tabs[0].buf.writing() && matches!(asked(&mut a).ask, Ask::Error(_)));
    assert!(a.tabs[0].buf.protection.required());
}

#[test]
fn save_as_releases_the_old_file_lock_but_preserves_the_editors_read_only_choice() {
    let _one = crate::window::posted_alone();
    for selected in [true, false] {
        let area = crate::session::tests::Area::new();
        let (old, new) = (area.0.join("old.txt"), area.0.join("new.txt"));
        std::fs::write(&old, b"original").unwrap();
        let (mut a, first, _) = two();
        a.activate(first);
        a.tab_mut().buf.path = Some(old.clone());
        a.tab_mut().buf.locked = true;
        a.set_read_only(false, selected);
        a.save(first, Some(new.clone()), false);
        crate::window::run_posted(&mut a, |a| !a.tab().buf.writing());
        assert!(!a.tab().buf.locked && a.tab().buf.read_only == selected);
        assert_eq!(a.tab().buf.path.as_ref(), Some(&new));
        if selected {
            a.save(first, None, false);
            assert!(matches!(asked(&mut a).ask, Ask::Error(t) if t.contains("唯讀")));
            a.set_read_only(false, false);
        }
        a.push(Cmd::Insert("edited ".into(), EditKind::Single));
        a.save(first, None, false);
        crate::window::run_posted(&mut a, |a| !a.tab().buf.writing());
        assert!(a.modals.is_empty() && !a.tab().buf.doc.dirty());
        assert_eq!(std::fs::read(&old).unwrap(), b"original");
        assert_eq!(std::fs::read(&new).unwrap(), b"edited first");
        watch::unwatch(first);
    }
}

#[test]
fn a_save_of_a_document_since_replaced_marks_nothing_saved() {
    let (mut a, first, _) = two();
    let (id, token) = (a.tabs[0].buf.doc.revision(), a.tabs[0].buf.token);
    a.save_ended(0, Ok(STAMP.into()), "a.txt".into(), false, id, token + 1);
    let b = &a.tabs[0].buf;
    assert!(b.doc.dirty() && b.path.is_none() && b.stamp.is_none() && b.message.is_empty());
    assert_eq!(content(&a, first), b"first");
}

#[test]
fn a_second_save_waits_for_the_one_under_way() {
    let (mut a, first, _) = two();
    let revision = a.tabs[1].buf.doc.revision();
    a.tabs[1].buf.doc.saved(revision);
    let b = &mut a.tabs[0].buf;
    b.path = Some("a.txt".into());
    b.pretend_writing(b.path.clone());
    // A writer that started anyway would fail and say so.
    crate::resources::starved(|| {
        a.save(first, None, false);
        a.save(first, Some("other.txt".into()), false);
        a.save_all();
    });
    let b = &a.tabs[0].buf;
    assert!(b.writing() && b.saving_to() == Some(&"a.txt".into()) && b.doc.dirty());
    assert!(a.modals.iter().all(|m| matches!(&m.ask, Ask::Error(t) if t.contains("已儲存 0 份"))));
}

#[test]
fn a_save_chosen_at_the_question_that_fails_keeps_the_tab() {
    let (mut a, first, other) = two();
    a.close_tab(first);
    asked(&mut a);
    let (id, token) = (a.tabs[0].buf.doc.revision(), a.tabs[0].buf.token);
    a.tabs[0].buf.after = Some(After::Close);
    a.save_ended(0, Err(SaveError::Io(std::io::Error::other("full"))), "a.txt".into(), false, id, token);
    assert!(a.tabs[0].buf.after.is_none() && a.round.is_none());
    assert!(a.at(first).is_some() && a.tabs[0].buf.doc.dirty());
    assert_eq!(asked(&mut a).tab, first);
    untouched(&a, other);
}

/// The first tab with a file, after a save that found it is someone else's.
fn owned_by_another(area: &crate::session::tests::Area) -> (App, u64, PathBuf) {
    let (mut a, first, _) = two();
    let path = area.0.join("theirs.txt");
    std::fs::write(&path, "theirs").unwrap();
    a.tabs[0].buf.path = Some(path.clone());
    a.tabs[0].buf.stamp = Some(Stamp::of_path(&path).unwrap());
    a.tabs[0].buf.digest = Some(crate::memory::sha256(b"theirs").unwrap());
    let (id, token) = (a.tabs[0].buf.doc.revision(), a.tabs[0].buf.token);
    a.save_ended(0, Err(SaveError::Owner(None, files::OwnerSid::example())), path.clone(), false, id, token);
    (a, first, path)
}
fn owner_question(a: &mut App) -> Replacement {
    let Ask::Owner(request) = asked(a).ask else { panic!("expected the owner question") };
    *request
}

#[test]
fn taking_over_a_file_is_asked_once_for_its_tab_and_path() {
    let _one = crate::window::posted_alone();
    let area = crate::session::tests::Area::new();
    let (mut a, first, path) = owned_by_another(&area);
    assert!(a.being_asked(first) && a.tabs[0].buf.doc.dirty() && a.tabs[0].buf.owner_consent.is_none());
    let request = owner_question(&mut a);
    a.accept_owner(first, request);
    crate::window::run_posted(&mut a, |a| !a.tabs[0].buf.writing());
    assert!(a.modals.is_empty() && !a.tabs[0].buf.doc.dirty());
    assert_eq!(std::fs::read(&path).unwrap(), b"first");
    assert!(a.tabs[0].buf.owner_approval(&path) == Some(&files::OwnerSid::example()));
    // Saved under another name, and so no longer agreed to.
    let (id, token) = (a.tabs[0].buf.doc.revision(), a.tabs[0].buf.token);
    a.save_ended(0, Ok(STAMP.into()), area.0.join("new.txt"), false, id, token);
    assert!(a.tabs[0].buf.owner_consent.is_none());
    // Nor does another document in the tab inherit it.
    a.tabs[0].buf.owner_consent = Some((path, files::OwnerSid::example()));
    a.new_file(first);
    assert!(a.tabs[0].buf.owner_consent.is_none());
}

#[test]
fn a_file_found_replaced_has_to_be_agreed_to_again() {
    let _one = crate::window::posted_alone();
    let area = crate::session::tests::Area::new();
    let (mut a, first, _) = two();
    let path = area.0.join("replaced.txt");
    std::fs::write(&path, b"replacement").unwrap();
    a.tabs[0].buf.owner_consent = Some((path.clone(), files::OwnerSid::example()));
    let (id, token) = (a.tabs[0].buf.doc.revision(), a.tabs[0].buf.token);
    a.save_ended(0, Err(SaveError::Changed), path.clone(), false, id, token);
    crate::window::run_posted(&mut a, |a| !a.tabs[0].buf.writing());
    let question = asked(&mut a);
    assert!(question.tab == first && matches!(question.ask, Ask::SaveChanged(_)));
    assert_eq!(std::fs::read(path).unwrap(), b"replacement");
    assert!(a.tabs[0].buf.owner_consent.is_none());
}

#[test]
fn an_approved_target_found_replaced_has_to_be_agreed_to_again() {
    let _one = crate::window::posted_alone();
    let area = crate::session::tests::Area::new();
    let (mut a, first, _) = two();
    let path = area.0.join("replaced.txt");
    std::fs::write(&path, "newer").unwrap();
    a.tabs[0].buf.path = Some(path.clone());
    a.tabs[0].buf.owner_consent = Some((path.clone(), files::OwnerSid::example()));
    let version = Version::Revision(a.tabs[0].buf.token, a.tabs[0].buf.doc.revision());
    let request = Replacement { path: path.clone(), target: Some(STAMP.into()), owner: None, original: Some(path), version, list: a.recent_files.generation() };
    a.replace_named_file(first, request);
    crate::window::run_posted(&mut a, |a| !a.tabs[0].buf.writing());
    assert!(a.tabs[0].buf.owner_consent.is_none());
}

#[test]
fn refusing_or_a_late_answer_takes_over_nothing() {
    let area = crate::session::tests::Area::new();
    let (mut a, first, path) = owned_by_another(&area);
    let request = owner_question(&mut a);
    a.tabs[0].buf.after = Some(After::Close);
    a.stay(first);
    assert!(a.tabs[0].buf.after.is_none() && a.tabs[0].buf.owner_consent.is_none());
    a.tabs[0].buf.doc.edit(0, 0, b"more ", 0, EditKind::Single);
    a.accept_owner(first, request);
    assert!(a.tabs[0].buf.owner_consent.is_none() && !a.tabs[0].buf.writing());
    assert!(matches!(asked(&mut a).ask, Ask::Error(t) if t.contains("沒有寫入")));
    assert_eq!(std::fs::read(path).unwrap(), b"theirs");
}

#[test]
fn pending_input_does_not_authorize_a_later_owner_change() {
    let _one = crate::window::posted_alone();
    for all in [false, true] {
        for composing in [false, true] {
            let area = crate::session::tests::Area::new();
            let (mut a, first, other) = two();
            let path = area.0.join("theirs.txt");
            std::fs::write(&path, "theirs").unwrap();
            // Save As on the unnamed first tab, with a target chosen for replacement.
            if all {
                a.save_all();
            } else {
                a.save(first, None, false);
            }
            let prompt = asked(&mut a);
            assert!(prompt.tab == first && matches!(prompt.ask, Ask::SaveAs));
            let (id, token) = (a.tabs[0].buf.doc.revision(), a.tabs[0].buf.token);
            let target = Stamp::of_path(&path).unwrap().into();
            let owner = SaveError::Owner(Some(Box::new(target)), files::OwnerSid::example());
            a.save_ended(0, Err(owner), path.clone(), false, id, token);
            let question = a.next_question(None).unwrap();
            assert!(question.tab == first && a.present(first, &question.ask));
            let Ask::Owner(request) = question.ask else { panic!("expected the owner question") };
            a.tabs[0].buf.after = Some(After::Close);
            if composing {
                a.tabs[0].view.comp = Some((vec![0x3105], 1));
            } else {
                a.tabs[0].view.queue.push_back(Cmd::Insert("late ".into(), EditKind::Typing));
            }
            a.answer(|a| a.accept_owner(first, *request));
            let t = &a.tabs[0];
            assert!(t.buf.owner_consent.is_none() && t.buf.after.is_none() && !t.buf.writing());
            assert!(t.view.pending_edits() && t.buf.doc.dirty() && t.buf.path.is_none());
            assert_eq!(content(&a, first), b"first");
            assert_eq!(std::fs::read(path).unwrap(), b"theirs");
            assert!(matches!(a.modals.pop_front().unwrap().ask, Ask::Error(s) if s.contains("沒有寫入")));
            untouched(&a, other);
            if all {
                let next = asked(&mut a);
                assert!(next.tab == other && matches!(next.ask, Ask::SaveAs));
            }
            assert!(a.modals.is_empty());
        }
    }
}

#[test]
fn a_late_owner_question_cannot_authorize_a_revision_that_was_never_submitted() {
    let _one = crate::window::posted_alone();
    let area = crate::session::tests::Area::new();
    let (mut a, first, other) = two();
    let path = area.0.join("theirs.txt");
    std::fs::write(&path, "theirs").unwrap();
    let b = &mut a.tabs[0].buf;
    b.path = Some(path.clone());
    let (id, token) = (b.doc.revision(), b.token);
    b.doc.edit(0, 0, b"new ", 0, EditKind::Single);
    a.save_ended(0, Err(SaveError::Owner(None, files::OwnerSid::example())), path.clone(), false, id, token);
    let request = owner_question(&mut a);
    a.accept_owner(first, request);
    assert!(a.tabs[0].buf.owner_consent.is_none() && !a.tabs[0].buf.writing());
    assert!(matches!(asked(&mut a).ask, Ask::Error(t) if t.contains("沒有寫入")));
    assert_eq!(std::fs::read(path).unwrap(), b"theirs");
    assert_eq!(content(&a, first), b"new first");
    untouched(&a, other);
}

#[test]
fn closing_waits_for_the_answer_about_the_owner() {
    let (mut a, first, _) = two();
    a.close_tab(first);
    asked(&mut a);
    a.tabs[0].buf.after = Some(After::Close);
    a.tabs[0].buf.pretend_writing(None);
    let (id, token) = (a.tabs[0].buf.doc.revision(), a.tabs[0].buf.token);
    a.receive(first, Version::Any, move |a, i| a.save_ended(i, Err(SaveError::Owner(None, files::OwnerSid::example())), "a.txt".into(), false, id, token));
    // One question: the round does not ask about the changes again beside it.
    assert!(matches!(asked(&mut a).ask, Ask::Owner(_)));
    assert!(a.round.is_some() && a.tabs[0].buf.after.is_some() && !a.tabs[0].buf.writing());
    a.stay(first);
    assert!(a.round.is_none() && a.at(first).is_some() && a.tabs[0].buf.doc.dirty());
}

#[test]
fn an_uncertain_save_names_the_temporary_file() {
    let e = SaveError::Unconfirmed(std::io::Error::other("lost"), "~1.fastedit-tmp".into());
    assert!(save_failed(Path::new("a.txt"), e).contains("~1.fastedit-tmp"));
}

/// Says on which thread it was dropped.
struct Held(std::sync::mpsc::Sender<std::thread::ThreadId>);
impl Drop for Held {
    fn drop(&mut self) {
        let _ = self.0.send(std::thread::current().id());
    }
}

#[test]
fn what_a_dropped_result_carries_is_let_go_away_from_the_screen() {
    let (mut a, first, _) = two();
    // A tab that is gone, and a version that has passed.
    for (tab, of) in [(u64::MAX, Version::Any), (first, Version::Opening(9))] {
        let (tx, rx) = std::sync::mpsc::channel();
        let held = Held(tx);
        a.receive(tab, of, move |_, _| drop(held));
        let on = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert_ne!(on, std::thread::current().id());
    }
}

/// A big file on screen after an edit where no page was cached, so that its line
/// numbers are unknown.
fn uncounted(a: &mut App, path: &std::path::Path) {
    use fastedit_core::source::{open_shared, PAGE};
    let bytes = b"0123456789 line\n".repeat(40 * PAGE / 16);
    std::fs::write(path, &bytes).unwrap();
    let source = Source::from_file(path, open_shared(path).unwrap(), bytes.len() as u64, Arc::new(|| {}));
    assert!(source.build_index(Enc::Utf8, 2, &Default::default(), &|_| {}));
    a.tab_mut().reset(Document::new(Snapshot::from_source(source.clone(), Enc::Utf8)), source);
    let at = 20 * PAGE as u64 + 7;
    a.tab_mut().buf.doc.edit(at, at, b"\n", 0, EditKind::Single);
    assert_eq!(a.tab().buf.doc.snapshot().newlines(), None);
}
fn total() -> Option<u64> {
    Some(40 * fastedit_core::source::PAGE as u64 / 16 + 1)
}
fn lines(a: &App) -> Option<u64> {
    a.tab().buf.doc.snapshot().newlines()
}

#[test]
fn unknown_line_numbers_are_counted_in_the_background_and_a_jump_waits_for_them() {
    let _one = crate::window::posted_alone();
    let area = crate::session::tests::Area::new();
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    let path = area.0.join("jump");
    uncounted(&mut a, &path);
    let revision = a.tab().buf.doc.revision();
    a.push(Cmd::GotoLine(3));
    assert!(!a.tab().view.queue.is_empty());
    crate::window::run_posted(&mut a, |a| lines(a).is_some());
    assert_eq!((lines(&a), a.tab().buf.doc.revision()), (total(), revision));
    // The jump then waits for the line's page. This source tells no window when
    // it arrives, as a real one does, so ask until it has.
    crate::window::pump_queued(&mut a);
    assert_eq!((a.tab().view.caret, a.tab().view.queue.len()), (32, 0));
    drop(a);
    drop(area);
    assert!(!path.try_exists().unwrap());
}

#[test]
fn counting_waits_for_a_conversion_and_is_redone_after_an_edit_or_a_failed_read() {
    use crate::tab::Counting;
    let _one = crate::window::posted_alone();
    let area = crate::session::tests::Area::new();
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    let path = area.0.join("again");
    uncounted(&mut a, &path);
    let original = std::fs::read(&path).unwrap();

    // While something else holds this snapshot, nothing starts.
    a.tab_mut().buf.pretend_writing(None);
    a.count_lines();
    assert!(matches!(a.tab().buf.counting, Counting::Idle));
    a.tab_mut().buf.pretend_idle();

    // Overtaken by an edit: that answer is dropped and another asked for.
    a.count_lines();
    a.tab_mut().buf.doc.edit(0, 0, b"\n", 0, EditKind::Single);
    crate::window::run_posted(&mut a, |a| lines(a).is_some());
    assert_eq!(lines(&a), total().map(|n| n + 1));
    assert!(a.tab_mut().buf.doc.undo(0).is_some());

    // A file that cannot be read is left for the timer, not asked for in a loop.
    a.tab().buf.source.drop_pages();
    std::fs::OpenOptions::new().write(true).open(&path).unwrap().set_len(1).unwrap();
    assert_eq!(lines(&a), None);
    a.count_lines();
    crate::window::run_posted(&mut a, |a| matches!(a.tab().buf.counting, Counting::Failed));
    a.count_lines();
    assert!(matches!(a.tab().buf.counting, Counting::Failed));
    std::fs::write(&path, original).unwrap();
    // Not at the very next tick either.
    a.recount_lines(std::time::Instant::now());
    assert!(matches!(a.tab().buf.counting, Counting::Failed));
    a.recount_lines(std::time::Instant::now() + std::time::Duration::from_secs(5));
    crate::window::run_posted(&mut a, |a| lines(a).is_some());
    assert_eq!(lines(&a), total());
    drop(a);
    drop(area);
    assert!(!path.try_exists().unwrap());
}
