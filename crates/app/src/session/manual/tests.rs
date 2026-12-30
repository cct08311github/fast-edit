use super::*;
use crate::edit::Cmd;
use crate::session::tests::Area;
use crate::watch;
use crate::window::{posted_alone, run_posted};
use fastedit_core::{Access, EditKind};
use fastedit_core::session::SPARE_TABS;
use std::fs;
use windows::Win32::Foundation::HWND;

fn app() -> App {
    App::new(HWND::default(), 96.0).unwrap()
}

fn idle(a: &App) -> bool {
    a.journal.manual == Transfer::Idle
}

#[test]
fn an_export_with_a_lost_reply_still_opens_and_cannot_be_replaced() {
    use crate::files::interruption::{fail_at, Point};
    let d = Area::new();
    let path = d.0.join("tabs.fes");
    let s = Session { tabs: vec![d.entry(1)], ..Default::default() };
    let lost = fail_at(Point::AfterRename, 64, || write(&path, s.clone()));
    assert!(lost.is_err_and(|e| e.to_string().contains("請先確認") && error_code(&e) == Some(64)));
    let saved = fs::read(&path).unwrap();
    let opened = read(&path).unwrap();
    assert_eq!(opened.session.tabs.len(), 1);
    assert_eq!(opened.session.tabs[0].path, s.tabs[0].path);
    let retry = write(&path, Session { tabs: vec![d.entry(2)], ..Default::default() });
    assert!(retry.is_err_and(|e| e.to_string().contains("目標已存在")));
    assert_eq!(fs::read(&path).unwrap(), saved);
}

#[test]
fn file_roundtrip_is_separate_from_drafts_and_reopens_only_the_selected_file() {
    let _one = posted_alone();
    let d = Area::new();
    let path = d.0.join("tabs.fes");
    let mut s = Session { tabs: vec![d.entry(0), d.entry(1), d.entry(2)], active: 1, ..Default::default() };
    s.tabs[0].digest = Some([7; 32]);
    let mut a = app();
    a.merge_tabs(&s);
    a.tabs[2].buf.temporary = true;
    a.recent_files.add(&d.0.join("private.txt"));
    a.add_tab();
    a.save_session_file(path.clone());
    assert!(a.journal.manual_writing() && a.unsaved());
    a.quit_asked();
    assert!(!a.may_quit());
    run_posted(&mut a, idle);
    assert!(a.may_quit() && a.modals.is_empty());
    let bytes = fs::read(&path).unwrap();
    let (generation, saved) = Session::decode_generation(&bytes).unwrap();
    assert_eq!((generation, saved.tabs.len(), saved.active), (0, 2, 1));
    assert!(saved.recent.is_empty());
    assert!(saved.tabs.iter().all(|e| e.backup.is_none() && e.digest.is_none() && e.local_only));
    assert_eq!(saved.tabs[0].mark, s.tabs[0].mark);
    assert_eq!(saved.tabs[1].stamp, s.tabs[1].stamp);

    let mut b = app();
    b.toggle_recent();
    b.load_session_file(path.clone());
    run_posted(&mut b, |b| idle(b) && b.tab().buf.wanted().is_none());
    assert!(b.modals.is_empty() && !b.recent_files.on && b.journal.store.is_none());
    assert_eq!((b.tabs.len(), b.active), (2, 1));
    assert!(b.tabs[0].buf.parked.is_some() && b.tabs[0].buf.wanted().is_none());
    assert_eq!(b.tabs[0].buf.opening, 0);
    assert_eq!(b.tab().buf.state, State::Ready);
    assert_eq!((b.tab().view.caret, b.tab().view.anchor), (9, 6));
    watch::unwatch(b.id());

    b.set_color(5);
    b.save_session_file(path.clone());
    run_posted(&mut b, idle);
    assert!(matches!(b.modals.front().map(|m| &m.ask), Some(Ask::Error(_))));
    assert_eq!(fs::read(path).unwrap(), bytes);
}

#[test]
fn a_changed_file_in_an_imported_list_waits_for_an_explicit_reload() {
    let _one = posted_alone();
    let d = Area::new();
    let list = d.0.join("saved.fes");
    let entry = d.entry(0);
    let path = PathBuf::from(entry.path.as_ref().unwrap());
    write(&list, Session { tabs: vec![entry], ..Session::default() }).unwrap();
    fs::write(&path, b"new").unwrap();
    let mut a = app();
    a.load_session_file(list);
    run_posted(&mut a, |a| idle(a) && a.tab().buf.wanted().is_none());
    let b = &a.tab().buf;
    assert!(b.parked.is_some() && !b.can_save() && b.local_only);
    assert!(b.message.contains("工作階段") && b.message.contains("F5"), "{}", b.message);
    a.leave(a.id(), crate::tab::After::Open(path.clone()));
    run_posted(&mut a, |a| a.tab().buf.wanted().is_none() && a.tab().buf.state == State::Ready);
    let t = a.tab();
    assert!(t.buf.local_only && t.buf.parked.is_none() && !t.buf.doc.dirty());
    assert_eq!(t.buf.doc.snapshot().read(0, 3, Access::Block).unwrap(), b"new");
    assert!(t.view.caret <= 3 && t.view.anchor <= 3 && t.view.top <= 3);
    assert_eq!(fs::read(path).unwrap(), b"new");
    watch::unwatch(a.id());
}

#[test]
fn an_import_prompt_outlives_the_tab_that_was_in_front() {
    let _one = posted_alone();
    let d = Area::new();
    let list = d.0.join("consent.fes");
    let e = Entry { path: Some(r"\\share.test\public\sample.txt".into()), ..Default::default() };
    fs::write(&list, Session { tabs: vec![e], ..Session::default() }.encode().unwrap()).unwrap();
    let mut a = app();
    let first = a.id();
    a.load_session_file(list.clone());
    run_posted(&mut a, |a| !a.modals.is_empty());
    a.new_tab();
    a.remove_tabs(&[first], a.id());
    assert!(a.at(first).is_none());
    let m = a.next_question(None).ok().unwrap();
    assert!(a.present(m.tab, &m.ask));
    let Ask::Import(batch, _) = m.ask else { panic!() };
    a.answer(|a| a.answer_import(batch, false));
    assert!(idle(&a));
    a.load_session_file(list);
    run_posted(&mut a, |a| !a.modals.is_empty());
    let Ask::Import(batch, _) = a.modals.pop_front().unwrap().ask else { panic!() };
    a.answer_import(batch, false);
    assert!(idle(&a) && a.tabs.len() == 1);
}

#[test]
fn import_checks_space_before_consent_and_again_after_new_work() {
    let _one = posted_alone();
    let batch = || {
        let tabs = (0..MAX_TABS - SPARE_TABS).map(|n| Entry {
            path: Some(format!(r"\\share.test\public\item-{n}.txt")),
            ..Default::default()
        }).collect();
        let mut session = Session { tabs, ..Default::default() };
        let questions = instance::session_questions(&mut session).unwrap();
        Import { session, questions }
    };
    for early in [false, true] {
        let mut a = app();
        let first = a.id();
        assert!(a.begin_manual(Transfer::Reading));
        let type_text = |a: &mut App| a.push(Cmd::Insert("keep".into(), EditKind::Typing));
        if early {
            type_text(&mut a);
        }
        a.begin_import(batch());
        if !early {
            let Ask::Import(batch, _) = a.modals.pop_front().unwrap().ask else { panic!() };
            type_text(&mut a);
            a.answer_import(batch, true);
        }
        assert!(idle(&a));
        assert!(matches!(a.modals.pop_front().unwrap().ask, Ask::Error(text) if text.contains("容量上限")));
        assert!(a.modals.is_empty() && a.id() == first && a.tabs.len() == 1 && a.tab().buf.doc.dirty());
    }
}

#[test]
fn a_nearly_full_import_reserves_only_the_possible_recent_names() {
    let mut a = app();
    let paths = |count| Session {
        tabs: (0..count).map(|i| Entry {
            path: Some(format!(r"C:\{}item-{i}", "a\\".repeat(14988))),
            ..Default::default()
        }).collect(),
        ..Default::default()
    };
    assert!(a.recent_files.on);
    assert!(a.check_room(&paths(260)).is_ok());
    let full = paths(260);
    for e in full.tabs.iter().rev().take(fastedit_core::shelf::RECENT) {
        a.recent_files.add(Path::new(e.path.as_ref().unwrap()));
    }
    assert!(a.check_room(&full).is_ok());
    assert!(a.check_room(&paths(276)).is_err());
    a.recent_files.set_on(false);
    assert!(a.check_room(&paths(276)).is_ok());
}

#[test]
fn already_open_files_never_need_network_or_large_batch_consent() {
    let _one = posted_alone();
    let d = Area::new();
    let list = d.0.join("duplicates.fes");
    let mut a = app();
    let first = a.id();
    let known = r"\\known.test\share\file.txt";
    a.tab_mut().buf.path = Some(known.into());
    let mut tabs = vec![Entry { path: Some(known.to_owned()), ..Default::default() }];
    // Entry zero would be pinned after the unpinned network entry.
    tabs.extend((1..=fastedit_core::tabs::ASK_ABOVE).map(|n| d.entry(n)));
    assert_eq!(tabs.len(), fastedit_core::tabs::ASK_ABOVE + 1);
    fs::write(&list, Session { tabs, ..Session::default() }.encode().unwrap()).unwrap();
    a.load_session_file(list);
    run_posted(&mut a, |a| idle(a) || !a.modals.is_empty());
    assert!(idle(&a) && a.modals.is_empty());
    assert_eq!((a.id(), a.tabs.len()), (first, fastedit_core::tabs::ASK_ABOVE + 1));
    assert_eq!(a.tabs.iter().filter(|t| t.buf.path.as_deref() == Some(Path::new(known))).count(), 1);
    assert!(a.tabs.iter().all(|t| t.buf.opening == 0));
}

#[test]
fn network_prompts_follow_remaining_servers_even_between_answers() {
    let _one = posted_alone();
    let d = Area::new();
    let list = d.0.join("servers.fes");
    let host = |n| format!(r"\\host{n}.test\share\doc.txt");
    let tabs = (0..9).map(|n| Entry { path: Some(host(n)), ..Default::default() }).collect();
    fs::write(&list, Session { tabs, ..Session::default() }.encode().unwrap()).unwrap();
    for late in [false, true] {
        let mut a = app();
        let first = a.id();
        a.push(Cmd::Insert("keep".into(), EditKind::Typing));
        if !late {
            a.tab_mut().buf.path = Some(host(0).into());
        }
        a.load_session_file(list.clone());
        run_posted(&mut a, |a| !a.modals.is_empty());
        let Ask::Import(batch, text) = a.modals.pop_front().unwrap().ask else { panic!() };
        assert_eq!(a.tabs.len(), 1);
        assert!(text.contains(if late { "第 1／2 組" } else { "第 1／1 組" }));
        assert_eq!(text.contains("host0.test"), late);
        assert_eq!(text.contains("host8.test"), !late);
        if late {
            a.tab_mut().buf.path = Some(host(8).into());
        }
        a.answer_import(batch, true);
        assert!(idle(&a) && a.modals.is_empty());
        assert_eq!((a.id(), a.tabs.len()), (first, 9));
        assert!(a.tabs.iter().all(|t| t.buf.opening == 0));
        assert_eq!(a.tab().buf.doc.snapshot().read(0, 4, Access::Cached).unwrap(), b"keep");
    }
}

#[test]
fn removing_an_earlier_duplicate_preserves_the_imported_selection_if_the_window_empties() {
    let _one = posted_alone();
    let d = Area::new();
    let list = d.0.join("selection.fes");
    let mut tabs = vec![d.entry(1), d.entry(2), d.entry(3)];
    let selected = PathBuf::from(tabs[2].path.as_ref().unwrap());
    let mut a = app();
    a.tab_mut().buf.path = Some(PathBuf::from(tabs[0].path.as_ref().unwrap()));
    tabs.push(Entry { path: Some(r"\\later.test\share\doc.txt".into()), ..Default::default() });
    fs::write(&list, Session { tabs, active: 2, ..Session::default() }.encode().unwrap()).unwrap();
    a.load_session_file(list);
    run_posted(&mut a, |a| !a.modals.is_empty());
    let Ask::Import(batch, _) = a.modals.pop_front().unwrap().ask else { panic!() };
    let first = a.id();
    a.new_tab();
    a.remove_tabs(&[first], a.id());
    assert!(a.pristine());
    a.answer_import(batch, true);
    run_posted(&mut a, |a| idle(a) && a.tab().buf.wanted().is_none());
    assert_eq!((a.tabs.len(), a.active), (3, 1));
    assert_eq!(a.tab().buf.path.as_ref(), Some(&selected));
    assert_eq!(a.tab().buf.state, State::Ready);
    assert!(a.tabs.iter().filter(|t| t.id != a.id()).all(|t| t.buf.parked.is_some() && t.buf.opening == 0));
    watch::unwatch(a.id());
}

#[test]
fn importing_similar_spellings_keeps_the_current_file_and_the_distinct_unicode_name() {
    let _one = posted_alone();
    let d = Area::new();
    let mut a = app();
    let first = a.id();
    let existing = d.0.join("k.txt");
    let distinct = d.0.join("K.txt");
    a.tab_mut().buf.path = Some(existing.clone());
    a.push(Cmd::Insert("kept".into(), EditKind::Typing));
    let list = d.0.join("letters.fes");
    let entries = [d.0.join("K.txt"), distinct.clone()].map(|p| Entry {
        path: Some(p.to_str().unwrap().to_owned()), enc: Some(Enc::Utf8), ..Default::default()
    });
    fs::write(&list, Session { tabs: entries.into(), ..Default::default() }.encode().unwrap()).unwrap();
    a.load_session_file(list);
    run_posted(&mut a, idle);
    assert_eq!((a.id(), a.tabs.len()), (first, 2));
    assert_eq!(a.tab().buf.path.as_ref(), Some(&existing));
    assert_eq!(a.tab().buf.doc.snapshot().read(0, 4, Access::Cached).unwrap(), b"kept");
    assert!(a.tabs[1].buf.parked.is_some() && a.tabs[1].buf.opening == 0);
    assert_eq!(a.tabs[1].buf.path.as_ref(), Some(&distinct));
    assert!(a.modals.is_empty());
}

#[test]
fn reading_preserves_new_input_and_all_names_claimed_in_the_meantime() {
    let _one = posted_alone();
    let d = Area::new();
    let path = d.0.join("tabs.fes");
    let s = Session { tabs: (0..4).map(|n| d.entry(n)).collect(), ..Default::default() };
    fs::write(&path, s.encode().unwrap()).unwrap();
    for ime in [true, false] {
        let mut a = app();
        let first = a.id();
        a.load_session_file(path.clone());
        if ime {
            a.tab_mut().view.comp = Some((vec![0x4e2d], 0));
        } else {
            a.push(Cmd::Insert("late".into(), EditKind::Typing));
        }
        a.add_tab();
        a.tabs[1].buf.path = s.tabs[1].path.as_ref().map(PathBuf::from);
        a.tabs[1].buf.pretend_opening(PathBuf::from(s.tabs[2].path.as_ref().unwrap()), false);
        a.tabs[1].buf.pretend_writing(s.tabs[3].path.as_ref().map(PathBuf::from));
        run_posted(&mut a, idle);
        assert_eq!((a.id(), a.tabs.len()), (first, 3));
        assert!(a.tabs[0].mark.pinned && a.tabs[0].buf.local_only);
        assert_eq!(a.tabs[0].buf.opening, 0);
        assert_eq!(a.tab().view.comp.is_some(), ime);
        if !ime {
            assert_eq!(a.tab().buf.doc.snapshot().read(0, 4, Access::Cached).unwrap(), b"late");
        }
        assert!(a.manual_session().is_err());
    }
}

#[test]
fn untrusted_lists_cannot_reference_private_backups_or_change_settings() {
    let d = Area::new();
    let path = d.0.join("bad.fes");
    let s = Session { tabs: vec![d.entry(0)], ..Default::default() };
    let refuse = |bytes: Vec<u8>| {
        fs::write(&path, bytes).unwrap();
        assert!(read(&path).is_err());
    };
    refuse(s.encode_generation(1).unwrap());
    refuse(Session::default().encode().unwrap());
    for e in [
        Entry { backup: Some([4; 16]), ..Default::default() },
        Entry { backup: Some([4; 16]), ..s.tabs[0].clone() },
        Entry { digest: Some([4; 32]), ..s.tabs[0].clone() },
        Entry { path: Some(r"\\host@SSL\share\file".into()), ..Default::default() },
        Entry { path: Some(r"\\?\C:\file".into()), ..Default::default() },
        Entry { path: Some("\\\\ho\u{202e}st\\share\\file".into()), ..Default::default() },
    ] {
        refuse(Session { tabs: vec![e], ..Default::default() }.encode().unwrap());
    }
    let recent = vec![s.tabs[0].path.clone().unwrap()];
    refuse(Session { recent, ..s.clone() }.encode().unwrap());
    let mut corrupt = s.encode().unwrap();
    corrupt[32] ^= 1;
    refuse(corrupt);
    refuse(vec![0; MAX_BYTES + 1]);
    assert!(read(Path::new(r"\\server.test\share\list.fes")).is_err());
}

#[test]
fn a_link_is_not_a_local_session_directory() {
    let d = Area::new();
    let folder = d.0.join("real");
    let link = d.0.join("link");
    fs::create_dir(&folder).unwrap();
    let session = Session { tabs: vec![d.entry(0)], ..Default::default() };
    fs::write(folder.join("old.fes"), session.encode().unwrap()).unwrap();
    files::tests::junction(&link, &folder);
    let loaded = read(&link.join("old.fes"));
    let saved = write(&link.join("new.fes"), session);
    fs::remove_dir(link).unwrap();
    assert!(loaded.is_err() && saved.is_err());
    assert!(!folder.join("new.fes").exists());
    assert_eq!(fs::read_dir(folder).unwrap().count(), 1);
}

#[test]
fn network_consent_is_all_or_nothing_and_untrusted_flags_cannot_authorize_reads() {
    let _one = posted_alone();
    let d = Area::new();
    let path = d.0.join("network.fes");
    let mut s = Session { tabs: vec![d.entry(0)], ..Default::default() };
    for n in 0..9 {
        s.tabs.push(Entry { path: Some(format!(r"\\host{n}.test\share\doc.txt")), local_only: n % 2 == 0, ..Default::default() });
    }
    fs::write(&path, s.encode().unwrap()).unwrap();
    let mut a = app();
    let first = a.id();
    a.load_session_file(path.clone());
    run_posted(&mut a, |a| !a.modals.is_empty());
    for page in 1..=2 {
        let m = a.next_question(None).ok().unwrap();
        assert!(a.present(m.tab, &m.ask));
        let Ask::Import(batch, text) = m.ask else { panic!() };
        assert!(text.contains(&format!("第 {page}／2 組")));
        assert!(text.contains(if page == 1 { "host0.test" } else { "host8.test" }));
        assert!(batch.session.tabs[0].local_only);
        assert!(batch.session.tabs[1..].iter().all(|e| !e.local_only));
        a.answer(|a| a.answer_import(batch, page == 1));
        assert_eq!((a.id(), a.tabs.len(), a.tab().buf.opening), (first, 1, 0));
    }
    assert!(idle(&a) && a.modals.is_empty());

    // Even after consent, a window with work in progress keeps focus and
    // leaves every new tab dormant. No test needs a real network share.
    a.push(Cmd::Insert("draft".into(), EditKind::Typing));
    a.load_session_file(path);
    run_posted(&mut a, |a| !a.modals.is_empty());
    for _ in 0..2 {
        let Ask::Import(batch, _) = a.modals.pop_front().unwrap().ask else { panic!() };
        assert_eq!(a.tabs.len(), 1);
        a.answer_import(batch, true);
    }
    assert!(idle(&a) && a.id() == first && a.tabs.len() == 11);
    assert!(a.tabs.iter().filter(|t| t.id != first).all(|t| t.buf.parked.is_some() && t.buf.opening == 0));
}

#[test]
fn failed_transfers_leave_the_live_journal_and_edits_alone() {
    let _one = posted_alone();
    let d = Area::new();
    let saved = Session { tabs: vec![d.entry(0)], ..Default::default() };
    d.seed(&saved);
    let mut a = app();
    a.begin_session(Some(d.0.clone()));
    run_posted(&mut a, |a| !a.journal.starting() && a.tab().buf.state == State::Ready);
    let store = a.journal.store.clone().unwrap();
    let settings = a.settings();
    let tab = a.id();
    a.push(Cmd::Insert("typed".into(), EditKind::Typing));
    let revision = a.tab().buf.doc.revision();
    let broken = d.0.join("broken.fes");
    fs::write(&broken, b"bad header").unwrap();
    a.load_session_file(broken);
    run_posted(&mut a, idle);
    let name = d.0.join("draft.fes");
    a.save_session_file(name.clone());
    assert!(idle(&a) && !name.exists());
    assert_eq!(a.modals.len(), 2);
    assert!(a.modals.iter().all(|m| matches!(m.ask, Ask::Error(_))));
    assert_eq!((a.id(), a.tabs.len(), a.tab().buf.doc.revision()), (tab, 1, revision));
    assert!(a.tab().buf.doc.dirty());
    assert_eq!(a.settings(), settings);
    assert!(Arc::ptr_eq(&store, a.journal.store.as_ref().unwrap()));
    assert_eq!(a.journal.last, Some(saved));
    watch::unwatch(tab);
}

#[test]
fn large_batches_and_thread_failures_leave_the_original_tab_intact() {
    let _one = posted_alone();
    let d = Area::new();
    let path = d.0.join("many.fes");
    let mut s = Session::default();
    for n in 0..=fastedit_core::tabs::ASK_ABOVE {
        s.tabs.push(Entry { path: Some(spelling(&d.0.join(format!("unused-{n}"))).unwrap()), ..Default::default() });
    }
    fs::write(&path, s.encode().unwrap()).unwrap();
    let mut a = app();
    let first = a.id();
    a.load_session_file(path.clone());
    run_posted(&mut a, |a| !a.modals.is_empty());
    let Ask::Import(batch, question) = a.modals.pop_front().unwrap().ask else { panic!() };
    assert!(question.contains("是否開啟這批檔案"));
    a.answer_import(batch, false);
    assert_eq!((a.id(), a.tabs.len()), (first, 1));
    background::FAIL.set(true);
    a.load_session_file(path);
    a.merge_tabs(&s);
    a.save_session_file(d.0.join("never-created.fes"));
    background::FAIL.set(false);
    assert!(idle(&a) && a.modals.len() == 2);
    assert!(!d.0.join("never-created.fes").exists());
}

#[test]
fn imported_tabs_must_leave_room_for_a_checkpoint() {
    let mut a = app();
    let many = Session { tabs: vec![Entry::default(); MAX_TABS - SPARE_TABS], ..Default::default() };
    assert!(a.check_room(&many).is_ok());
    a.push(Cmd::Insert("draft".into(), EditKind::Typing));
    assert!(a.check_room(&many).is_err());
    let large =
        Session { tabs: vec![Entry { path: Some("x".repeat(2100)), ..Default::default() }; MAX_TABS - 1], ..Default::default() };
    assert!(a.check_room(&large).is_err());
}

#[test]
fn a_parked_draft_named_or_not_prevents_export_even_next_to_a_saved_file() {
    let d = Area::new();
    for name in [Some(spelling(&d.0.join("old.txt")).unwrap()), None] {
        let mut a = app();
        let draft = Entry { path: name, backup: Some([7; 16]), ..Default::default() };
        a.merge_tabs(&Session { tabs: vec![d.entry(1), draft], ..Default::default() });
        assert!(a.tabs[1].buf.dormant_draft() && a.tabs[1].buf.doc.dirty());
        let destination = d.0.join("blocked.fes");
        a.save_session_file(destination.clone());
        assert!(idle(&a) && !destination.exists() && a.tabs.len() == 2);
        assert!(matches!(a.modals.front().map(|m| &m.ask), Some(Ask::Error(e)) if e.contains("儲存修改")));
    }
}

#[test]
fn export_rejects_private_fields_before_creating_a_file() {
    let d = Area::new();
    let path = d.0.join("private.fes");
    let file = d.entry(1);
    let refuse = |s| {
        assert!(write(&path, s).is_err_and(|e| e.to_string().contains("儲存工作階段")));
        assert!(!path.exists());
    };
    refuse(Session::default());
    refuse(Session { tabs: vec![file.clone()], recent: vec![file.path.clone().unwrap()], ..Default::default() });
    for entry in [
        Entry { path: None, ..file.clone() },
        Entry { backup: Some([1; 16]), ..file.clone() },
        Entry { previous_backup: Some([2; 16]), ..file.clone() },
        Entry { digest: Some([3; 32]), ..file },
    ] {
        refuse(Session { tabs: vec![entry], ..Default::default() });
    }
}

#[test]
fn export_and_an_empty_window_leave_the_same_spare_tabs() {
    let d = Area::new();
    let a = app();
    let entry = |n: usize| Entry {
        path: Some(spelling(&d.0.join(format!("saved-{n}.txt"))).unwrap()),
        ..Default::default()
    };
    let limit = MAX_TABS - SPARE_TABS;
    let mut list = Session { tabs: (0..limit).map(entry).collect(), ..Default::default() };
    let path = d.0.join("fits.fes");
    write(&path, list.clone()).unwrap();
    let read_back = read(&path).unwrap();
    assert_eq!(read_back.session.tabs.len(), limit);
    a.check_room(&read_back.session).unwrap();
    list.tabs.push(entry(limit));
    assert!(a.check_room(&list).is_err());
    let rejected = d.0.join("too-many.fes");
    assert!(write(&rejected, list).is_err_and(|e| e.to_string().contains("容量上限")));
    assert!(!rejected.exists());
}

#[test]
fn a_pending_file_is_busy_even_when_another_tab_can_be_exported() {
    let mut a = app();
    a.tab_mut().buf.path = Some(r"C:\saved.txt".into());
    assert_eq!(a.manual_session().unwrap().tabs.len(), 1);
    a.add_tab();
    a.tabs[1].buf.pretend_opening(r"C:\pending.txt".into(), false);
    assert!(a.manual_session().is_err_and(|e| e.to_string().contains("正在處理")));
}

#[test]
fn a_missing_list_retains_the_native_error_and_a_bad_location_has_guidance() {
    let d = Area::new();
    let error = read(&d.0.join("missing.fes")).err().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
    assert!(error.raw_os_error().is_some() && !error.to_string().contains("本機資料夾"));
    let invalid = read(Path::new("relative.fes")).err().unwrap();
    assert_eq!(invalid.kind(), io::ErrorKind::InvalidInput);
    assert!(invalid.to_string().contains("本機資料夾"));
    for code in [5, 32] {
        assert_eq!(location_error(io::Error::from_raw_os_error(code)).raw_os_error(), Some(code));
    }
}

#[test]
fn an_import_finishing_during_quit_neither_opens_tabs_nor_inserts_an_error() {
    let _one = posted_alone();
    let d = Area::new();
    let good = d.0.join("ready.fes");
    let bad = d.0.join("broken.fes");
    let entry = d.entry(1);
    write(&good, Session { tabs: vec![entry.clone()], ..Default::default() }).unwrap();
    fs::write(&bad, b"broken").unwrap();
    for path in [&good, &bad] {
        for dirty in [false, true] {
            let mut a = app();
            if dirty {
                a.push(Cmd::Insert("keep".into(), EditKind::Typing));
            }
            let before = a.id();
            a.load_session_file(path.clone());
            assert!(!idle(&a));
            a.quit_asked();
            assert_eq!((a.quit, a.round.is_some()), (!dirty, dirty));
            run_posted(&mut a, idle);
            assert_eq!((a.id(), a.tabs.len(), a.modals.len()), (before, 1, usize::from(dirty)));
            assert!(a.modals.iter().all(|m| matches!(m.ask, Ask::Dirty(_))));
            assert!(a.tab().buf.message.contains("取消載入工作階段"));
            a.carry_on();
            if dirty {
                a.modals.pop_front().unwrap();
                assert!(a.tab().buf.doc.dirty());
            }
            a.load_session_file(good.clone());
            run_posted(&mut a, |a| idle(a) && a.tabs.iter().all(|t| t.buf.wanted().is_none()));
            assert_eq!(a.tabs.len(), 1 + usize::from(dirty));
            assert!(a.modals.is_empty());
            assert!(a.tabs.iter().any(|t| t.buf.path.as_deref() == entry.path.as_deref().map(Path::new)));
        }
    }
}

#[test]
fn answering_an_import_while_quitting_releases_the_transfer() {
    let _one = posted_alone();
    let mut a = app();
    let before = a.id();
    assert!(a.begin_manual(Transfer::Reading));
    let entry = Entry { path: Some(r"\\test.example\share\file".into()), ..Default::default() };
    let mut session = Session { tabs: vec![entry], ..Default::default() };
    let questions = instance::session_questions(&mut session).unwrap();
    let batch = Import { session, questions };
    a.next_import(Box::new(batch));
    let Ask::Import(batch, _) = a.modals.pop_front().unwrap().ask else { panic!() };
    a.quit_asked();
    a.answer_import(batch, true);
    assert!(idle(&a) && a.quit && a.modals.is_empty() && a.id() == before);
    assert!(a.tab().buf.message.contains("取消載入工作階段"));
    a.carry_on();
    assert!(a.begin_manual(Transfer::Reading));
}

#[test]
fn interrupted_transfers_allow_retry_and_a_failed_export_cancels_quit() {
    let _one = posted_alone();
    let d = Area::new();
    for writing in [false, true] {
        let mut a = app();
        a.tab_mut().buf.path = Some(d.entry(1).path.unwrap().into());
        assert!(a.begin_manual(if writing { Transfer::Writing } else { Transfer::Reading }));
        a.run_manual(|| panic!("worker interrupted"));
        if writing {
            a.quit_asked();
            assert!(a.quit && !a.may_quit());
        }
        run_posted(&mut a, idle);
        assert!(!a.quit && !a.unsaved() && a.modals.len() == 1);
        assert!(matches!(a.modals.pop_front().unwrap().ask, Ask::Error(s) if s.contains("中斷")));
        let retry = d.0.join(format!("retry-{writing}.fes"));
        a.save_session_file(retry.clone());
        run_posted(&mut a, idle);
        assert!(a.modals.is_empty() && read(&retry).is_ok());
    }
}

#[test]
fn export_rejects_the_private_state_directory_without_leaving_a_file() {
    let d = Area::new();
    let folder = d.0.join("FastEdit").join(files::store::FOLDER);
    fs::create_dir_all(&folder).unwrap();
    let path = folder.join("list.fes");
    let session = Session { tabs: vec![d.entry(1)], ..Default::default() };
    files::with_test_data(&d.0, || {
        let refused = write(&path, session.clone());
        assert!(refused.is_err_and(|e| e.to_string().contains("私用資料夾")));
        assert!(!path.try_exists().unwrap() && fs::read_dir(&folder).unwrap().next().is_none());
        let retry = d.0.join("list.fes");
        write(&retry, session).unwrap();
        assert_eq!(read(&retry).unwrap().session.tabs.len(), 1);
    });
}
