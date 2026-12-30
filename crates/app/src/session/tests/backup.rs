use super::*;
use crate::tab::After;
use crate::watch;
use std::os::windows::fs::OpenOptionsExt;
use crate::memory::Parked;
use crate::protection::Protection;

fn start(area: &Area) -> App {
    let mut a = app();
    a.begin_session(Some(area.0.clone()));
    run_posted(&mut a, |a| a.journal.loading.is_none());
    a
}

fn insert(a: &mut App, text: &str) {
    a.push(Cmd::Insert(text.into(), EditKind::Typing));
}

fn bytes(a: &App) -> Vec<u8> {
    let s = a.tab().buf.doc.snapshot();
    s.read(0, s.len(), Access::Block).unwrap()
}

#[track_caller]
fn finish(a: &mut App) {
    run_posted(a, |a| !a.journal.writing);
    assert!(!a.journal.failed, "{:?}", a.kept);
}

#[track_caller]
fn durable(a: &mut App) {
    a.checkpoint(true);
    finish(a);
}

fn draft_dir(d: &Area) -> PathBuf {
    d.0.join("FastEdit").join(files::store::FOLDER).join("backups")
}

#[test]
fn clearing_recent_covers_background_opens_and_saves_already_in_flight() {
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    let path = PathBuf::from(d.entry(5).path.unwrap());
    a.open_file(path.clone());
    a.forget();
    run_posted(&mut a, |a| a.tab().buf.wanted().is_none() && a.tab().buf.state == State::Ready);
    assert_eq!(a.tab().buf.path.as_ref(), Some(&path));
    assert!(a.recent_files.on && a.recent_files.files.is_empty());
    insert(&mut a, "new");
    let target = d.0.join("another.txt");
    a.save(a.id(), Some(target.clone()), false);
    assert!(a.tab().buf.writing());
    a.toggle_recent();
    a.toggle_recent();
    run_posted(&mut a, |a| !a.tab().buf.writing());
    assert!(a.recent_files.on && a.recent_files.files.is_empty());
    assert_eq!(fs::read(&target).unwrap(), bytes(&a));
    durable(&mut a);
    assert!(a.journal.last.as_ref().unwrap().recent.is_empty());
    watch::unwatch(a.id());
}

#[test]
fn clearing_recent_during_a_save_covers_each_wait_and_its_overwrite_answer() {
    let _one = posted_alone();
    #[derive(Debug, Clone, Copy)]
    enum Wait { Copy, Compare, Target, Answer }
    for wait in [Wait::Copy, Wait::Compare, Wait::Target, Wait::Answer] {
        let d = Area::new();
        let mut a = start(&d);
        let path = d.0.join("original.txt");
        fs::write(&path, b"original").unwrap();
        a.open_file(path.clone());
        run_posted(&mut a, |a| a.tab().buf.wanted().is_none() && a.tab().buf.state == State::Ready);
        let tab = a.id();
        for n in [1, 2] {
            a.recent_files.add(Path::new(&d.entry(n).path.unwrap()));
            durable(&mut a);
        }
        let records = |a: &App| a.journal.store.as_ref().unwrap().lock().unwrap().generations().unwrap();
        let before = records(&a);
        assert_eq!(before.len(), 2);
        assert!(before.iter().all(|s| !s.recent.is_empty()));
        let destination = match wait {
            Wait::Copy => {
                a.tab_mut().buf.state = State::ReadOnly;
                d.0.join("saved-copy.txt")
            }
            Wait::Compare => {
                insert(&mut a, "new ");
                a.tab_mut().buf.pretend_comparing();
                d.0.join("saved-move.txt")
            }
            Wait::Target | Wait::Answer => {
                insert(&mut a, "new ");
                a.tab_mut().buf.confirm_original = true;
                path.clone()
            }
        };
        let expected = bytes(&a);
        a.save(tab, Some(destination.clone()), false);
        assert_eq!(a.tab().buf.saving_to(), Some(&destination));
        if !matches!(wait, Wait::Answer) {
            a.forget();
        }
        if matches!(wait, Wait::Compare) {
            a.compared(0, true);
        }
        run_posted(&mut a, |a| !a.tab().buf.writing());
        if matches!(wait, Wait::Target | Wait::Answer) {
            let m = a.next_question(None).unwrap();
            assert!(a.present(tab, &m.ask));
            let Ask::SaveChanged(request) = m.ask else { panic!("missing confirmation") };
            if matches!(wait, Wait::Answer) {
                a.forget();
            }
            assert_eq!(fs::read(&path).unwrap(), b"original");
            a.answer(|a| a.replace_named_file(tab, *request));
            run_posted(&mut a, |a| !a.tab().buf.writing());
        }
        assert!(a.modals.is_empty() && !a.tab().buf.doc.dirty());
        assert_eq!(a.tab().buf.path.as_ref(), Some(&destination));
        assert_eq!(fs::read(&destination).unwrap(), expected);
        if destination != path {
            assert_eq!(fs::read(&path).unwrap(), b"original");
        }
        assert!(a.recent_files.on && a.recent_files.files.is_empty(), "{wait:?}");
        durable(&mut a);
        let after = records(&a);
        assert_eq!(after.len(), 2);
        assert!(after.iter().all(|s| s.recent.is_empty()), "{wait:?}");
        insert(&mut a, "again");
        // A private copy can need a page before the insertion is accepted.
        // A clean no-op save would not exercise the new list generation.
        crate::window::pump_queued(&mut a);
        assert!(a.tab().buf.doc.dirty(), "{wait:?}: {}", a.tab().buf.message);
        let next = bytes(&a);
        assert_ne!(next, expected, "{wait:?}");
        a.save(tab, None, false);
        assert!(a.tab().buf.writing(), "{wait:?}: {}", a.tab().buf.message);
        run_posted(&mut a, |a| !a.tab().buf.writing());
        assert!(a.modals.is_empty() && !a.tab().buf.doc.dirty(), "{wait:?}: {}", a.tab().buf.message);
        assert_eq!(fs::read(&destination).unwrap(), next, "{wait:?}");
        assert_eq!(a.recent_files.files, [destination], "{wait:?}");
        watch::unwatch(tab);
    }
}

#[test]
fn a_clean_restored_piece_tree_is_not_the_older_base_file() {
    let _one = posted_alone();
    let mut a = app();
    insert(&mut a, "saved edit");
    let t = a.tab_mut();
    t.buf.doc = Document::new(t.buf.doc.snapshot().clone());
    assert_eq!(t.buf.doc.revision(), 0);
    assert!(!t.buf.doc.dirty() && !t.buf.doc.has_history());
    t.set_encoding(Enc::Big5);
    assert_eq!(t.buf.doc.snapshot().enc, Enc::Utf8);
    assert_eq!(bytes(&a), b"saved edit");
}

#[test]
fn late_efs_survives_disconnect_or_refuses_a_plain_draft_without_efs() {
    let _one = posted_alone();
    let d = Area::new();
    let path = PathBuf::from(d.entry(1).path.unwrap());
    let before = Stamp { encrypted: false, ..Stamp::of_path(&path).unwrap() };
    let mut a = start(&d);
    a.tab_mut().buf.path = Some(path.clone());
    a.tab_mut().buf.stamp = Some(before);
    insert(&mut a, "edited");
    if !encrypt_fixture(&path) {
        // Without EFS, simulate the observation before losing the
        // original. The next real write must refuse plaintext.
        a.tab_mut().buf.stamp.as_mut().unwrap().encrypted = true;
        fs::remove_file(&path).unwrap();
        insert(&mut a, " again");
        assert!(!a.checkpoint(true));
        write_ends(&mut a);
        assert!(a.journal.failed && !a.tab().buf.protected() && a.tab().buf.backup_warning.is_some());
        assert!(a.tab().buf.receipt.is_none() && backups_of(&a).iter().all(Option::is_none));
        assert!(!draft_dir(&d).try_exists().unwrap() || count(&d) == 0);
        assert_eq!(bytes(&a), b"edited again");
        return;
    }
    assert!(!a.tab().buf.stamp.unwrap().encrypted);
    assert!(watch::watch(a.id(), a.tab().buf.token, path.clone(), before, false));
    durable(&mut a);
    assert!(a.tab().buf.stamp.unwrap().encrypted && a.tab().buf.confirm_original);
    assert!(a.tab().buf.protection.checkpoint().unwrap().is_none());
    assert!(a.tab().buf.receipt.unwrap().saved.encrypted);
    assert!(a.journal.last.as_ref().unwrap().tabs[0].stamp.unwrap().encrypted);
    fs::remove_file(&path).unwrap();
    watch::focus(a.id());
    run_posted(&mut a, |a| a.tab().buf.external == Some("檔案已被移除或改名"));
    insert(&mut a, " again");
    durable(&mut a);
    assert!(a.tab().buf.receipt.unwrap().saved.encrypted);
    drop(a);
    let mut a = start(&d);
    run_posted(&mut a, |a| !a.tab().buf.restoring());
    assert!(a.tab().buf.stamp.unwrap().encrypted && a.tab().buf.confirm_original);
    assert_eq!(bytes(&a), b"edited again");
    watch::unwatch(a.id());
}

#[test]
fn unavailable_efs_cannot_publish_a_plain_draft_under_a_confirmed_requirement() {
    use files::interruption::{before_reply, fail_at, Point};
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    insert(&mut a, "must be encrypted");
    a.tab().buf.protection.require();
    fail_at(Point::Encrypt, 6004, || before_reply(|| {
        a.checkpoint(true);
    }));
    write_ends(&mut a);
    assert!(a.journal.failed);
    assert!(!a.tab().buf.protected() && a.tab().buf.backup_warning.is_some());
    assert!(a.tab().buf.receipt.is_none() && backups_of(&a).is_empty());
    assert_eq!(count(&d), 0);
    assert_eq!(bytes(&a), b"must be encrypted");
}

#[test]
fn pending_name_is_never_bound_to_bytes_typed_in_an_empty_tab() {
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    let path = PathBuf::from(d.entry(1).path.unwrap());
    a.tab_mut().buf.pretend_opening(path.clone(), false);
    insert(&mut a, "draft");
    durable(&mut a);
    let entries = &a.journal.last.as_ref().unwrap().tabs;
    assert_eq!(entries.len(), 2);
    assert!(entries[0].path.is_none() && entries[0].backup.is_some());
    assert_eq!(entries[1].path.as_deref(), path.to_str());
    assert!(entries[1].backup.is_none());
    // A detached draft can carry the EFS requirement of a former file.
    // This metadata is not evidence about the file still opening.
    let t = a.tab_mut();
    t.buf.stamp = Some(Stamp { encrypted: true, ..Stamp::of_path(&path).unwrap() });
    t.buf.digest = Some([9; 32]);
    t.buf.confirm_original = true;
    let pending = t.session_entry().unwrap().unwrap();
    assert_eq!(pending.path.as_deref(), path.to_str());
    assert!(pending.stamp.is_none() && pending.digest.is_none() && !pending.confirm_original);
    drop(a);
    let mut a = start(&d);
    run_posted(&mut a, |a| !a.tab().buf.restoring());
    assert!(a.tab().buf.path.is_none() && a.tab().buf.doc.dirty());
    assert_eq!(bytes(&a), b"draft");
    a.save(a.id(), None, false);
    assert!(matches!(a.modals.front().map(|m| &m.ask), Some(Ask::SaveAs)));
}

#[test]
fn an_efs_upgrade_that_fails_keeps_the_old_draft_readable_and_protects_its_next_write() {
    use files::interruption::{before_reply, fail_at, Point};
    let _one = posted_alone();
    for named in [false, true] {
        let d = Area::new();
        let mut a = start(&d);
        let path = d.0.join("original.txt");
        if named {
            fs::write(&path, []).unwrap();
            a.tab_mut().buf.path = Some(path.clone());
            a.tab_mut().buf.stamp = Some(Stamp::of_path(&path).unwrap());
        }
        insert(&mut a, "old");
        durable(&mut a);
        let first = a.tab().buf.receipt.unwrap().saved;
        assert!(!first.encrypted);
        insert(&mut a, " newer");
        a.tab().buf.protection.require();
        a.new_tab();
        insert(&mut a, "another tab");
        fail_at(Point::Encrypt, 6004, || before_reply(|| {
            a.checkpoint(true);
        }));
        // The latest record must stand on its own, before the UI even
        // knows that the upgrade failed.
        let loaded = a.journal.store.as_ref().unwrap().lock().unwrap().load().session;
        let old = &loaded.tabs[0];
        assert_eq!(old.backup, Some(first.id));
        assert!(old.encrypt_next && !old.stamp.is_some_and(|s| s.encrypted));
        assert_eq!(old.confirm_original, named);
        assert!(loaded.tabs[1].backup.is_some());
        write_ends(&mut a);
        assert!(!a.tabs[0].buf.protected() && a.tabs[1].buf.protected());
        drop(a);
        if named {
            fs::remove_file(&path).unwrap();
        }
        let mut a = start(&d);
        run_posted(&mut a, |a| !a.tab().buf.restoring());
        assert_eq!(bytes(&a), b"another tab");
        assert!(a.tabs[0].buf.dormant_draft());
        insert(&mut a, " changed");
        durable(&mut a);
        let carried = &a.journal.last.as_ref().unwrap().tabs[0];
        assert!(carried.encrypt_next && carried.backup == Some(first.id));
        assert!(!carried.stamp.is_some_and(|s| s.encrypted));
        a.activate(a.tabs[0].id);
        run_posted(&mut a, |a| !a.tab().buf.restoring() && !a.tab().buf.checking_original());
        assert_eq!(bytes(&a), b"old");
        assert_eq!(a.tab().buf.confirm_original, named);
        assert!(a.tab().buf.backup_stamp().unwrap().encrypted && !a.tab().buf.protected());
        insert(&mut a, " after restart");
        fail_at(Point::Encrypt, 6004, || before_reply(|| {
            a.checkpoint(true);
        }));
        write_ends(&mut a);
        assert!(!a.tab().buf.protected());
        assert_eq!(read_generation(&a, first.id, false), b"old");
        assert!(a.journal.last.as_ref().unwrap().tabs[0].encrypt_next);
        watch::unwatch(a.id());
    }
}

#[test]
fn signing_out_rechecks_a_current_draft_even_without_a_quit_round() {
    let _one = posted_alone();
    for remove in [true, false] {
        let d = Area::new();
        let mut a = start(&d);
        insert(&mut a, "only copy");
        durable(&mut a);
        let original = a.tab().buf.receipt.unwrap().saved.id;
        let file = fs::read_dir(draft_dir(&d)).unwrap().next().unwrap().unwrap().path();
        if remove {
            fs::remove_file(file).unwrap();
        } else {
            fs::write(file, b"corrupt").unwrap();
        }
        assert!(a.round.is_none() && a.tab().buf.protected());
        a.session_ending();
        assert!(a.journal.writing);
        finish(&mut a);
        assert!(a.tab().buf.protected() && !a.quit && !a.may_quit() && a.modals.is_empty());
        let rebuilt = a.tab().buf.receipt.unwrap().saved;
        assert_ne!(rebuilt.id, original);
        assert_eq!(read_generation(&a, rebuilt.id, rebuilt.encrypted), b"only copy");
    }
}

#[test]
fn cleanup_failure_after_publication_retries_without_disowning_the_new_draft() {
    use files::interruption::{before_reply, fail_at, Point};
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    insert(&mut a, "old");
    a.recent_files.add(Path::new(&d.entry(0).path.unwrap()));
    durable(&mut a);
    a.clear_recent();
    insert(&mut a, " new");
    fail_at(Point::CleanRecent, 5, || before_reply(|| {
        a.checkpoint(true);
    }));
    write_ends(&mut a);
    assert!(a.journal.failed && a.journal.purge_recent && a.tab().buf.protected());
    assert!(a.kept.as_ref().unwrap().contains("清理"));
    let saved = a.tab().buf.receipt.unwrap().saved;
    assert_eq!(read_generation(&a, saved.id, saved.encrypted), b"old new");
    durable(&mut a);
    assert_eq!(a.tab().buf.receipt.unwrap().saved.id, saved.id);
    assert!(!a.journal.purge_recent && a.tab().buf.protected());
    let all = a.journal.store.as_ref().unwrap().lock().unwrap().generations().unwrap();
    assert!(all.iter().all(|s| s.recent.is_empty()));
}

#[test]
fn a_mark_set_while_waiting_survives_replacement_by_the_earlier_draft() {
    let _one = posted_alone();
    let d = Area::new();
    let mut e = d.entry(0);
    let path = PathBuf::from(e.path.as_ref().unwrap());
    e.backup = Some([8; 16]);
    let mut a = app();
    a.journal.early.push(path.clone());
    a.tab_mut().buf.path = Some(path.clone());
    let mark = Mark { pinned: true, color: 2 };
    a.tab_mut().mark = mark;
    a.merge_tabs(&Session { tabs: vec![d.entry(1), e], ..Session::default() });
    assert_eq!(a.tabs.len(), 2);
    assert_eq!(a.active, 0);
    assert_eq!(a.tab().mark, mark);
    assert!(a.tab().buf.dormant_draft());
    assert_eq!(a.tab().buf.path.as_ref(), Some(&path));
}

#[test]
fn deleting_or_corrupting_a_published_draft_requires_a_new_copy_before_exit() {
    let _one = posted_alone();
    for remove in [true, false] {
        let d = Area::new();
        let mut a = start(&d);
        insert(&mut a, "only copy");
        durable(&mut a);
        let original = a.tab().buf.receipt.unwrap().saved.id;
        let file = fs::read_dir(draft_dir(&d)).unwrap().next().unwrap().unwrap().path();
        if remove {
            fs::remove_file(&file).unwrap();
        } else {
            let mut damaged = fs::read(&file).unwrap();
            *damaged.last_mut().unwrap() ^= 1;
            fs::write(&file, damaged).unwrap();
        }
        a.quit_asked();
        assert!(a.journal.writing && !a.may_quit());
        finish(&mut a);
        assert!(a.may_quit());
        assert_ne!(a.tab().buf.receipt.unwrap().saved.id, original);
        drop(a);
        let mut a = start(&d);
        run_posted(&mut a, |a| !a.tab().buf.restoring());
        assert_eq!(bytes(&a), b"only copy");
        assert!(a.tab().buf.doc.dirty());
    }
}

#[test]
fn an_old_receipt_does_not_protect_a_newly_encrypted_revision() {
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    insert(&mut a, "draft");
    durable(&mut a);
    let mut receipt = a.tab().buf.receipt.unwrap();
    receipt.saved.encrypted = false;
    let b = &mut a.tab_mut().buf;
    b.receipt = Some(receipt);
    assert!(b.protected());
    b.stamp = Some(Stamp { id: (3, 4), identity: None, encrypted: true, modified: 5, len: 0 });
    assert!(!b.protected());
}

#[test]
fn cancelled_logoff_does_not_authorize_exit_after_a_successful_backup() {
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    insert(&mut a, "content");
    a.session_ending();
    finish(&mut a);
    assert!(!a.quit && !a.may_quit() && a.round.is_none());
    assert!(a.tab().buf.protected());
}

#[test]
fn an_unavailable_comparison_worker_still_registers_the_restored_original() {
    let _one = posted_alone();
    let d = Area::new();
    let path = PathBuf::from(d.entry(0).path.unwrap());
    let mut a = start(&d);
    a.tab_mut().buf.path = Some(path.clone());
    a.tab_mut().buf.stamp = Some(Stamp::of_path(&path).unwrap());
    insert(&mut a, "restored");
    durable(&mut a);
    drop(a);
    let mut a = start(&d);
    assert!(a.tab().buf.restoring());
    crate::resources::starved(|| run_posted(&mut a, |a| !a.tab().buf.restoring()));
    let b = &a.tab().buf;
    assert_eq!(bytes(&a), b"restored");
    assert!(b.confirm_original && !b.checking_original() && b.message.contains("無法核對"));
    assert!(watch::registered(a.id(), b.token, &path));
    watch::unwatch(a.id());
}

#[test]
fn a_known_conflict_survives_closing_and_reopening_an_unsaved_tab() {
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    let path = PathBuf::from(d.entry(3).path.unwrap());
    let t = a.tab_mut();
    t.buf.stamp = Some(Stamp::of_path(&path).unwrap());
    t.buf.path = Some(path.clone());
    t.buf.digest = Some([1; 32]);
    t.buf.confirm_original = true;
    insert(&mut a, "kept");
    let id = a.id();
    a.close_tab(id);
    let question = a.next_question(None).ok().unwrap();
    assert!(a.present(id, &question.ask));
    a.answer(|a| a.discard_then(id, After::Close));
    a.reopen();
    assert_eq!(bytes(&a), b"kept");
    assert_eq!(a.tab().buf.digest, Some([1; 32]));
    assert!(a.tab().buf.confirm_original);
    a.save(a.id(), None, false);
    run_posted(&mut a, |a| !a.tab().buf.writing());
    assert!(matches!(a.modals.front().map(|m| &m.ask), Some(Ask::SaveChanged(p)) if p.path == path));
    watch::unwatch(a.id());
}

#[test]
fn successful_quit_restores_untitled_drafts_only_when_selected() {
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    insert(&mut a, "甲🙂");
    a.set_color(3);
    a.new_tab();
    insert(&mut a, "乙\r\n丙");
    let expected = bytes(&a);
    a.quit_asked();
    assert!(!a.quit && a.journal.writing && a.modals.is_empty());
    finish(&mut a);
    assert!(a.quit && a.modals.is_empty() && a.may_quit());
    drop(a);
    let mut a = start(&d);
    run_posted(&mut a, |a| !a.tab().buf.restoring());
    assert_eq!((a.tabs.len(), a.active), (2, 1));
    assert_eq!(bytes(&a), expected);
    assert!(a.tab().buf.doc.dirty() && a.tab().buf.protected());
    assert!(a.tabs[0].buf.dormant_draft() && !a.tabs[0].buf.can_save());
    assert_eq!(a.tabs[0].mark.color, 3);
    assert!(a.tabs[0].buf.doc.dirty() && a.tabs[0].buf.source.is_empty());
    let first = a.tabs[0].id;
    a.close_tab(first);
    assert!(a.tab().buf.restoring() && a.modals.is_empty());
    run_posted(&mut a, |a| !a.tab().buf.restoring());
    assert_eq!(a.id(), first);
    assert_eq!(bytes(&a), "甲🙂".as_bytes());
    assert!(matches!(a.modals.front().map(|m| &m.ask), Some(Ask::Dirty(After::Close))));
}

#[test]
fn a_launch_file_opened_during_the_wait_gives_way_to_its_draft() {
    let _one = posted_alone();
    let d = Area::new();
    let path = d.0.join("kept.txt");
    fs::write(&path, b"on disk").unwrap();
    let ready = |a: &App| a.tab().buf.wanted().is_none() && a.tab().buf.path.is_some() && a.tab().buf.state == State::Ready;
    let mut a = start(&d);
    a.open_file(path.clone());
    run_posted(&mut a, ready);
    insert(&mut a, "draft ");
    a.quit_asked();
    finish(&mut a);
    assert!(a.quit);
    drop(a);

    let held = files::store::Store::at(d.0.clone()).unwrap();
    let mut a = app();
    a.journal.initial.push(path.clone());
    a.begin_session(Some(d.0.clone()));
    run_posted(&mut a, ready);
    assert!(a.journal.loading.is_some() && !a.tab().buf.doc.dirty());
    a.tab_mut().buf.read_only = true;
    drop(held);
    run_posted(&mut a, |a| a.journal.loading.is_none() && !a.tab().buf.restoring());
    assert_eq!(a.tabs.len(), 1);
    assert_eq!(a.tab().buf.path.as_ref(), Some(&path));
    assert_eq!(bytes(&a), b"draft on disk");
    assert!(a.tab().buf.read_only);
    assert!(a.tab().buf.doc.dirty());
    assert_eq!(fs::read(&path).unwrap(), b"on disk");
    watch::unwatch(a.id());
}

#[test]
fn typing_during_a_write_can_never_authorize_quit_on_the_old_revision() {
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    insert(&mut a, "first");
    a.quit_asked();
    assert!(a.journal.writing);
    a.carry_on();
    insert(&mut a, " second");
    finish(&mut a);
    assert!(!a.tab().buf.protected() && !a.may_quit());
    a.quit_asked();
    finish(&mut a);
    assert!(a.may_quit());
    drop(a);
    let mut a = start(&d);
    run_posted(&mut a, |a| !a.tab().buf.restoring());
    assert_eq!(bytes(&a), b"first second");
    assert!(a.tab().buf.doc.dirty());
}

#[test]
fn restoring_during_save_as_detaches_the_older_draft_and_keeps_both_revisions() {
    let _one = posted_alone();
    let d = Area::new();
    let path = PathBuf::from(d.entry(2).path.unwrap());
    let mut a = start(&d);
    a.open_file(path.clone());
    run_posted(&mut a, |a| a.tab().buf.state == State::Ready && a.tab().buf.path.is_some());
    insert(&mut a, "older draft");
    let previous = bytes(&a);
    durable(&mut a);
    assert!(a.tab().buf.protected());
    watch::unwatch(a.id());
    drop(a);

    let mut store = Store::at(d.0.clone()).unwrap();
    let loaded = store.load();
    fs::remove_file(&path).unwrap();
    let mut a = app();
    insert(&mut a, "newer");
    let newer = bytes(&a);
    a.save(a.id(), Some(path.clone()), false);
    assert_eq!(a.tab().buf.saving_to(), Some(&path));
    // The writer's reply cannot be delivered until we pump the queue.
    a.got_session(Ok((store, loaded)));
    assert_eq!(a.tabs.len(), 2);
    assert!(a.tabs[1].buf.dormant_draft() && a.tabs[1].buf.path.is_none());
    assert!(a.tabs[1].buf.stamp.is_none_or(|s| s.encrypted && s.identity.is_none() && s.id == (0, 0)));
    run_posted(&mut a, |a| !a.tab().buf.writing());
    assert_eq!(a.tab().buf.path.as_ref(), Some(&path));
    assert_eq!(fs::read(&path).unwrap(), newer);
    durable(&mut a);
    assert_eq!(a.journal.last.as_ref().unwrap().tabs.iter().filter(|t| t.path.is_some()).count(), 1);
    let draft = &a.journal.last.as_ref().unwrap().tabs[1];
    assert!(draft.stamp.is_none_or(|s| s.encrypted && s.identity.is_none() && s.id == (0, 0)));
    let saved = a.id();
    a.activate(a.tabs[1].id);
    run_posted(&mut a, |a| !a.tab().buf.restoring());
    assert_eq!(bytes(&a), previous);
    assert!(a.tab().buf.doc.dirty() && a.tab().buf.path.is_none());
    assert_eq!(fs::read(&path).unwrap(), newer);
    watch::unwatch(saved);
}

#[test]
fn modified_removed_and_unchanged_originals_never_receive_an_automatic_write() {
    let _one = posted_alone();
    for condition in ["changed", "removed", "same"] {
        let d = Area::new();
        let entry = d.entry(3);
        let path = PathBuf::from(entry.path.as_ref().unwrap());
        d.seed(&Session { tabs: vec![entry], ..Default::default() });
        let mut a = start(&d);
        run_posted(&mut a, |a| a.tab().buf.state == State::Ready);
        insert(&mut a, "inserted");
        let edited = bytes(&a);
        durable(&mut a);
        watch::unwatch(a.id());
        drop(a);
        match condition {
            "changed" => fs::write(&path, b"someone else").unwrap(),
            "removed" => fs::remove_file(&path).unwrap(),
            _ => {}
        }
        let now = fs::read(&path).ok();
        let mut a = start(&d);
        run_posted(&mut a, |a| !a.tab().buf.restoring() && !a.tab().buf.checking_original());
        assert!(watch::registered(a.id(), a.tab().buf.token, &path));
        assert_eq!(a.tab().buf.path.as_ref(), Some(&path));
        assert_eq!(bytes(&a), edited);
        assert!(a.tab().buf.doc.dirty() && a.tab().buf.protected());
        assert_eq!(a.tab().buf.confirm_original, condition != "same");
        if condition != "same" {
            a.save(a.id(), None, false);
            run_posted(&mut a, |a| !a.tab().buf.writing());
            assert!(matches!(a.modals.front().map(|m| &m.ask), Some(Ask::SaveChanged(p)) if p.path == path));
            assert!(!a.tab().buf.writing());
        }
        assert_eq!(fs::read(&path).ok(), now);
        watch::unwatch(a.id());
    }
}

#[test]
fn a_draft_compares_the_saved_revision_even_after_more_typing_and_a_same_stamp_change() {
    let _one = posted_alone();
    for condition in ["same", "different bytes", "late change", "no digest"] {
        let d = Area::new();
        let path = d.0.join("saved.txt");
        let mut a = start(&d);
        insert(&mut a, "stored");
        let saved = bytes(&a);
        a.save(a.id(), Some(path.clone()), false);
        assert!(a.tab().buf.writing());
        insert(&mut a, "-draft");
        run_posted(&mut a, |a| !a.tab().buf.writing());
        let edited = bytes(&a);
        assert_ne!(edited, saved);
        assert_eq!(fs::read(&path).unwrap(), saved);
        assert_eq!(a.tab().buf.digest, Some(crate::memory::sha256(&saved).unwrap()));
        if condition == "no digest" {
            a.tab_mut().buf.digest = None;
        }
        durable(&mut a);
        let stamp = a.tab().buf.stamp.unwrap();
        watch::unwatch(a.id());
        drop(a);
        let other = || {
            let time = fs::metadata(&path).unwrap().modified().unwrap();
            fs::write(&path, vec![b'x'; saved.len()]).unwrap();
            fs::OpenOptions::new().write(true).open(&path).unwrap().set_modified(time).unwrap();
            assert_eq!(files::Stamp::of_path(&path).unwrap(), stamp);
        };
        if condition == "different bytes" {
            other();
        }
        let mut a = start(&d);
        run_posted(&mut a, |a| !a.tab().buf.restoring() && !a.tab().buf.checking_original());
        assert!(watch::registered(a.id(), a.tab().buf.token, &path));
        assert_eq!(bytes(&a), edited);
        assert_eq!(a.tab().buf.confirm_original, matches!(condition, "different bytes" | "no digest"));
        if condition == "late change" {
            other();
        }
        let disk = fs::read(&path).unwrap();
        if condition != "same" {
            a.save_all();
            run_posted(&mut a, |a| !a.tab().buf.writing());
            assert!(matches!(a.modals.front().map(|m| &m.ask), Some(Ask::SaveChanged(p)) if p.path == path));
            assert!(!a.tab().buf.writing());
        }
        assert_eq!(fs::read(&path).unwrap(), disk);
        watch::unwatch(a.id());
    }
}

#[test]
fn an_idle_checkpoint_keeps_the_last_readable_revision_of_a_live_draft() {
    let _one = posted_alone();
    for damaged in [true, false] {
        let d = Area::new();
        let mut a = start(&d);
        insert(&mut a, "original");
        durable(&mut a);
        let old = a.tab().buf.receipt.unwrap().saved;
        insert(&mut a, " newer");
        durable(&mut a);
        let current = a.tab().buf.receipt.unwrap().saved;
        assert_ne!(old.id, current.id);
        let file = |id| draft_dir(&d).join(format!("{:032x}.draft", u128::from_be_bytes(id)));
        if damaged {
            let path = file(current.id);
            let mut data = fs::read(&path).unwrap();
            let last = data.len() - 5;
            data[last] ^= 1;
            fs::write(&path, data).unwrap();
        }
        a.new_tab();
        insert(&mut a, "other tab");
        assert!(a.tabs[0].buf.protected());
        // The first tick observes the change. Only a later tick is idle.
        let tick = Instant::now();
        assert!(!a.checkpoint_at(false, false, tick) && !a.journal.writing);
        assert!(!a.checkpoint_at(false, false, tick + Duration::from_millis(499)) && !a.journal.writing);
        assert!(!a.checkpoint_at(false, false, tick + Duration::from_millis(500)));
        assert!(a.journal.writing);
        finish(&mut a);
        assert_eq!(a.journal.last.as_ref().unwrap().tabs[0].backup, Some(current.id));
        assert_eq!(file(old.id).exists(), damaged);
        drop(a);
        let mut a = start(&d);
        run_posted(&mut a, |a| !a.tab().buf.restoring());
        assert_eq!(bytes(&a), b"other tab");
        a.journal.store.as_ref().unwrap().lock().unwrap().clean_backups().unwrap();
        if damaged {
            assert_eq!(read_generation(&a, old.id, false), b"original");
        } else {
            assert_eq!(read_generation(&a, current.id, false), b"original newer");
            assert!(!file(old.id).exists());
        }
    }
}

#[test]
fn a_damaged_draft_is_never_replaced_with_an_empty_document() {
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    insert(&mut a, "must survive");
    durable(&mut a);
    drop(a);
    let path = fs::read_dir(draft_dir(&d)).unwrap().next().unwrap().unwrap().path();
    let intact = fs::read(&path).unwrap();
    fs::write(&path, b"broken").unwrap();
    let mut a = start(&d);
    let first = a.id();
    a.close_tab(first);
    run_posted(&mut a, |a| !a.tab().buf.restoring());
    assert!(!a.tab().buf.can_save() && a.tab().buf.dormant_draft());
    assert!(a.round.is_none() && a.tabs.len() == 1);
    // Keeping it is the default answer to the question now put.
    assert!(matches!(a.modals.pop_front().unwrap().ask, Ask::Unrestorable { disabling: false, .. }));
    assert_eq!(fs::read(&path).unwrap(), b"broken");
    fs::write(&path, intact).unwrap();
    a.resume_file();
    insert(&mut a, "!");
    run_posted(&mut a, |a| !a.tab().buf.restoring());
    a.pump();
    assert_eq!(bytes(&a), b"must survive!");
    assert_eq!(a.tabs.len(), 1);
}

#[test]
fn same_length_conversions_keep_the_previous_draft_but_never_reuse_its_bytes() {
    use crate::conversion::Action;
    use fastedit_core::convert::Target;
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    insert(&mut a, "a中b");
    let convert = |a: &mut App, enc| {
        a.change_format(Action::Rewrite(Target::Encoding { enc, bom: true }));
        run_posted(a, |a| !a.tab().buf.converting());
        assert!(a.modals.is_empty());
        assert_eq!(a.tab().buf.doc.snapshot().enc, enc);
    };
    convert(&mut a, Enc::Utf16Le);
    durable(&mut a);
    let first = a.tab().buf.receipt.unwrap();
    let le = bytes(&a);
    convert(&mut a, Enc::Utf16Be);
    let be = bytes(&a);
    assert_eq!(le.len(), be.len());
    assert_ne!(le, be);
    assert_ne!(a.tab().buf.source.id(), first.source);
    assert!(!a.tab().buf.protected());
    durable(&mut a);
    let second = a.tab().buf.receipt.unwrap();
    assert_ne!(first.saved.id, second.saved.id);
    assert_eq!(second.source, a.tab().buf.source.id());
    let entry = &a.journal.last.as_ref().unwrap().tabs[0];
    assert_eq!(entry.backup, Some(second.saved.id));
    assert_eq!(entry.previous_backup, Some(first.saved.id));
    // A repeated checkpoint does not sever the link or rotate either generation.
    let slots = || files::store::SLOTS.map(|name| {
        fs::read(d.0.join("FastEdit").join(files::store::FOLDER).join(name)).unwrap()
    });
    let before = slots();
    durable(&mut a);
    assert_eq!(slots(), before);
    let store = a.journal.store.as_ref().unwrap();
    store.lock().unwrap().check_backup(first.saved, Enc::Utf16Le, false).unwrap();
    assert_eq!(a.journal.last.as_ref().unwrap().tabs[0].previous_backup, Some(first.saved.id));
    a.push(Cmd::Undo);
    assert_eq!(bytes(&a), le);
    assert!(!a.tab().buf.protected());
    let file = d.0.join("FastEdit").join(files::store::FOLDER).join(files::store::SLOTS[0]);
    let held = fs::OpenOptions::new().read(true).share_mode(0).open(&file).unwrap();
    a.checkpoint(true);
    run_posted(&mut a, |a| !a.journal.writing);
    assert!(a.journal.failed && !a.tab().buf.protected());
    assert_eq!(bytes(&a), le);
    drop(held);
    drop(a);
    let mut a = start(&d);
    run_posted(&mut a, |a| !a.tab().buf.restoring());
    assert_eq!(a.tab().buf.doc.snapshot().enc, Enc::Utf16Be);
    assert_eq!(a.tab().buf.start, 2);
    assert_eq!(bytes(&a), be);
    assert!(a.tab().buf.protected());
}

fn open_before_change(d: &Area) -> (App, PathBuf) {
    let mut a = start(d);
    let path = d.0.join("original.txt");
    fs::write(&path, b"before").unwrap();
    a.open_file(path.clone());
    run_posted(&mut a, |a| a.tab().buf.wanted().is_none() && a.tab().buf.state == State::Ready);
    assert_eq!(bytes(&a), b"before");
    (a, path)
}

#[test]
fn an_undo_before_the_save_reply_survives_a_checkpoint_and_restart() {
    use files::interruption::{before_reply, fail_at, Point};
    let _one = posted_alone();
    for lost in [false, true] {
        let d = Area::new();
        let (mut a, path) = open_before_change(&d);
        durable(&mut a);
        insert(&mut a, "change ");
        let mut publish = || before_reply(|| a.save(a.id(), None, false));
        if lost {
            fail_at(Point::AfterRename, 64, publish);
        } else {
            publish();
        }
        assert_eq!(fs::read(&path).unwrap(), b"change before");
        a.push(Cmd::Undo);
        assert_eq!(bytes(&a), b"before");
        assert!(a.tab().buf.writing() && !a.tab().buf.doc.dirty());
        assert!(a.tab().buf.needs_backup() && a.unsaved());
        // The old revision is still the last acknowledged one in memory,
        // but no longer exists at its original name on disk.
        if lost {
            before_reply(|| a.session_ending());
        } else {
            // Delivery stays paused across both ticks, including the idle boundary.
            let tick = Instant::now();
            assert!(!a.checkpoint_at(false, false, tick) && !a.journal.writing);
            assert!(!a.checkpoint_at(false, false, tick + Duration::from_millis(499)) && !a.journal.writing);
            before_reply(|| { assert!(!a.checkpoint_at(false, false, tick + Duration::from_millis(530))); });
        }
        assert!(a.tab().buf.writing() && a.journal.writing);
        let recorded = a.journal.store.as_ref().unwrap().lock().unwrap().load();
        assert!(recorded.warning.is_empty());
        let entry = &recorded.session.tabs[0];
        assert!(entry.backup.is_some() && entry.confirm_original);
        // Drain the replies without another checkpoint. Reopen only what
        // reached the store while the save acknowledgement was still queued.
        finish(&mut a);
        assert!(!a.tab().buf.writing() && a.tab().buf.doc.dirty());
        assert_eq!(a.journal.last.as_ref(), Some(&recorded.session));
        assert_eq!(a.modals.is_empty(), !lost);
        watch::unwatch(a.id());
        drop(a);
        assert_undo_recovered(&d, &path);
    }
}

#[test]
fn undo_while_saving_as_keeps_the_draft_separate_from_the_new_name() {
    use files::interruption::before_reply;
    let _one = posted_alone();
    for (named, seed, replace) in [
        (false, false, false), (false, false, true), (false, true, false),
        (false, true, true), (true, false, false), (true, false, true),
    ] {
        let d = Area::new();
        let (mut a, original) = if named {
            let (a, path) = open_before_change(&d);
            (a, Some(path))
        } else {
            (start(&d), None)
        };
        if seed {
            insert(&mut a, "a draft");
            a.tab_mut().buf.doc.break_group();
            assert_eq!(bytes(&a), b"a draft");
        }
        let before = bytes(&a);
        insert(&mut a, "change ");
        let published = bytes(&a);
        let to = d.0.join("selected.txt");
        if replace {
            fs::write(&to, b"old target").unwrap();
            a.save(a.id(), Some(to.clone()), false);
            run_posted(&mut a, |a| !a.tab().buf.writing());
            let Ask::Replace(request) = a.modals.pop_front().unwrap().ask else { panic!("expected confirmation") };
            assert_eq!(fs::read(&to).unwrap(), b"old target");
            before_reply(|| a.answer(|a| a.replace_named_file(a.id(), *request)));
        } else {
            before_reply(|| a.save(a.id(), Some(to.clone()), false));
        }
        assert_eq!(fs::read(&to).unwrap(), published);
        a.push(Cmd::Undo);
        assert!(a.tab().buf.writing() && a.tab().buf.needs_backup());
        assert_eq!(a.tab().buf.doc.dirty(), seed);
        assert_eq!(bytes(&a), before);
        before_reply(|| a.session_ending());
        finish(&mut a);
        assert!(a.tab().buf.protected() && a.tab().buf.doc.dirty());
        assert_eq!(a.tab().buf.path.as_ref(), Some(&to));
        watch::unwatch(a.id());
        drop(a);
        let mut a = start(&d);
        run_posted(&mut a, |a| {
            let b = &a.tab().buf;
            !b.restoring() && b.protected() && original.as_ref().is_none_or(|p| watch::registered(a.id(), b.token, p))
        });
        let b = &a.tab().buf;
        assert_eq!(b.path, original);
        assert_eq!(b.confirm_original, named);
        assert!(b.doc.dirty());
        assert_eq!(bytes(&a), before);
        assert_eq!(fs::read(&to).unwrap(), published);
        if let Some(path) = original {
            assert_eq!(fs::read(path).unwrap(), before);
            watch::unwatch(a.id());
        }
    }
}

pub(crate) fn encrypt_fixture(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows::{core::PCWSTR, Win32::Storage::FileSystem::{EncryptFileW, FILE_ATTRIBUTE_ENCRYPTED}};
    // SAFETY: the terminated path belongs to this test's synthetic area.
    let result = unsafe { EncryptFileW(PCWSTR(files::wide(path).as_ptr())) };
    let meta = fs::metadata(path).unwrap();
    let encrypted = meta.file_attributes() & FILE_ATTRIBUTE_ENCRYPTED.0 != 0;
    if meta.is_file() {
        assert_eq!(Stamp::of_path(path).unwrap().encrypted, encrypted);
    }
    if result.is_ok() || cfg!(feature = "efs-ci") || std::env::var_os("GITHUB_ACTIONS").is_some() {
        assert!(encrypted, "expected EFS on the test volume: {result:?}");
    }
    encrypted
}

#[test]
fn missing_original_after_lost_reply_preserves_the_backup_encryption_requirement() {
    use files::interruption::{before_reply, fail_at, Point};
    let _one = posted_alone();
    let d = Area::new();
    let path = d.0.join("original.txt");
    fs::write(&path, b"before").unwrap();
    let encrypted = encrypt_fixture(&path);
    let mut a = start(&d);
    a.open_file(path.clone());
    run_posted(&mut a, |a| a.tab().buf.wanted().is_none() && a.tab().buf.state == State::Ready);
    assert_eq!(a.tab().buf.stamp.unwrap().encrypted, encrypted);
    insert(&mut a, "change ");
    fail_at(Point::AfterRename, 64, || before_reply(|| a.save(a.id(), None, false)));
    let away = d.0.join("away.txt");
    fs::rename(&path, &away).unwrap();
    assert_eq!(Stamp::of_path(&away).unwrap().encrypted, encrypted);
    if !encrypted {
        // On a volume without EFS the recorded requirement must fail closed.
        a.tab_mut().buf.stamp.as_mut().unwrap().encrypted = true;
    }
    a.push(Cmd::Undo);
    assert!(a.tab().buf.writing() && a.tab().buf.needs_backup() && !a.tab().buf.doc.dirty());
    before_reply(|| a.session_ending());
    let mut first = None;
    for (pass, expected) in [b"before".as_slice(), b"next before"].into_iter().enumerate() {
        if pass != 0 {
            assert!(matches!(a.modals.pop_front().unwrap().ask, Ask::Error(msg) if msg.contains("無法確認是否已存檔")));
            (a.tab_mut().view.caret, a.tab_mut().view.anchor) = (0, 0);
            insert(&mut a, "next ");
            assert!(!a.checkpoint(true));
        }
        assert!(a.journal.writing);
        run_posted(&mut a, |a| !a.journal.writing && !a.tab().buf.writing());
        let b = &a.tab().buf;
        assert!(b.doc.dirty() && b.confirm_original);
        assert_eq!(bytes(&a), expected);
        assert_eq!(fs::read(&away).unwrap(), b"change before");
        assert!(!path.try_exists().unwrap());
        assert_eq!(a.journal.failed, !encrypted);
        if encrypted {
            let saved = b.receipt.unwrap().saved;
            assert!(b.protected() && saved.encrypted);
            assert_ne!(first, Some(saved.id));
            let entry = &a.journal.last.as_ref().unwrap().tabs[0];
            assert_eq!((entry.backup, entry.previous_backup), (Some(saved.id), first));
            assert_eq!(read_generation(&a, saved.id, true), expected);
            if let Some(id) = first {
                assert_eq!(read_generation(&a, id, true), b"before");
            }
            first = Some(saved.id);
            let mut count = 0;
            for file in fs::read_dir(draft_dir(&d)).unwrap() {
                let file = file.unwrap();
                assert!(file.file_type().unwrap().is_file());
                assert!(Stamp::of_path(&file.path()).unwrap().encrypted);
                count += 1;
            }
            assert_eq!(count, pass + 1);
        } else {
            assert!(!b.protected() && b.receipt.is_none() && b.backup_warning.is_some());
            assert!(!draft_dir(&d).try_exists().unwrap() || fs::read_dir(draft_dir(&d)).unwrap().next().is_none());
        }
    }
    watch::unwatch(a.id());
    drop(a);
    fs::rename(&away, &path).unwrap();
    if encrypted {
        assert_conflict_after_recovery(&d, &path, b"next before");
    }
}

fn read_generation(a: &App, id: [u8; 16], encrypted: bool) -> Vec<u8> {
    let draft = a.journal.store.as_ref().unwrap().lock().unwrap()
        .read_backup(id, Enc::Utf8, encrypted, &Default::default(), Arc::new(|| {})).unwrap();
    assert_eq!(draft.saved.id, id);
    draft.snap.read(0, draft.snap.len(), Access::Block).unwrap()
}

#[test]
fn an_approved_replacement_protects_both_drafts_without_transferring_identity() {
    use files::interruption::{before_reply, fail_at, Point};
    let _one = posted_alone();
    for (named, lost) in [(false, false), (false, true), (true, false), (true, true)] {
        let d = Area::new();
        let (mut a, old) = if named {
            let (a, path) = open_before_change(&d);
            (a, Some(path))
        } else {
            (start(&d), None)
        };
        let identity = a.tab().buf.stamp.and_then(|s| s.identity);
        let was_encrypted = a.tab().buf.stamp.is_some_and(|s| s.encrypted);
        let to = d.0.join("selected.txt");
        fs::write(&to, b"old target").unwrap();
        let encrypted = encrypt_fixture(&to);
        insert(&mut a, "draft ");
        a.tab_mut().buf.doc.break_group();
        let before = bytes(&a);
        // Undo will reach an already backed-up revision in these cases.
        // A receipt for plaintext cannot satisfy a new EFS requirement.
        let earlier = named.then(|| {
            durable(&mut a);
            a.tab().buf.receipt.unwrap().saved
        });
        insert(&mut a, "+");
        let published = bytes(&a);
        a.save(a.id(), Some(to.clone()), false);
        run_posted(&mut a, |a| !a.tab().buf.writing());
        let Ask::Replace(request) = a.modals.pop_front().unwrap().ask else { panic!("expected confirmation") };
        assert_eq!(fs::read(&to).unwrap(), b"old target");
        let write = || before_reply(|| a.answer(|a| a.replace_named_file(a.id(), *request)));
        if lost {
            fail_at(Point::AfterRename, 64, write);
        } else {
            write();
        }
        assert_eq!(fs::read(&to).unwrap(), published);
        assert_eq!(Stamp::of_path(&to).unwrap().encrypted, encrypted);
        a.push(Cmd::Undo);
        assert!(a.tab().buf.writing() && a.tab().buf.doc.dirty());
        assert_eq!(bytes(&a), before);
        if let Some(previous) = earlier {
            assert_eq!(a.tab().buf.protected(), !encrypted || previous.encrypted);
        }
        before_reply(|| a.session_ending());
        let recorded = a.journal.store.as_ref().unwrap().lock().unwrap().load();
        assert!(recorded.warning.is_empty());
        let entry = &recorded.session.tabs[0];
        assert_eq!(entry.path.as_deref().map(Path::new), old.as_deref());
        assert_eq!(entry.stamp.and_then(|s| s.identity), identity);
        assert_eq!(entry.stamp.is_some_and(|s| s.encrypted), encrypted);
        assert_eq!(entry.confirm_original, named && encrypted && !was_encrypted);
        let first = entry.backup.unwrap();
        if let Some(previous) = earlier.filter(|s| encrypted && !s.encrypted) {
            assert_ne!(first, previous.id);
            assert_eq!(entry.previous_backup, Some(previous.id));
        }
        finish(&mut a);
        assert!(a.tab().buf.protected());
        let name = if lost { old.as_ref() } else { Some(&to) };
        assert_eq!(a.tab().buf.path.as_ref(), name);
        if lost {
            assert!(matches!(a.modals.pop_front().unwrap().ask, Ask::Error(msg) if msg.contains("無法確認是否已存檔")));
            assert_eq!(a.tab().buf.stamp.and_then(|s| s.identity), identity);
        } else {
            assert!(a.modals.is_empty());
            assert_eq!(a.tab().buf.stamp, Some(Stamp::of_path(&to).unwrap()));
        }
        insert(&mut a, "more ");
        let after = bytes(&a);
        assert_ne!(after, before);
        durable(&mut a);
        let second = a.tab().buf.receipt.unwrap().saved;
        assert_eq!(a.journal.last.as_ref().unwrap().tabs[0].previous_backup, Some(first));
        assert_ne!(first, second.id);
        assert_eq!(read_generation(&a, first, encrypted), before);
        assert_eq!(read_generation(&a, second.id, encrypted), after);
        watch::unwatch(a.id());
        drop(a);
        let mut a = start(&d);
        run_posted(&mut a, |a| {
            let b = &a.tab().buf;
            !b.restoring() && b.protected() && name.is_none_or(|p| watch::registered(a.id(), b.token, p))
        });
        assert_eq!(a.tab().buf.path.as_ref(), name);
        assert_eq!(a.tab().buf.stamp.is_some_and(|s| s.encrypted), encrypted);
        assert!(a.tab().buf.doc.dirty());
        assert_eq!(a.tab().buf.confirm_original, lost && named);
        assert_eq!(bytes(&a), after);
        assert_eq!(fs::read(&to).unwrap(), published);
        if let Some(path) = old {
            assert_eq!(fs::read(path).unwrap(), b"before");
        }
        watch::unwatch(a.id());
    }
}

#[test]
fn a_failed_sync_does_not_let_a_retry_overtake_a_plain_checkpoint() {
    use files::interruption::{before_reply, fail_at, Point};
    let _one = posted_alone();
    let d = Area::new();
    let to = d.0.join("selected.txt");
    fs::write(&to, b"old target").unwrap();
    let encrypted = encrypt_fixture(&to);
    let folder = d.0.join("protected");
    fs::create_dir(&folder).unwrap();
    let inherited = encrypt_fixture(&folder);
    let retry = folder.join("new.txt");
    let mut a = start(&d);
    insert(&mut a, "draft");
    durable(&mut a);
    let saved = a.tab().buf.receipt.unwrap().saved;
    let first = a.tab().buf.protection.clone();
    let committing = first.checkpoint().unwrap().unwrap();
    a.save(a.id(), Some(to.clone()), false);
    run_posted(&mut a, |a| !a.tab().buf.writing());
    let Ask::Replace(request) = a.modals.pop_front().unwrap().ask else { panic!("expected confirmation") };
    fail_at(Point::Sync, 112, || before_reply(|| a.answer(|a| a.replace_named_file(a.id(), *request))));
    run_posted(&mut a, |a| !a.tab().buf.writing());
    assert!(matches!(a.modals.pop_front().unwrap().ask, Ask::Error(_)));
    assert_eq!(fs::read(&to).unwrap(), b"old target");
    assert!(a.tab().buf.doc.dirty() && a.tab().buf.path.is_none());
    assert_eq!(first.required(), encrypted);
    let next = a.tab().buf.protection.clone();
    assert!(!next.required());
    a.save(a.id(), Some(retry.clone()), false);
    if inherited {
        run_posted(&mut a, |a| next.required() || !a.tab().buf.writing());
        assert!(next.required() && a.tab().buf.writing());
        assert!(!retry.try_exists().unwrap());
    }
    drop(committing);
    run_posted(&mut a, |a| !a.tab().buf.writing());
    assert!(a.modals.is_empty());
    assert_eq!(fs::read(&to).unwrap(), b"old target");
    assert_eq!(fs::read(&retry).unwrap(), b"draft");
    assert_eq!(Stamp::of_path(&retry).unwrap().encrypted, inherited);
    assert_eq!(read_generation(&a, saved.id, saved.encrypted), b"draft");
    watch::unwatch(a.id());
}

#[test]
fn a_failed_session_commit_does_not_accept_an_efs_upgrade_or_another_tabs_receipt() {
    use files::interruption::{before_reply, fail_at, Point};
    let _one = posted_alone();
    let d = Area::new();
    let folder = d.0.join("protected");
    fs::create_dir(&folder).unwrap();
    let encrypted = encrypt_fixture(&folder);
    let target = folder.join("new.txt");
    let mut a = start(&d);
    insert(&mut a, "first");
    let first = a.id();
    a.new_tab();
    insert(&mut a, "second");
    durable(&mut a);
    let old = a.journal.last.clone().unwrap();
    insert(&mut a, " newer");
    a.activate(first);
    let store = a.journal.store.as_ref().unwrap().clone();
    let root = d.0.join("FastEdit").join(files::store::FOLDER);
    let held = fs::OpenOptions::new().read(true).share_mode(0).open(root.join(files::store::SLOTS[0])).unwrap();
    let locked = store.lock().unwrap();
    assert!(!a.checkpoint(true) && a.journal.writing);
    fail_at(Point::AfterRename, 64, || before_reply(|| a.save(first, Some(target.clone()), false)));
    drop(locked);
    run_posted(&mut a, |a| !a.journal.writing && !a.tab().buf.writing());
    assert!(a.journal.failed);
    assert_eq!(a.journal.last.as_ref(), Some(&old));
    for (t, e) in a.tabs.iter().zip(&old.tabs) {
        assert_eq!(t.buf.receipt.map(|r| r.saved.id), e.backup);
    }
    assert!(!a.tabs[1].buf.protected());
    drop(held);
    assert_eq!(store.lock().unwrap().load().session, old);
    assert_eq!(fs::read(&target).unwrap(), b"first");
    assert!(matches!(a.modals.pop_front().unwrap().ask, Ask::Error(_)));
    durable(&mut a);
    let latest = store.lock().unwrap().load().session;
    assert_eq!(latest.tabs.len(), 2);
    assert_eq!(latest.active, 0);
    assert_eq!(read_generation(&a, latest.tabs[0].backup.unwrap(), encrypted), b"first");
    assert_eq!(read_generation(&a, latest.tabs[1].backup.unwrap(), false), b"second newer");
    assert!(a.tabs.iter().all(|t| t.buf.protected()));
}

#[test]
fn a_queued_checkpoint_rechecks_efs_after_a_new_name_is_published() {
    use files::interruption::{before_reply, fail_at, Point};
    let _one = posted_alone();
    for (prior, lost) in [(false, false), (true, false), (false, true), (true, true)] {
        let d = Area::new();
        let folder = d.0.join("protected");
        fs::create_dir(&folder).unwrap();
        let encrypted = encrypt_fixture(&folder);
        let target = folder.join("new.txt");
        let mut a = start(&d);
        insert(&mut a, "queued");
        if prior {
            durable(&mut a);
        }
        let old = a.tab().buf.receipt.map(|r| r.saved);
        if prior && (cfg!(feature = "efs-ci") || std::env::var_os("GITHUB_ACTIONS").is_some()) {
            assert!(!old.unwrap().encrypted);
        }
        let store = a.journal.store.as_ref().unwrap().clone();
        let locked = store.lock().unwrap();
        // Force a session change even when a plain receipt is reusable.
        a.tab_mut().view.x = 10.0;
        assert!(!a.checkpoint(true) && a.journal.writing);
        a.tab_mut().buf.doc.break_group();
        insert(&mut a, " newer");
        let mut save = || before_reply(|| a.save(a.id(), Some(target.clone()), false));
        if lost {
            fail_at(Point::AfterRename, 64, save);
        } else {
            save();
        }
        assert_eq!(fs::read(&target).unwrap(), b"queued newer");
        assert_eq!(Stamp::of_path(&target).unwrap().encrypted, encrypted);
        assert!(a.tab().buf.writing());
        drop(locked);
        finish(&mut a);
        let loaded = store.lock().unwrap().load();
        assert!(loaded.warning.is_empty());
        let e = &loaded.session.tabs[0];
        assert!(e.path.is_none() && e.stamp.and_then(|s| s.identity).is_none());
        assert_eq!(e.stamp.is_some_and(|s| s.encrypted), encrypted);
        assert_eq!(read_generation(&a, e.backup.unwrap(), encrypted), b"queued");
        if let Some(old) = old.filter(|old| encrypted && !old.encrypted) {
            assert_ne!(e.backup, Some(old.id));
            assert_eq!(e.previous_backup, Some(old.id));
            assert_eq!(read_generation(&a, old.id, false), b"queued");
        }
        assert_eq!(bytes(&a), b"queued newer");
        assert_eq!(a.modals.is_empty(), !lost);
        watch::unwatch(a.id());
        drop(store);
        drop(a);
        let mut a = start(&d);
        run_posted(&mut a, |a| !a.tab().buf.restoring() && a.tab().buf.protected());
        assert!(a.tab().buf.path.is_none() && a.tab().buf.doc.dirty());
        assert_eq!(a.tab().buf.stamp.is_some_and(|s| s.encrypted), encrypted);
        assert_eq!(bytes(&a), b"queued");
        assert_eq!(fs::read(&target).unwrap(), b"queued newer");
    }
}

#[test]
fn a_new_file_inherits_efs_before_the_reply_or_rejects_an_impossible_upgrade() {
    use files::interruption::{before_reply, fail_at, Point};
    let _one = posted_alone();
    for lost in [false, true] {
        let d = Area::new();
        let folder = d.0.join("protected");
        fs::create_dir(&folder).unwrap();
        let encrypted = encrypt_fixture(&folder);
        let to = folder.join("new.txt");
        let mut a = start(&d);
        insert(&mut a, "draft");
        a.tab_mut().buf.doc.break_group();
        insert(&mut a, " published");
        let mut write = || before_reply(|| a.save(a.id(), Some(to.clone()), false));
        if lost {
            fail_at(Point::AfterRename, 64, write);
        } else {
            write();
        }
        assert_eq!(fs::read(&to).unwrap(), b"draft published");
        assert_eq!(Stamp::of_path(&to).unwrap().encrypted, encrypted);
        a.push(Cmd::Undo);
        before_reply(|| a.session_ending());
        assert!(a.tab().buf.writing() && a.journal.writing);
        let recorded = a.journal.store.as_ref().unwrap().lock().unwrap().load();
        assert!(recorded.warning.is_empty());
        let entry = &recorded.session.tabs[0];
        assert!(entry.path.is_none() && entry.stamp.and_then(|s| s.identity).is_none());
        assert_eq!(entry.stamp.is_some_and(|s| s.encrypted), encrypted);
        assert_eq!(read_generation(&a, entry.backup.unwrap(), encrypted), b"draft");
        // Drain callbacks to release the store. No later checkpoint
        // may supply the bytes or the EFS decision used by the restart.
        finish(&mut a);
        assert_eq!(a.journal.last.as_ref(), Some(&recorded.session));
        assert_eq!(a.tab().buf.path.as_ref(), (!lost).then_some(&to));
        assert_eq!(a.tab().buf.stamp.is_some_and(|s| s.encrypted), encrypted);
        assert_eq!(a.modals.is_empty(), !lost);
        watch::unwatch(a.id());
        drop(a);
        let mut a = start(&d);
        run_posted(&mut a, |a| !a.tab().buf.restoring() && a.tab().buf.protected());
        assert!(a.tab().buf.path.is_none() && a.tab().buf.doc.dirty());
        assert_eq!(a.tab().buf.stamp.is_some_and(|s| s.encrypted), encrypted);
        assert_eq!(bytes(&a), b"draft");
        insert(&mut a, " again");
        durable(&mut a);
        let saved = a.tab().buf.receipt.unwrap().saved;
        assert_eq!(read_generation(&a, saved.id, encrypted), b"draft again");
        if !encrypted {
            // The plain round trip also ran. A later requirement must
            // leave that revision intact and the new edit unprotected.
            let old = backups_of(&a);
            let files: HashSet<_> = fs::read_dir(draft_dir(&d)).unwrap().map(|file| file.unwrap().path()).collect();
            a.tab().buf.protection.require();
            insert(&mut a, " protected");
            assert!(!a.checkpoint(true));
            write_ends(&mut a);
            assert!(a.journal.failed && !a.tab().buf.protected());
            assert_eq!(backups_of(&a), old);
            assert!(fs::read_dir(draft_dir(&d)).unwrap().all(|file| files.contains(&file.unwrap().path())));
            assert_eq!(read_generation(&a, saved.id, false), b"draft again");
            assert_eq!(bytes(&a), b"draft again protected");
        }
        assert_eq!(fs::read(&to).unwrap(), b"draft published");
    }
}

#[test]
fn a_pending_save_never_overrides_temporary_or_disabled_backup_rules() {
    use files::interruption::before_reply;
    let _one = posted_alone();
    for temporary in [false, true] {
        let d = Area::new();
        let (mut a, path) = open_before_change(&d);
        a.tab_mut().buf.temporary = temporary;
        if !temporary {
            a.set_backup(false);
            finish(&mut a);
        }
        insert(&mut a, "change ");
        before_reply(|| a.save(a.id(), None, false));
        a.push(Cmd::Undo);
        assert!(a.tab().buf.needs_backup() && !a.tab().buf.doc.dirty());
        a.checkpoint(true);
        run_posted(&mut a, |a| !a.journal.writing && !a.tab().buf.writing());
        assert!(!a.journal.failed);
        assert!(a.journal.last.as_ref().unwrap().tabs.iter().all(|e| e.backup.is_none()));
        assert!(a.tab().buf.receipt.is_none() && a.tab().buf.doc.dirty());
        assert_eq!(bytes(&a), b"before");
        assert_eq!(fs::read(&path).unwrap(), b"change before");
        assert!(!draft_dir(&d).try_exists().unwrap() || fs::read_dir(draft_dir(&d)).unwrap().next().is_none());
        watch::unwatch(a.id());
    }
}

#[test]
fn a_lost_save_reply_preserves_the_undone_document_across_exit_and_restore() {
    use files::interruption::{fail_at, Point};
    let _one = posted_alone();
    let d = Area::new();
    let (mut a, path) = open_before_change(&d);
    insert(&mut a, "change ");
    fail_at(Point::AfterRename, 64, || {
        a.save(a.id(), None, false);
        assert!(a.tab().buf.writing());
        a.push(Cmd::Undo);
        assert_eq!(bytes(&a), b"before");
        run_posted(&mut a, |a| !a.tab().buf.writing());
    });
    assert!(matches!(a.modals.pop_front().unwrap().ask, Ask::Error(msg) if msg.contains("無法確認是否已存檔")));
    assert_eq!(fs::read(&path).unwrap(), b"change before");
    assert!(a.tab().buf.doc.dirty() && a.tab().buf.confirm_original);
    a.quit_asked();
    assert!(!a.may_quit() && a.journal.writing);
    finish(&mut a);
    assert!(a.tab().buf.protected() && a.may_quit());
    watch::unwatch(a.id());
    drop(a);
    assert_undo_recovered(&d, &path);
}

fn assert_undo_recovered(d: &Area, path: &Path) {
    assert_conflict_after_recovery(d, path, b"before");
}

fn assert_conflict_after_recovery(d: &Area, path: &Path, expected: &[u8]) {
    let mut a = start(d);
    // Only the completion callback of the original-file check registers
    // this recovered revision. An interim confirmation flag is not enough.
    run_posted(&mut a, |a| {
        let b = &a.tab().buf;
        !b.restoring() && b.protected() && watch::registered(a.id(), b.token, path)
    });
    assert!(!a.tab().buf.message.contains("正在核對"));
    assert_eq!(bytes(&a), expected);
    assert!(a.tab().buf.doc.dirty() && a.tab().buf.protected() && a.tab().buf.confirm_original);
    a.save(a.id(), None, false);
    run_posted(&mut a, |a| !a.tab().buf.writing());
    assert!(matches!(a.modals.front().map(|m| &m.ask), Some(Ask::SaveChanged(p)) if p.path == path));
    assert_eq!(fs::read(path).unwrap(), b"change before");
    watch::unwatch(a.id());
}

#[test]
fn a_checkpoint_with_one_lost_reply_protects_its_other_tabs_and_collects_retired_files() {
    use files::interruption::{fail_at, Point};
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    insert(&mut a, "first");
    let first = a.id();
    a.new_tab();
    insert(&mut a, "second");
    let second = a.id();
    durable(&mut a);
    let before = a.tabs[0].buf.receipt.unwrap().saved.id;
    let count = || fs::read_dir(draft_dir(&d)).unwrap().count();
    assert_eq!(count(), 2);
    insert(&mut a, " two");
    durable(&mut a);
    assert_eq!(count(), 3);
    a.activate(first);
    insert(&mut a, " pending");
    a.activate(second);
    insert(&mut a, " three");
    fail_at(Point::AfterRename, 64, || {
        a.checkpoint(true);
        assert!(a.journal.writing);
        run_posted(&mut a, |a| !a.journal.writing);
    });
    assert!(a.journal.failed && !a.tabs[0].buf.protected() && a.tabs[0].buf.backup_warning.is_some());
    assert!(a.tabs[1].buf.protected());
    let entries = &a.journal.last.as_ref().unwrap().tabs;
    assert_eq!(entries[0].backup, Some(before));
    assert_eq!(entries[1].backup, Some(a.tabs[1].buf.receipt.unwrap().saved.id));
    // Old first, unconfirmed first, and only the last two second-tab drafts.
    assert_eq!(count(), 4);
    a.activate(first);
    assert_eq!(bytes(&a), b"first pending");
    durable(&mut a);
    assert!(a.tabs.iter().all(|t| t.buf.protected()));
    assert_ne!(a.tabs[0].buf.receipt.unwrap().saved.id, before);
    assert_eq!(count(), 3);
    // Both receipts are current. A caret-only change writes the session
    // first. Its lost reply must not retire the superseded first draft.
    let last = a.journal.last.clone().unwrap();
    assert_ne!(last.tabs[0].caret, 0);
    (a.tab_mut().view.caret, a.tab_mut().view.anchor) = (0, 0);
    fail_at(Point::AfterRename, 64, || {
        a.checkpoint(true);
        assert!(a.journal.writing);
        run_posted(&mut a, |a| !a.journal.writing);
    });
    assert!(a.journal.failed);
    assert_eq!(a.journal.last.as_ref(), Some(&last));
    assert_eq!(count(), 3);
    drop(a);
    let mut a = start(&d);
    run_posted(&mut a, |a| !a.tab().buf.restoring());
    assert_eq!(bytes(&a), b"first pending");
    assert_eq!((a.tab().view.caret, a.tab().view.anchor), (0, 0));
    a.activate(a.tabs[1].id);
    run_posted(&mut a, |a| !a.tab().buf.restoring());
    assert_eq!(bytes(&a), b"second two three");
}

#[test]
fn backup_failure_still_asks_and_leaves_the_previous_generation_recoverable() {
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    insert(&mut a, "one");
    durable(&mut a);
    let old = a.journal.last.clone().unwrap();
    insert(&mut a, " two");
    let file = d.0.join("FastEdit").join(files::store::FOLDER).join(files::store::SLOTS[0]);
    let held = fs::OpenOptions::new().read(true).share_mode(0).open(&file).unwrap();
    a.quit_asked();
    run_posted(&mut a, |a| !a.journal.writing);
    assert!(a.journal.failed && !a.may_quit());
    assert!(!a.tab().buf.protected() && a.tab().buf.backup_warning.is_some());
    assert!(matches!(a.modals.front().map(|m| &m.ask), Some(Ask::Dirty(After::Close))));
    assert_eq!(bytes(&a), b"one two");
    drop(held);
    drop(a);
    assert_eq!(Store::at(d.0.clone()).unwrap().load().session, old);
    let mut a = start(&d);
    run_posted(&mut a, |a| !a.tab().buf.restoring());
    assert_eq!(bytes(&a), b"one");
}

enum ExitCase {
    LostDraft,
    Verified,
    StillChecking,
    LostWhileChecking,
    MetadataBlocked,
}

#[test]
fn a_late_save_cannot_clear_a_failed_exit_backup_of_newer_edits() {
    let _one = posted_alone();
    use ExitCase::*;
    for case in [LostDraft, Verified, StillChecking, LostWhileChecking, MetadataBlocked] {
        quit_after_delayed_save(case);
    }
}

fn quit_after_delayed_save(case: ExitCase) {
    let d = Area::new();
    let mut a = start(&d);
    let path = d.0.join("saved.txt");
    insert(&mut a, "first");
    // Complete the disk write but hold its reply until quit verifies
    // the newer draft. Exercise both success and failed replacement.
    let b = &mut a.tab_mut().buf;
    let (revision, content) = (b.doc.revision(), b.token);
    let saved = files::save_new(b.doc.snapshot(), &path, &Protection::new(false)).ok().unwrap();
    b.pretend_writing(Some(path.clone()));
    b.doc.break_group();
    insert(&mut a, " second");
    durable(&mut a);
    let old = a.tab().buf.receipt.unwrap().saved.id;
    assert!(a.tab().buf.protected());
    let block = || {
        // The first durable checkpoint created slot 0. write_checked
        // opens both slots before selecting either for replacement.
        let slot = d.0.join("FastEdit").join(files::store::FOLDER).join(files::store::SLOTS[0]);
        fs::OpenOptions::new().read(true).share_mode(0).open(slot).unwrap()
    };
    let lost = matches!(case, ExitCase::LostDraft | ExitCase::LostWhileChecking);
    let draft_lock = lost.then(|| {
        let draft = fs::read_dir(draft_dir(&d)).unwrap().next().unwrap().unwrap().path();
        fs::remove_file(draft).unwrap();
        block()
    });
    a.quit_asked();
    let checking = matches!(case, ExitCase::StillChecking | ExitCase::LostWhileChecking);
    if !checking {
        run_posted(&mut a, |a| !a.journal.writing);
        assert!(a.closing_after_save());
        assert_eq!(a.journal.failed, lost);
        assert_eq!(a.tab().buf.backup_warning.is_some(), lost);
        assert_eq!(a.tab().buf.protected(), !lost);
    }
    assert_eq!(a.journal.writing, checking);
    // Hold the lock before the reply and through the final checkpoint
    // that may_quit starts after the window has accepted the reply.
    let metadata_lock = matches!(case, ExitCase::MetadataBlocked).then(block);
    a.save_ended(a.active, Ok(saved), path.clone(), false, revision, content);
    if checking {
        assert!(!a.may_quit() && a.journal.writing);
        run_posted(&mut a, |a| !a.journal.writing);
    }
    drop(draft_lock);
    assert_eq!(a.journal.failed, lost);
    assert!(a.tab().buf.doc.dirty() && a.tab().buf.message.contains("仍有未儲存的修改"));
    assert_eq!(a.tab().buf.backup_warning.is_some(), lost);
    assert_eq!(a.tab().buf.protected(), !lost);
    assert_eq!(bytes(&a), b"first second");
    assert_eq!(fs::read(&path).unwrap(), b"first");
    if lost {
        assert!(!a.may_quit());
        assert!(matches!(a.modals.pop_front().unwrap().ask, Ask::Dirty(After::Close)));
        a.call_off();
        a.quit_asked();
    } else {
        // The bytes were verified, but the path and digest still need
        // publishing before the process can leave.
        assert!(a.modals.is_empty() && a.quit);
        assert!(!a.journal.writing);
        assert!(!a.may_quit() && a.journal.writing);
        if let Some(lock) = metadata_lock {
            run_posted(&mut a, |a| !a.journal.writing);
            assert!(a.journal.failed && !a.tab().buf.protected());
            assert!(matches!(a.modals.pop_front().unwrap().ask, Ask::SessionError(_)));
            assert!(!a.may_quit());
            assert_eq!(bytes(&a), b"first second");
            drop(lock);
            a.carry_on();
            assert!(!a.quit && a.leaving.is_none() && a.round.is_none());
            a.quit_asked();
        }
    }
    finish(&mut a);
    assert!(a.tab().buf.protected() && a.may_quit());
    assert_eq!(a.tab().buf.receipt.unwrap().saved.id != old, lost);
    watch::unwatch(a.id());
    drop(a);
    restored_draft(&d, &path, b"first second", b"first");
}

fn restored_draft(d: &Area, path: &Path, current: &[u8], disk: &[u8]) {
    let mut a = start(d);
    run_posted(&mut a, |a| !a.tab().buf.restoring() && !a.tab().buf.checking_original());
    assert!(watch::registered(a.id(), a.tab().buf.token, path));
    assert_eq!(bytes(&a), current);
    assert!(a.tab().buf.doc.dirty() && a.tab().buf.protected());
    assert_eq!(a.tab().buf.path.as_deref(), Some(path));
    assert_eq!(a.tab().buf.digest, Some(crate::memory::sha256(disk).unwrap()));
    assert!(!a.tab().buf.confirm_original);
    assert_eq!(fs::read(path).unwrap(), disk);
    watch::unwatch(a.id());
}

#[test]
fn saving_the_current_revision_cannot_revalidate_a_failed_receipt_on_undo() {
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    insert(&mut a, "draft");
    durable(&mut a);
    assert!(a.tab().buf.protected());
    a.tab_mut().buf.backup_warning = Some("備份未能確認".into());
    a.tab_mut().buf.doc.break_group();
    insert(&mut a, " saved");
    let path = d.0.join("latest.txt");
    a.save(a.id(), Some(path.clone()), false);
    run_posted(&mut a, |a| !a.tab().buf.writing());
    assert!(!a.tab().buf.doc.dirty() && a.tab().buf.backup_warning.is_none());
    assert_eq!(a.tab().buf.message, "已存檔");
    assert!(a.tab().buf.receipt.is_none());
    assert_eq!(fs::read(path).unwrap(), b"draft saved");
    a.push(Cmd::Undo);
    assert_eq!(bytes(&a), b"draft");
    assert!(a.tab().buf.doc.dirty() && !a.tab().buf.protected());
    watch::unwatch(a.id());
}

#[test]
fn undo_can_trust_a_valid_receipt_only_while_the_session_references_it() {
    let _one = posted_alone();
    for retire in [false, true] {
        undo_after_save(retire);
    }
}

fn undo_after_save(retire: bool) {
    let d = Area::new();
    let mut a = start(&d);
    insert(&mut a, "old");
    durable(&mut a);
    let old = a.tab().buf.receipt.unwrap().saved.id;
    a.tab_mut().buf.doc.break_group();
    insert(&mut a, " new");
    let path = d.0.join("current.txt");
    a.save(a.id(), Some(path.clone()), false);
    run_posted(&mut a, |a| !a.tab().buf.writing());
    assert!(!a.tab().buf.doc.dirty());
    a.push(Cmd::Undo);
    assert!(a.tab().buf.protected());
    assert_eq!(bytes(&a), b"old");
    assert_eq!(a.tab().buf.receipt.unwrap().saved.id, old);
    if retire {
        a.push(Cmd::Redo);
        assert!(!a.tab().buf.doc.dirty());
        durable(&mut a);
        assert!(a.tab().buf.receipt.is_none());
        a.push(Cmd::Undo);
        assert_eq!(bytes(&a), b"old");
        assert!(a.tab().buf.doc.dirty() && !a.tab().buf.protected());
    }
    a.quit_asked();
    finish(&mut a);
    assert!(a.may_quit());
    assert_eq!(a.tab().buf.receipt.unwrap().saved.id != old, retire);
    watch::unwatch(a.id());
    drop(a);
    restored_draft(&d, &path, b"old", b"old new");
}

#[test]
fn temporary_pipe_requests_release_capacity_on_cancel_and_after_the_last_slice() {
    use crate::instance::Listener;
    use fast_protocol::{Action, Code, FileRef, Open, Place, Receiver};

    // All in-process Listener tests sharing the window queue take this lock.
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    let path = d.0.join("requested.txt");
    let original = "first\r\n字🙂b";
    fs::write(&path, original).unwrap();
    let place = Place { file: FileRef::new(path.to_str().unwrap().to_owned()), line: Some(2), column: Some(2), page: None };
    // Each request reserves its path and the exact local drive binding.
    let device = Listener::fixture_device(&place.file.path);
    let path_bytes = 101 * (place.file.path.len() + device.len());
    let held = (1, 101, path_bytes, 0);
    let empty = (0, 0, 0, 0);
    for consent in [false, true] {
        assert_eq!(Listener::queue_usage(), empty);
        // Repeating one local file crosses the prompt threshold without
        // needing network access or opening a hundred distinct files.
        let request = Open { files: vec![place.clone(); 101], temporary: true };
        assert_eq!(Listener.take(crate::instance::request(Action::Open(request)), std::process::id()).code, Code::TAKEN);
        // Snapshot the in-flight counters, but deliver the job to its
        // own window before any assertion can leave it on the shared queue.
        let sent = Listener::queue_usage();
        run_posted(&mut a, |a| !a.requests.is_empty());
        assert_eq!(sent, (1, 101, path_bytes, 1));
        assert_eq!(Listener::queue_usage(), held);
        assert!(a.front_requested);
        a.front_requested = false;
        assert!(!a.open_requests(None));
        let m = a.next_question(None).ok().unwrap();
        let Ask::Requested(batch, text) = m.ask else { panic!() };
        assert_eq!(Listener::queue_usage(), held);
        assert!(text.contains("101"));
        assert!(a.tab().buf.is_blank() && a.tab().buf.wanted().is_none());
        if consent {
            a.answer(|a| a.requests.push_front(batch));
        } else {
            drop(batch);
        }
        // The window finishes every dialog, including cancellations.
        a.answer(|_| {});
        if !consent {
            assert!(a.requests.is_empty() && a.modals.is_empty());
            assert_eq!(Listener::queue_usage(), empty);
            assert!(a.tab().buf.is_blank() && a.tab().buf.wanted().is_none());
            continue;
        }
        assert!(a.open_requests(None));
        for _ in 0..101 {
            assert_eq!(Listener::queue_usage(), held);
            if !a.open_requests(None) {
                break;
            }
        }
        assert_eq!(Listener::queue_usage(), empty);
        assert!(a.requests.is_empty() && a.modals.is_empty());
    }
    // Ready precedes the background line/column reply, which consumes at.
    run_posted(&mut a, |a| {
        let b = &a.tab().buf;
        b.wanted().is_none() && b.state == State::Ready && b.destination.at.is_none()
    });
    assert_eq!((a.tab().view.caret, a.tab().view.anchor), (10, 10));
    assert_eq!(a.tabs.len(), 1);
    assert!(a.tab().buf.temporary && a.tab().buf.local_only);
    assert_eq!(bytes(&a), original.as_bytes());
    insert(&mut a, "edit");
    durable(&mut a);
    assert!(a.tab().buf.doc.dirty() && !a.tab().buf.protected());
    assert!(a.journal.last.as_ref().unwrap().tabs.is_empty());
    assert!(a.recent_files.files.is_empty() && !draft_dir(&d).exists());
    let tab = a.id();
    let token = a.tab().buf.token;
    assert!(watch::registered(tab, token, &path));
    a.close_tab(tab);
    let m = a.next_question(None).ok().unwrap();
    assert!(a.present(tab, &m.ask));
    assert!(matches!(m.ask, Ask::Dirty(After::Close)));
    a.answer(|a| a.discard_then(tab, After::Close));
    assert!(a.at(tab).is_none() && !watch::registered(tab, token, &path));
    assert!(a.closed.is_empty() && a.recent_files.files.is_empty());
    assert_eq!(fs::read(&path).unwrap(), original.as_bytes());
    assert_eq!(Listener::queue_usage(), empty);
}

#[test]
fn temporary_requests_open_distinct_tabs_without_retaining_paths() {
    use crate::instance::Listener;
    use fast_protocol::{Action, Code, FileRef, Open, Place, Receiver};

    let _one = posted_alone();
    assert_eq!(Listener::queue_usage(), (0, 0, 0, 0));
    let d = Area::new();
    let mut a = start(&d);
    // One more than the maximum per slice.
    let paths: Vec<_> = (0..9).map(|n| d.0.join(format!("temp-{n}.txt"))).collect();
    let files = paths
        .iter()
        .enumerate()
        .map(|(n, p)| {
            fs::write(p, format!("temporary-{n}")).unwrap();
            Place { file: FileRef::new(p.to_str().unwrap()), line: None, column: None, page: None }
        })
        .collect();
    assert_eq!(Listener.take(crate::instance::request(Action::Open(Open { files, temporary: true })), std::process::id()).code, Code::TAKEN);
    run_posted(&mut a, |a| !a.requests.is_empty());
    assert_eq!(a.requests.len(), 1);
    assert_eq!(Listener::queue_usage().1, paths.len());
    assert!(a.open_requests(None));
    for _ in 0..paths.len() {
        if !a.open_requests(None) {
            break;
        }
    }
    assert!(a.requests.is_empty() && a.modals.is_empty());
    assert_eq!(Listener::queue_usage(), (0, 0, 0, 0));
    assert_eq!(a.tabs.len(), paths.len());
    run_posted(&mut a, |a| a.tabs.iter().all(|t| t.buf.wanted().is_none() && t.buf.state == State::Ready));
    durable(&mut a);
    assert!(a.journal.last.as_ref().unwrap().tabs.is_empty());
    for (n, path) in paths.iter().enumerate() {
        let t = a.tabs.iter().find(|t| t.buf.path.as_ref() == Some(path)).unwrap();
        assert!(t.buf.temporary && t.buf.local_only);
        let (id, token) = (t.id, t.buf.token);
        assert!(watch::registered(id, token, path));
        a.close_tab(id);
        assert!(a.at(id).is_none() && !watch::registered(id, token, path));
        assert_eq!(fs::read(path).unwrap(), format!("temporary-{n}").as_bytes());
    }
    assert!(a.tabs.len() == 1 && a.tab().buf.is_blank());
    assert!(a.closed.is_empty() && a.recent_files.files.is_empty() && !draft_dir(&d).exists());
    assert_eq!(Listener::queue_usage(), (0, 0, 0, 0));
}

#[test]
fn temporary_files_never_enter_the_session_recents_backups_or_closed_history() {
    use crate::instance::Destination;

    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    let path = d.0.join("temporary.txt");
    fs::write(&path, "\u{feff}abc\r\n🙂b").unwrap();
    a.open_requested(path.clone(), Destination { temporary: true, local_only: false, at: Some((2, 2)) });
    durable(&mut a);
    assert!(a.journal.last.as_ref().unwrap().tabs.is_empty());
    run_posted(&mut a, |a| a.tab().buf.state == State::Ready && a.tab().view.caret == 12);
    assert_eq!(a.tab().view.anchor, 12);
    assert!(a.tab().buf.temporary);
    insert(&mut a, "new");
    let content = bytes(&a);
    a.save(a.id(), None, false);
    run_posted(&mut a, |a| !a.tab().buf.writing());
    assert_eq!(fs::read(&path).unwrap(), content);
    insert(&mut a, "more");
    durable(&mut a);
    assert!(a.tab().buf.doc.dirty() && !a.tab().buf.protected());
    assert!(a.journal.last.as_ref().unwrap().tabs.is_empty());
    assert!(a.recent_files.files.is_empty() && !draft_dir(&d).exists());
    let tab = a.id();
    a.quit_asked();
    assert!(matches!(a.modals.front().map(|m| &m.ask), Some(Ask::Dirty(After::Close))));
    assert!(!a.may_quit());
    let m = a.next_question(None).ok().unwrap();
    assert!(a.present(tab, &m.ask));
    a.answer(|a| a.stay(tab));
    a.close_tab(tab);
    let m = a.next_question(None).ok().unwrap();
    assert!(a.present(tab, &m.ask));
    a.answer(|a| a.discard_then(tab, After::Close));
    assert!(a.closed.is_empty() && a.recent_files.files.is_empty());
    assert_eq!(fs::read(&path).unwrap(), content);
}

#[test]
fn an_independent_draft_while_a_temporary_file_loads_can_be_recovered() {
    let _one = posted_alone();
    let d = Area::new();
    let path = PathBuf::from(d.entry(3).path.unwrap());
    let mut a = start(&d);
    a.open_requested(path.clone(), crate::instance::Destination { temporary: true, local_only: false, at: None });
    let id = a.id();
    insert(&mut a, "personal draft");
    assert!(a.tab().buf.wanted().is_some() && a.tab().buf.temporary_file());
    assert!(a.unrecoverable(id).is_none());
    a.checkpoint(true);
    finish(&mut a);
    let tabs = &a.journal.last.as_ref().unwrap().tabs;
    assert_eq!(tabs.len(), 1);
    assert!(tabs[0].path.is_none() && tabs[0].backup.is_some());
    run_posted(&mut a, |a| a.tabs.len() == 2 && a.tabs[1].buf.state == State::Ready);
    assert_eq!(a.tabs[1].buf.path.as_ref(), Some(&path));
    assert!(a.tabs[1].buf.temporary && !a.tabs[0].buf.temporary);
    assert!(a.recent_files.files.is_empty());
    a.remove_tabs(&[id], a.tabs[1].id);
    assert!(!a.closed.is_empty());
    watch::unwatch(a.id());
}

#[test]
fn a_second_open_cannot_turn_off_recovery_or_move_the_caret_after_typing() {
    use crate::instance::Destination;

    let _one = posted_alone();
    let d = Area::new();
    let path = PathBuf::from(d.entry(3).path.unwrap());
    let mut a = start(&d);
    a.open_file(path.clone());
    // This test needs a dispatched position, not one waiting for indexing.
    // The document can already be editable before lines_counted arrives.
    run_posted(&mut a, |a| {
        let b = &a.tab().buf;
        b.state == State::Ready && b.wanted().is_none() && b.doc.snapshot().newlines().is_some()
    });
    insert(&mut a, "edit");
    crate::window::pump_queued(&mut a);
    assert!(a.tab().buf.doc.dirty());
    durable(&mut a);
    for cancel_immediately in [true, false] {
        run_posted(&mut a, |a| a.tab().buf.doc.snapshot().newlines().is_some());
        assert_eq!(a.tab().buf.doc.snapshot().newlines(), Some(1));
        assert!(a.tab().view.queue.is_empty());
        a.open_requested(path.clone(), Destination { temporary: true, local_only: false, at: Some((2, 1)) });
        let pending = a.tab().buf.location_pending.expect("position dispatched");
        // No posted result runs during either edit. The pane path also
        // exercises the reply's own checks without App::push cancelling it.
        if cancel_immediately {
            insert(&mut a, "x");
            assert!(a.tab().buf.location_pending.is_none());
            assert_ne!(a.tab().buf.location_ticket, pending.0);
        } else {
            a.here().push(Cmd::Insert("x".into(), EditKind::Typing));
            assert_eq!(a.tab().buf.location_pending, Some(pending));
        }
        crate::window::pump_queued(&mut a);
        assert_ne!(a.tab().buf.doc.revision(), pending.2);
        let caret = a.tab().view.caret;
        run_posted(&mut a, |a| a.tab().buf.location_pending.is_none());
        assert!(a.tab().buf.destination.at.is_none());
        durable(&mut a);
        assert_eq!((a.tab().view.caret, a.tab().view.anchor), (caret, caret));
    }
    assert_eq!(a.tabs.len(), 1);
    assert!(a.tab().buf.protected() && !a.tab().buf.temporary);
    assert!(a.journal.last.as_ref().unwrap().tabs[0].backup.is_some());
    watch::unwatch(a.id());
}

#[test]
fn disabling_backup_cleans_both_generations_and_keeps_the_editor_dirty() {
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    insert(&mut a, "alpha");
    durable(&mut a);
    insert(&mut a, " beta");
    durable(&mut a);
    assert_eq!(fs::read_dir(draft_dir(&d)).unwrap().count(), 2);
    a.set_backup(false);
    finish(&mut a);
    assert!(a.tab().buf.doc.dirty() && !a.tab().buf.protected());
    assert_eq!(fs::read_dir(draft_dir(&d)).unwrap().count(), 0);
    assert_eq!(bytes(&a), b"alpha beta");
    a.quit_asked();
    assert!(!a.may_quit());
    assert!(matches!(a.modals.front().map(|m| &m.ask), Some(Ask::Dirty(After::Close))));
    drop(a);
    let loaded = Store::at(d.0.clone()).unwrap().load();
    assert!(!loaded.settings.backup && loaded.session.tabs.is_empty());
}

fn draft_count(dir: &Path) -> io::Result<usize> {
    match fs::read_dir(dir) {
        Ok(mut entries) => entries.try_fold(0, |n, entry| entry.map(|_| n + 1)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(e),
    }
}

fn count(d: &Area) -> usize {
    draft_count(&draft_dir(d)).unwrap()
}

#[test]
fn only_an_absent_or_empty_draft_directory_counts_as_empty() {
    let d = Area::new();
    let path = d.0.join("backups");
    assert_eq!(draft_count(&path).unwrap(), 0);
    fs::create_dir(&path).unwrap();
    assert_eq!(draft_count(&path).unwrap(), 0);
    fs::write(path.join("one"), []).unwrap();
    assert_eq!(draft_count(&path).unwrap(), 1);
    assert!(draft_count(&path.join("one")).is_err());
}

fn write_ends(a: &mut App) {
    run_posted(a, |a| !a.journal.writing);
}

fn backups_of(a: &App) -> Vec<Option<[u8; 16]>> {
    a.journal.last.as_ref().unwrap().tabs.iter().map(|e| e.backup).collect()
}

#[test]
fn a_session_that_cannot_be_written_leaves_no_drafts_behind() {
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    insert(&mut a, "one");
    durable(&mut a);
    insert(&mut a, " two");
    let slot = d.0.join("FastEdit").join(files::store::FOLDER).join(files::store::SLOTS[0]);
    let held = fs::OpenOptions::new().read(true).share_mode(0).open(slot).unwrap();
    for _ in 0..3 {
        a.checkpoint(true);
        write_ends(&mut a);
        assert!(a.journal.failed && !a.tab().buf.protected());
        assert_eq!(count(&d), 1);
    }
    // The timer holds back; what the person asks for does not.
    assert!(!a.checkpoint(false) && !a.journal.writing);
    a.clear_recent();
    a.checkpoint(false);
    assert!(a.journal.writing);
    write_ends(&mut a);
    drop(held);
    durable(&mut a);
    assert!(a.tab().buf.protected());
    assert_eq!(count(&d), 2);
}

#[test]
fn an_unanswered_session_publication_is_adopted_and_its_draft_used_again() {
    use files::interruption::{fail_at, Point};
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    insert(&mut a, "one");
    durable(&mut a);
    insert(&mut a, " two");
    fail_at(Point::Published, 64, || {
        a.checkpoint(true);
        write_ends(&mut a);
    });
    assert!(a.journal.failed && !a.tab().buf.protected());
    assert_eq!(count(&d), 2);
    let sent = a.tab().buf.unconfirmed.unwrap().saved.id;
    // Nothing is typed: the same draft is verified and becomes the receipt.
    durable(&mut a);
    assert!(a.tab().buf.protected());
    assert_eq!(a.tab().buf.receipt.unwrap().saved.id, sent);
    assert_eq!(count(&d), 2);
}

#[test]
fn a_lost_checkpoint_then_a_locked_slot_keeps_both_drafts_until_reconciled() {
    use files::interruption::{fail_at, Point};
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    insert(&mut a, "one");
    durable(&mut a);
    let old = a.tab().buf.receipt.unwrap().saved.id;
    insert(&mut a, " two");
    fail_at(Point::Published, 64, || {
        a.checkpoint(true);
        write_ends(&mut a);
    });
    assert!(a.journal.failed && !a.tab().buf.protected());
    let sent = a.tab().buf.unconfirmed.unwrap().saved.id;
    assert_ne!(sent, old);
    let state = d.0.join("FastEdit").join(files::store::FOLDER);
    let read_slots = || files::store::SLOTS.map(|name| fs::read(state.join(name)).unwrap());
    let before = read_slots();
    let ids = before.each_ref().map(|b| Session::decode_generation(b).unwrap().1.tabs[0].backup);
    assert!(ids.contains(&Some(old)) && ids.contains(&Some(sent)));
    let slot = files::store::SLOTS[ids.iter().position(|id| *id == Some(sent)).unwrap()];
    let held = fs::OpenOptions::new().read(true).share_mode(0).open(state.join(slot)).unwrap();
    a.checkpoint(true);
    write_ends(&mut a);
    assert!(a.journal.failed && !a.tab().buf.protected());
    assert_eq!(a.tab().buf.unconfirmed.unwrap().saved.id, sent);
    assert_eq!(a.tab().buf.receipt.unwrap().saved.id, old);
    assert_eq!(count(&d), 2);
    assert_eq!(read_generation(&a, old, false), b"one");
    assert_eq!(read_generation(&a, sent, false), b"one two");
    drop(held);
    assert_eq!(read_slots(), before);
    durable(&mut a);
    assert!(a.tab().buf.protected() && a.tab().buf.unconfirmed.is_none());
    assert_eq!(a.tab().buf.receipt.unwrap().saved.id, sent);
    assert_eq!(read_slots(), before);
    assert_eq!(count(&d), 2);
    drop(a);
    let mut a = start(&d);
    run_posted(&mut a, |a| !a.tab().buf.restoring());
    assert_eq!(bytes(&a), b"one two");
    assert_eq!(read_generation(&a, old, false), b"one");
    assert_eq!(read_generation(&a, sent, false), b"one two");
}

#[test]
fn a_draft_that_cannot_be_written_keeps_its_predecessor_and_not_the_others() {
    use files::interruption::{before_reply, fail_at, Point};
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    insert(&mut a, "first");
    a.new_tab();
    insert(&mut a, "second");
    durable(&mut a);
    let old = backups_of(&a);
    for i in 0..2 {
        a.activate(a.tabs[i].id);
        insert(&mut a, " more");
    }
    fail_at(Point::Sync, 112, || before_reply(|| {
        a.checkpoint(true);
    }));
    write_ends(&mut a);
    let new = backups_of(&a);
    assert_eq!(new[0], old[0]);
    assert_ne!(new[1], old[1]);
    assert!(!a.tabs[0].buf.protected() && a.tabs[1].buf.protected());
    assert_eq!(count(&d), 3);
}

#[test]
fn a_name_that_is_not_text_costs_only_that_tab_its_name() {
    use std::os::windows::ffi::OsStringExt;
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    let weird = d.0.join(std::ffi::OsString::from_wide(&[0x61, 0xd800, 0x62]));
    a.tab_mut().buf.path = Some(weird.clone());
    a.tab_mut().view.x = f32::NAN;
    insert(&mut a, "weird");
    a.new_tab();
    a.tab_mut().buf.path = Some(weird);
    a.new_tab();
    insert(&mut a, "plain");
    durable(&mut a);
    let entries = a.journal.last.as_ref().unwrap().tabs.clone();
    assert_eq!(entries.len(), 2);
    assert!(entries.iter().all(|e| e.path.is_none() && e.backup.is_some()));
    assert_ne!(entries[0].untitled, entries[1].untitled);
    assert!(a.tabs[0].buf.protected() && a.tabs[2].buf.protected());
    assert!(a.tabs[0].buf.message.contains("未命名") && a.tabs[1].buf.message.contains("不會列入"));
    drop(a);
    let mut a = start(&d);
    run_posted(&mut a, |a| !a.tab().buf.restoring());
    assert_eq!(a.tabs.len(), 2);
    assert_eq!(bytes(&a), b"plain");
}

#[test]
fn an_unread_tab_keeps_its_published_entry_while_others_are_backed_up() {
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    insert(&mut a, "first");
    a.new_tab();
    insert(&mut a, "second");
    durable(&mut a);
    let old = backups_of(&a);
    a.tabs[0].buf.parked = Some(Parked::Session(Some(Enc::Utf8)));
    insert(&mut a, " more");
    durable(&mut a);
    let new = backups_of(&a);
    assert_eq!(new.len(), 2);
    assert_eq!(new[0], old[0]);
    assert_ne!(new[1], old[1]);
}

#[test]
fn an_unanswered_probe_falls_back_only_where_nothing_can_encrypt() {
    use files::interruption::{before_reply, fail_at, Point};
    let _one = posted_alone();
    let source = Area::new();
    let local = PathBuf::from(source.entry(1).path.unwrap());
    let mut probes = Vec::new();
    let held = Arc::new(std::sync::Mutex::new(()));
    let block = held.lock().unwrap();
    // Both slots for this drive are held. After the timeout, queued
    // probes can only inspect the synthetic file in this test area.
    for _ in 0..2 {
        let held = held.clone();
        crate::background::open_job(&local, 0, move || drop(held.lock())).unwrap();
    }
    for (encrypted, code) in [(false, 6004), (false, 5), (true, 6004)] {
        let d = Area::new();
        let mut a = start(&d);
        // An access error alone is inconclusive. A volume that cannot
        // encrypt at all is independent evidence, even without EFS.
        let unsupported = a.journal.store.as_ref().unwrap().lock().unwrap()
            .cannot_encrypt(&io::Error::other("no error code"));
        if cfg!(feature = "efs-ci") || std::env::var_os("GITHUB_ACTIONS").is_some() {
            assert!(!unsupported);
        }
        let plain = !encrypted && (code == 6004 || unsupported);
        a.tab_mut().buf.path = Some(local.clone());
        a.tab_mut().buf.stamp = Some(Stamp { encrypted, ..fastedit_core::session::FileState::default().into() });
        insert(&mut a, "offline edit");
        fail_at(Point::Encrypt, code, || before_reply(|| {
            a.checkpoint(true);
        }));
        write_ends(&mut a);
        assert_eq!(a.tab().buf.protected(), plain, "{encrypted} {code}");
        if plain {
            assert!(!a.tab().buf.receipt.unwrap().saved.encrypted);
        }
        if !encrypted {
            a.checkpoint(true);
            write_ends(&mut a);
            // The buffer and the one look still waiting.
            assert_eq!(Arc::strong_count(&a.tab().buf.probing), 2);
            probes.push(a.tab().buf.probing.clone());
        }
    }
    drop(block);
    run_posted(&mut app(), |_| {
        Arc::strong_count(&held) == 1 && probes.iter().all(|p| Arc::strong_count(p) == 1 && !p.load(Ordering::Acquire))
    });
}

#[test]
fn blocked_settings_do_not_enable_history_after_activity_during_startup() {
    let _one = posted_alone();
    let d = Area::new();
    let off = Settings { recent: false, backup: false, ..Default::default() };
    let dir = d.0.join("FastEdit").join(files::store::FOLDER);
    let prefs = dir.join(files::store::SETTINGS);
    let mut store = Store::at(d.0.clone()).unwrap();
    store.load();
    store.write_settings(&off).unwrap();
    drop(store);
    let held = fs::OpenOptions::new().read(true).share_mode(0).open(&prefs).unwrap();
    let mut a = app();
    a.begin_session(Some(d.0.clone()));
    a.toggle_recent();
    a.toggle_recent();
    a.recent_files.add(Path::new("early.txt"));
    assert!(!a.recent_files.files.is_empty());
    run_posted(&mut a, |a| a.journal.loading.is_none());
    assert!(a.journal.notice().is_some_and(|s| s.contains("沒有備份")));
    assert!(!a.backup_enabled() && !a.recent_files.on && a.recent_files.files.is_empty());
    drop(held);
    insert(&mut a, "do not record");
    durable(&mut a);
    assert!(files::store::SLOTS.iter().all(|name| !dir.join(name).try_exists().unwrap()));
    assert!(!draft_dir(&d).try_exists().unwrap() || fs::read_dir(draft_dir(&d)).unwrap().next().is_none());
    assert_eq!(fs::read(prefs).unwrap(), off.encode());
    assert!(Store::at(d.0.clone()).is_err());
    drop(a);
    let a = start(&d);
    assert!(a.can_change_backup() && !a.backup_enabled() && !a.recent_files.on);
}

#[test]
fn unreadable_settings_at_start_allow_recovery_without_writing_new_history() {
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    assert!(a.backup_enabled() && a.recent_files.on);
    insert(&mut a, "kept");
    for n in 0..2 {
        a.recent_files.add(Path::new(&d.entry(n).path.unwrap()));
        durable(&mut a);
    }
    drop(a);
    let dir = d.0.join("FastEdit").join(files::store::FOLDER);
    let prefs = dir.join(files::store::SETTINGS);
    let original = fs::read(&prefs).unwrap();
    let snapshot = || {
        let records = files::store::SLOTS.map(|name| fs::read(dir.join(name)).unwrap());
        let drafts = fs::read_dir(draft_dir(&d)).unwrap().map(|entry| {
            let p = entry.unwrap().path();
            let data = fs::read(&p).unwrap();
            (p, data)
        }).collect::<std::collections::BTreeMap<_, _>>();
        assert!(!drafts.is_empty());
        (records, drafts)
    };
    let before = snapshot();
    for bad in [&b"broken"[..], b"version=1\nrecent=false\n", b"version=1\nbackup=false\n"] {
        fs::write(&prefs, bad).unwrap();
        let mut a = start(&d);
        run_posted(&mut a, |a| !a.tab().buf.restoring());
        assert_eq!(bytes(&a), b"kept");
        assert!(a.kept.as_deref().is_some_and(|s| s.contains("最近") && s.contains("備份")));
        assert!(!a.can_change_backup() && !a.backup_enabled());
        assert!(!a.recent_files.on && a.recent_files.files.is_empty());
        a.toggle_recent();
        a.set_backup(true);
        a.recent_files.add(Path::new("ignored.txt"));
        assert!(!a.backup_enabled() && !a.recent_files.on && a.recent_files.files.is_empty());
        a.forget();
        insert(&mut a, " new");
        durable(&mut a);
        assert!(!a.tab().buf.protected() && !a.finish_sign_out(Duration::from_secs(2)));
        a.quit_asked();
        assert!(!a.quit && matches!(a.modals.front().map(|m| &m.ask), Some(Ask::Dirty(After::Close))));
        drop(a);
        assert_eq!(fs::read(&prefs).unwrap(), bad);
        assert_eq!(snapshot(), before);
    }
    fs::write(&prefs, original).unwrap();
    let mut a = start(&d);
    run_posted(&mut a, |a| !a.tab().buf.restoring());
    assert!(a.backup_enabled() && a.recent_files.on);
    assert_eq!(bytes(&a), b"kept");
}

#[test]
fn a_broken_preferences_file_does_not_unprotect_anything() {
    use crate::files::interruption::{fail_at, Point};
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    insert(&mut a, "kept");
    durable(&mut a);
    fs::write(d.0.join("FastEdit").join(files::store::FOLDER).join(files::store::SETTINGS), b"not settings").unwrap();
    a.zoom(1.0);
    insert(&mut a, " more");
    let requested = Instant::now();
    a.checkpoint(true);
    write_ends(&mut a);
    assert!(a.tab().buf.protected() && a.tab().buf.backup_warning.is_none() && !a.journal.failed);
    let said = a.kept.as_ref().unwrap();
    assert!(
        said.contains("設定") && said.contains("不受影響") && !said.contains("清除最近檔案"),
        "{said}"
    );
    // Bound the failure time by the request and reply, even on a paused runner.
    let received = Instant::now();
    assert!(a.journal.prefs_retry.blocked(requested) && !a.journal.retry.blocked(requested));
    assert!(!a.journal.prefs_retry.blocked(received + Duration::from_secs(5)));

    // A simultaneous preferences error must not hide a pending clear.
    a.forget();
    fail_at(Point::CleanRecent, 32, || {
        a.checkpoint(true);
        write_ends(&mut a);
    });
    let said = a.kept.as_deref().unwrap();
    assert!(said.contains("無法儲存設定") && said.contains("清理舊紀錄未完成"), "{said}");
    assert!(a.journal.failed && a.journal.purge_recent && a.tab().buf.protected());
}

#[test]
fn drafts_stay_until_switching_backup_off_is_on_disk() {
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    insert(&mut a, "kept");
    durable(&mut a);
    let prefs = d.0.join("FastEdit").join(files::store::FOLDER).join(files::store::SETTINGS);
    let good = fs::read(&prefs).unwrap();
    fs::write(&prefs, b"not settings").unwrap();
    a.set_backup(false);
    write_ends(&mut a);
    // Tried again, it still waits.
    a.checkpoint(true);
    write_ends(&mut a);
    assert_eq!(count(&d), 1);
    assert!(a.journal.last.as_ref().unwrap().tabs[0].backup.is_some());
    let said = a.kept.clone().unwrap();
    assert!(said.contains("尚未完成") && !said.contains("不受影響"), "{said}");
    // It can be switched back on meanwhile, and off again.
    assert!(a.can_change_backup());
    a.set_backup(true);
    write_ends(&mut a);
    a.set_backup(false);
    write_ends(&mut a);
    assert_eq!(count(&d), 1);
    // Once the settings can be written, the drafts go.
    fs::write(&prefs, good).unwrap();
    a.checkpoint(true);
    finish(&mut a);
    assert_eq!(count(&d), 0);
}

#[test]
fn clearing_recent_waits_on_disk_until_disabling_backup_succeeds() {
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    insert(&mut a, "kept");
    for n in 0..2 {
        a.recent_files.add(Path::new(&d.entry(n).path.unwrap()));
        durable(&mut a);
    }
    let records = |a: &App| {
        a.journal
            .store
            .as_ref()
            .unwrap()
            .lock()
            .unwrap()
            .generations()
            .unwrap()
    };
    let before = records(&a);
    assert_eq!(before.len(), 2);
    assert!(before.iter().all(|s| !s.recent.is_empty()));
    let prefs =
        d.0.join("FastEdit")
            .join(files::store::FOLDER)
            .join(files::store::SETTINGS);
    let good = fs::read(&prefs).unwrap();
    fs::write(&prefs, b"not settings").unwrap();
    a.set_backup(false);
    write_ends(&mut a);
    // A clear can be requested after the warning, while preferences are waiting.
    let said = a.kept.as_ref().unwrap();
    assert!(
        said.contains("尚未完成") && said.contains("清除最近檔案") && said.contains("延後"),
        "{said}"
    );
    assert!(said.starts_with(crate::session::DELAYED_CLEAR));
    a.forget();
    assert!(a.recent_files.files.is_empty());
    a.checkpoint(true);
    write_ends(&mut a);
    assert!(a.journal.failed && a.journal.purge_recent && a.journal.purge_backups);
    assert_eq!(records(&a), before);
    assert_eq!(count(&d), 1);
    assert_eq!(bytes(&a), b"kept");

    fs::write(&prefs, good).unwrap();
    durable(&mut a);
    assert!(!a.journal.purge_recent && !a.journal.purge_backups);
    let after = records(&a);
    assert_eq!(after.len(), 2);
    assert!(after.iter().all(|s| s.recent.is_empty()));
    assert!(!a
        .kept
        .as_deref()
        .unwrap()
        .contains(crate::session::DELAYED_CLEAR));
    assert_eq!(count(&d), 0);
    assert!(a.tab().buf.doc.dirty());
    assert_eq!(bytes(&a), b"kept");
}

#[test]
fn a_lost_reply_after_disabling_backup_keeps_the_clear_pending() {
    use files::interruption::{fail_at, Point};
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    insert(&mut a, "kept");
    for n in 0..2 {
        a.recent_files.add(Path::new(&d.entry(n).path.unwrap()));
        durable(&mut a);
    }
    let state = d.0.join("FastEdit").join(files::store::FOLDER);
    let prefs = state.join(files::store::SETTINGS);
    let previous = Settings::decode(&fs::read(&prefs).unwrap()).unwrap();
    assert!(previous.backup);
    let records = || files::store::SLOTS.map(|name| fs::read(state.join(name)).unwrap());
    let before = records();
    for slot in &before {
        let record = Session::decode(slot).unwrap();
        assert!(!record.recent.is_empty() && record.tabs[0].backup.is_some());
    }
    let draft = fs::read_dir(draft_dir(&d))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let saved = fs::read(&draft).unwrap();

    a.forget();
    fail_at(Point::Published, 64, || {
        a.set_backup(false);
        write_ends(&mut a);
    });
    // The preferences were renamed, but the writer did not acknowledge them.
    let actual = Settings::decode(&fs::read(&prefs).unwrap()).unwrap();
    assert_eq!(
        actual,
        Settings {
            backup: false,
            ..previous
        }
    );
    assert_eq!(a.journal.settings, Some(previous));
    assert!(a.journal.failed && a.journal.purge_recent && a.journal.purge_backups);
    assert_eq!(records(), before);
    assert_eq!(fs::read(&draft).unwrap(), saved);
    // An identical retry cannot acknowledge that lost reply.
    a.checkpoint(true);
    write_ends(&mut a);
    assert_eq!(a.journal.settings, Some(previous));
    assert_eq!(Settings::decode(&fs::read(&prefs).unwrap()).unwrap(), actual);
    assert!(a.journal.failed && a.journal.purge_recent && a.journal.purge_backups);
    assert!(a.recent_files.files.is_empty());
    assert_eq!(records(), before);
    assert_eq!(count(&d), 1);
    assert_eq!(fs::read(&draft).unwrap(), saved);
    assert!(a.tab().buf.doc.dirty());
    assert_eq!(bytes(&a), b"kept");
    let said = a.kept.as_deref().unwrap();
    assert!(said.starts_with(crate::session::DELAYED_CLEAR), "{said}");
    assert!(
        said.contains("停用備份尚未完成") && said.contains("磁碟"),
        "{said}"
    );
    assert!(
        said.contains("請在下次啟動時確認備份設定") && !said.contains("照舊"),
        "{said}"
    );
    drop(a);

    // The file format has no durable clear intent. Report both states and
    // require an explicit new clear, without losing the previous draft.
    let mut a = start(&d);
    run_posted(&mut a, |a| !a.tab().buf.restoring());
    assert!(!a.backup_enabled() && a.tab().buf.doc.dirty());
    let notice = a.kept.as_deref().unwrap();
    assert!(notice.contains("已停用") && notice.contains("再次清除") && notice.contains("草稿"), "{notice}");
    assert_eq!(bytes(&a), b"kept");
    assert_eq!(records(), before);
    assert_eq!(fs::read(&draft).unwrap(), saved);
    assert!(!a.finish_sign_out(Duration::from_secs(20)));
    a.forget();
    durable(&mut a);
    insert(&mut a, " later");
    durable(&mut a);
    assert!(!a.tab().buf.protected());
    assert_eq!(count(&d), 1);
    assert_eq!(fs::read(&draft).unwrap(), saved);
    for slot in records() {
        let record = Session::decode(&slot).unwrap();
        assert!(record.recent.is_empty() && record.tabs[0].backup.is_some());
    }
    a.quit_asked();
    assert!(matches!(a.modals.front().map(|m| &m.ask), Some(Ask::Dirty(After::Close))));
    drop(a);

    let mut a = start(&d);
    run_posted(&mut a, |a| !a.tab().buf.restoring());
    assert!(!a.backup_enabled() && a.recent_files.files.is_empty());
    assert_eq!(bytes(&a), b"kept");
    a.set_backup(true);
    finish(&mut a);
    a.set_backup(false);
    finish(&mut a);
    assert_eq!(count(&d), 0);
    drop(a);
    let a = start(&d);
    assert!(!a.backup_enabled() && a.tab().buf.is_blank());
}

#[test]
fn leaving_is_possible_when_backup_cannot_be_switched_off() {
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    insert(&mut a, "kept");
    durable(&mut a);
    fs::write(d.0.join("FastEdit").join(files::store::FOLDER).join(files::store::SETTINGS), b"not settings").unwrap();
    a.set_backup(false);
    write_ends(&mut a);
    a.modals.clear();
    a.quit_asked();
    a.discard_then(a.id(), After::Close);
    // As the dialog that was just answered.
    a.modals.clear();
    assert!(!a.may_quit());
    write_ends(&mut a);
    // Asked once, and the answer is enough.
    let asked = a.modals.iter().filter(|m| matches!(m.ask, Ask::SessionError(_))).count();
    assert_eq!(asked, 1);
    assert!(a
        .modals
        .iter()
        .any(|m| matches!(&m.ask, Ask::SessionError(s)
        if s.contains("清除最近檔案") && s.contains("磁碟") && s.contains("延後"))));
    a.allow_failed_exit();
    a.modals.clear();
    assert!(a.may_quit());
    assert_eq!(count(&d), 1);
}

#[test]
fn a_draft_that_cannot_be_read_can_be_given_up() {
    let _one = posted_alone();
    for disabling in [false, true] {
        let d = Area::new();
        let mut a = start(&d);
        insert(&mut a, "lost");
        durable(&mut a);
        drop(a);
        let draft = fs::read_dir(draft_dir(&d)).unwrap().next().unwrap().unwrap().path();
        fs::write(&draft, b"broken").unwrap();
        let mut a = start(&d);
        run_posted(&mut a, |a| !a.tab().buf.restoring());
        let tab = a.id();
        if disabling {
            a.set_backup(false);
        } else {
            a.close_tab(tab);
            run_posted(&mut a, |a| !a.tab().buf.restoring());
        }
        let Ask::Unrestorable { why, disabling: asked } = a.modals.pop_front().unwrap().ask else { panic!("not asked") };
        assert!(!why.is_empty() && asked == disabling);
        a.drop_unrestorable(tab, asked);
        assert!(a.at(tab).is_none() && a.closed.is_empty());
        assert_eq!(a.backup_enabled(), !disabling);
        if !disabling {
            a.checkpoint(true);
        }
        verify_relinquished(a, &d, &draft, disabling);
    }
}

#[test]
fn a_draft_is_kept_while_backups_cannot_be_switched_off() {
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    insert(&mut a, "lost");
    durable(&mut a);
    drop(a);
    let draft = fs::read_dir(draft_dir(&d)).unwrap().next().unwrap().unwrap().path();
    fs::write(&draft, b"broken").unwrap();
    let mut a = start(&d);
    run_posted(&mut a, |a| !a.tab().buf.restoring());
    write_ends(&mut a);
    let tab = a.id();
    a.journal.writing = true;
    a.drop_unrestorable(tab, true);
    assert!(a.at(tab).is_some() && a.tab().buf.dormant_draft() && a.backup_enabled());
    assert_eq!(a.tab().buf.message, "正在寫入備份，還不能停用；頁籤與備份都保留，請稍後再試");
    a.journal.writing = false;
    a.drop_unrestorable(tab, true);
    assert!(a.at(tab).is_none() && !a.backup_enabled());
    verify_relinquished(a, &d, &draft, true);
}

fn verify_relinquished(mut a: App, d: &Area, draft: &Path, disabling: bool) {
    finish(&mut a);
    assert!(a.journal.last.as_ref().unwrap().tabs.is_empty());
    if disabling {
        assert!(a.kept.as_deref().is_some_and(|s| s.contains("舊備份") && s.contains("沒有刪除")));
        let records = a.journal.store.as_ref().unwrap().lock().unwrap().generations().unwrap();
        assert!(records.iter().all(|s| s.tabs.iter().all(|e| e.backup.is_none())));
    }
    // Relinquishing its place in the session never authorizes deleting
    // an unidentifiable record on disk.
    assert_eq!(count(d), 1);
    assert_eq!(fs::read(draft).unwrap(), b"broken");
    drop(a);
    let a = start(d);
    assert_eq!(a.backup_enabled(), !disabling);
    assert!(a.tab().buf.is_blank() && !a.tab().buf.dormant_draft());
    assert!(a.journal.last.as_ref().unwrap().tabs.is_empty());
    assert_eq!(fs::read(draft).unwrap(), b"broken");
}

#[test]
fn a_draft_being_tried_again_is_not_given_up_by_an_older_answer() {
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    insert(&mut a, "lost");
    durable(&mut a);
    drop(a);
    let draft = fs::read_dir(draft_dir(&d)).unwrap().next().unwrap().unwrap().path();
    fs::write(&draft, b"broken").unwrap();
    let mut a = start(&d);
    run_posted(&mut a, |a| !a.tab().buf.restoring());
    let tab = a.id();
    a.close_tab(tab);
    run_posted(&mut a, |a| !a.tab().buf.restoring());
    a.modals.clear();
    // F5 while the question is still on the screen.
    a.resume_file();
    assert!(a.tab().buf.restoring());
    a.drop_unrestorable(tab, true);
    assert!(a.at(tab).is_some() && a.tab().buf.dormant_draft() && a.backup_enabled());
    assert!(a.tab().buf.message.contains("重試"));
    run_posted(&mut a, |a| !a.tab().buf.restoring());
    write_ends(&mut a);
    assert_eq!(fs::read(&draft).unwrap(), b"broken");
}

#[test]
fn signing_out_asks_about_what_the_checkpoint_could_not_protect() {
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    a.tab_mut().buf.temporary = true;
    insert(&mut a, "temporary");
    a.session_ending();
    run_posted(&mut a, |a| !a.modals.is_empty());
    assert!(matches!(a.modals.front().map(|m| &m.ask), Some(Ask::Dirty(After::Close))));
}

#[test]
fn signing_out_during_a_write_makes_another_one() {
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    insert(&mut a, "a");
    a.checkpoint(true);
    insert(&mut a, "b");
    a.session_ending();
    run_posted(&mut a, |a| !a.journal.writing && a.tab().buf.protected());
    assert!(a.modals.is_empty() && !a.quit);
}

#[test]
fn a_full_session_takes_no_more_files() {
    use fastedit_core::session::{MAX_TABS, SPARE_TABS};
    let _one = posted_alone();
    let d = Area::new();
    let mut a = app();
    insert(&mut a, "x");
    while a.tabs.len() < MAX_TABS - SPARE_TABS - 1 {
        a.add_tab();
    }
    let paths: Vec<_> = (0..3).map(|n| PathBuf::from(d.entry(n).path.unwrap())).collect();
    let first = paths[0].clone();
    a.open_now(paths);
    a.new_tab();
    assert_eq!(a.tabs.len(), MAX_TABS - SPARE_TABS);
    let said = a.modals.iter().filter(|m| matches!(&m.ask, Ask::Error(t) if t.contains("最多同時開啟"))).count();
    assert_eq!(said, 1);
    run_posted(&mut a, |a| a.tabs.iter().all(|t| t.buf.wanted().is_none() && t.buf.state != State::Loading));
    let opened = a.tabs.iter().find(|t| t.buf.path.as_ref() == Some(&first)).unwrap();
    assert_eq!(opened.buf.state, State::Ready);
    watch::unwatch(opened.id);
}

#[test]
fn a_name_the_record_cannot_hold_costs_only_that_tab_its_name() {
    let _one = posted_alone();
    let d = Area::new();
    let odd = PathBuf::from(r"\\?\C:\fe-none\ends.");
    let mut a = start(&d);
    a.tab_mut().buf.path = Some(odd.clone());
    insert(&mut a, "odd");
    a.recent_files.files.push(odd);
    a.new_tab();
    insert(&mut a, "plain");
    durable(&mut a);
    let record = a.journal.last.as_ref().unwrap();
    assert!(record.recent.is_empty());
    assert!(record.tabs.len() == 2 && record.tabs.iter().all(|e| e.path.is_none() && e.backup.is_some()));
    assert!(a.tabs.iter().all(|t| t.buf.protected()));
    // The record's rule is never looser than the one for opening a file.
    for path in [r"C:\dir\file", r"\\server\share\file", r"\\?\C:\dir\file", r"\\?\UNC\server\share\file"] {
        assert!(fastedit_core::session::recordable(path) && files::disk_path(Path::new(path)).is_ok(), "{path}");
    }
}

#[test]
fn the_first_encryption_observation_survives_a_restart_without_another_write() {
    let _one = posted_alone();
    let d = Area::new();
    let path = d.0.join("empty.txt");
    fs::File::create_new(&path).unwrap();
    let encrypted = encrypt_fixture(&path);
    let stamp = Stamp::of_path(&path).unwrap();
    let mut a = start(&d);
    // Keep every field but encryption equal. An empty original does not
    // need a digest, so the recheck alone would clear the confirmation.
    a.tab_mut().buf.path = Some(path.clone());
    a.tab_mut().buf.stamp = Some(Stamp { encrypted: false, ..stamp });
    insert(&mut a, "draft");
    durable(&mut a);
    assert_eq!(a.tab().buf.confirm_original, encrypted);
    drop(a);
    let record = Store::at(d.0.clone()).unwrap().load().session;
    let entry = &record.tabs[0];
    assert_eq!(entry.stamp, Some(stamp.into()));
    assert_eq!(entry.confirm_original, encrypted);
    assert!(entry.backup.is_some());
    let mut a = start(&d);
    run_posted(&mut a, |a| !a.tab().buf.restoring() && !a.tab().buf.checking_original());
    assert_eq!(a.tab().buf.confirm_original, encrypted);
    assert_eq!(a.tab().buf.stamp, Some(stamp));
    assert_eq!(bytes(&a), b"draft");
    watch::unwatch(a.id());
}

#[test]
fn restoring_a_detached_draft_keeps_only_its_encryption_requirement() {
    let _one = posted_alone();
    let d = Area::new();
    for encrypted in [false, true] {
        let mut e = d.entry(1);
        e.stamp.as_mut().unwrap().encrypted = encrypted;
        e.digest = Some([1; 32]);
        e.confirm_original = true;
        e.local_only = true;
        e.backup = Some([4; 16]);
        for duplicate in [false, true] {
            let mut a = app();
            let mut old = e.clone();
            if duplicate {
                a.tab_mut().buf.path = old.path.as_ref().map(PathBuf::from);
            } else {
                old.path = None;
            }
            a.merge_tabs(&Session { tabs: vec![old], ..Default::default() });
            let b = &a.tabs.last().unwrap().buf;
            assert!(b.dormant_draft() && b.path.is_none() && b.digest.is_none());
            assert!(!b.confirm_original && !b.local_only);
            assert_eq!(b.stamp.map(FileState::from), encrypted.then_some(FileState { encrypted, ..Default::default() }));
        }
    }
}

#[test]
fn a_damaged_archive_warns_about_recent_paths_even_when_backups_are_switched_off() {
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    insert(&mut a, "kept");
    a.recent_files.add(Path::new(&d.entry(0).path.unwrap()));
    durable(&mut a);
    let state = d.0.join("FastEdit").join(files::store::FOLDER);
    let archive = state.join(format!("session.0.{}.bad", files::unique()));
    fs::write(&archive, b"unknown").unwrap();
    let part = draft_dir(&d).join(format!("{:032x}.draft.part", 41));
    fs::write(&part, b"unfinished").unwrap();
    a.forget();
    a.set_backup(false);
    finish(&mut a);
    assert_eq!(fs::read(&archive).unwrap(), b"unknown");
    let notice = a.kept.as_deref().unwrap();
    assert!(notice.contains("最近檔案") && notice.contains("已停用備份") && notice.contains("舊備份"), "{notice}");
    assert!(notice.contains("1 份草稿") && notice.contains("1 份未完成") && notice.contains(".part"), "{notice}");
    assert_eq!(fs::read(part).unwrap(), b"unfinished");
    let store = a.journal.store.as_ref().unwrap().lock().unwrap();
    assert!(store.generations().unwrap().iter().all(|s| s.recent.is_empty()));
    assert_eq!(count(&d), 2);
    assert_eq!(bytes(&a), b"kept");
}

#[test]
fn an_unreadable_draft_stops_startup_collection_before_any_old_file_is_removed() {
    let _one = posted_alone();
    let d = Area::new();
    let mut store = Store::at(d.0.clone()).unwrap();
    let save = |bytes: &[u8]| {
        let src = Source::from_bytes(bytes.to_vec(), Enc::Utf8);
        store.write_backup(&Snapshot::from_source(src.clone(), Enc::Utf8), &src, false, None).unwrap().id
    };
    let previous = save(b"recoverable");
    let current = save(b"unknown encoding");
    let entry = Entry { backup: Some(current), previous_backup: Some(previous), enc: None, ..Default::default() };
    store.write_session(&Session { tabs: vec![entry], ..Default::default() }).unwrap();
    drop(store);
    let all = || {
        fs::read_dir(draft_dir(&d)).unwrap().map(|f| {
            let f = f.unwrap();
            (f.file_name(), fs::read(f.path()).unwrap())
        }).collect::<std::collections::BTreeMap<_, _>>()
    };
    let before = all();
    assert_eq!(before.len(), 2);
    let a = start(&d);
    assert!(a.kept.as_deref().is_some_and(|s| s.contains("無法還原的備份")));
    assert!(!a.can_change_backup());
    assert_eq!(all(), before);
}

#[test]
fn an_unavailable_protection_lock_only_holds_back_its_own_tab() {
    use files::interruption::{fail_at, Point};
    let _one = posted_alone();
    for (prior, unknown) in [(false, false), (true, false), (true, true)] {
        let d = Area::new();
        let mut a = start(&d);
        insert(&mut a, "old");
        if prior {
            durable(&mut a);
            insert(&mut a, " changed");
        }
        let old = a.tab().buf.receipt.map(|r| r.saved.id);
        if unknown {
            // A probe already in flight. An unavailable EFS provider will
            // try a plain draft, but must still pass the same barrier.
            let b = &mut a.tab_mut().buf;
            b.path = Some(d.0.join("original.txt"));
            b.stamp = Some(fastedit_core::session::FileState::default().into());
            b.probing.store(true, std::sync::atomic::Ordering::Release);
        }
        let protection = a.tab().buf.protection.clone();
        assert!(std::panic::catch_unwind(|| {
            let _guard = protection.checkpoint().unwrap().unwrap();
            panic!("interrupted plain checkpoint");
        }).is_err());
        assert!(protection.checkpoint().is_err());
        a.new_tab();
        insert(&mut a, "second");
        let mut write = || {
            a.checkpoint(true);
            write_ends(&mut a);
        };
        if unknown {
            fail_at(Point::Encrypt, 6004, write);
        } else {
            write();
        }
        assert!(a.journal.failed && !a.tabs[0].buf.protected() && a.tabs[1].buf.protected());
        assert!(a.tabs[0].buf.backup_warning.as_deref().is_some_and(|s| s.contains("保護狀態")));
        let saved = a.tabs[1].buf.receipt.unwrap().saved;
        let record = a.journal.last.as_ref().unwrap();
        assert_eq!(record.tabs.len(), usize::from(prior) + 1);
        assert_eq!(record.tabs[record.active].backup, Some(saved.id));
        if prior {
            assert_eq!(record.tabs[0].backup, old);
        }
        assert_eq!(count(&d), record.tabs.len());
        drop(a);
        let mut a = start(&d);
        run_posted(&mut a, |a| !a.tab().buf.restoring());
        assert_eq!(bytes(&a), b"second");
        if prior {
            a.activate(a.tabs[0].id);
            run_posted(&mut a, |a| !a.tab().buf.restoring());
            assert_eq!(bytes(&a), b"old");
        }
    }
}

#[test]
fn unreadable_preferences_and_draft_release_the_lease_without_enabling_history() {
    let _one = posted_alone();
    let d = Area::new();
    let mut store = Store::at(d.0.clone()).unwrap();
    store.load();
    let source = Source::from_bytes(b"kept".to_vec(), Enc::Utf8);
    let snap = Snapshot::from_source(source.clone(), Enc::Utf8);
    let saved = store.write_backup(&snap, &source, false, None).unwrap();
    let entry = Entry { backup: Some(saved.id), enc: None, ..Default::default() };
    let original = Session { tabs: vec![entry], ..Default::default() };
    store.write_session(&original).unwrap();
    drop(store);
    let prefs = d.0.join("FastEdit").join(files::store::FOLDER).join(files::store::SETTINGS);
    fs::write(&prefs, b"broken").unwrap();
    let mut a = start(&d);
    assert!(a.kept.as_deref().is_some_and(|s| s.contains("無法還原的備份") && s.contains("最近")));
    assert!(a.journal.store.is_none() && a.journal.recovery.is_none() && a.journal.last.is_none());
    assert!(a.pristine() && !a.recent_files.on && !a.backup_enabled());
    let mut other = Store::at(d.0.clone()).unwrap();
    a.toggle_recent();
    a.clear_recent();
    insert(&mut a, "private");
    assert!(a.checkpoint(true));
    assert!(!a.recent_files.on && !a.journal.purge_recent && !a.tab().buf.protected());
    assert_eq!(other.load().session, original);
    other.check_backup(saved, Enc::Utf8, false).unwrap();
    assert_eq!(fs::read(prefs).unwrap(), b"broken");
}

#[test]
fn a_poisoned_settings_only_write_never_reports_a_completed_checkpoint() {
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    durable(&mut a);
    let before = (a.journal.last.clone(), a.journal.settings);
    a.strip.single = !a.strip.single;
    assert_ne!(a.journal.settings, Some(a.settings()));
    let store = a.journal.store.clone().unwrap();
    assert!(std::panic::catch_unwind(|| {
        let _held = store.lock().unwrap();
        panic!("interrupted writer");
    }).is_err());
    assert!(!a.checkpoint(true) && a.journal.writing);
    write_ends(&mut a);
    assert!(a.journal.failed);
    assert_eq!((a.journal.last.clone(), a.journal.settings), before);
    let notice = a.kept.as_deref().unwrap();
    assert!(notice.contains("工作階段寫入中斷") && !notice.contains("已寫入工作階段"));
}

#[test]
fn a_retained_draft_losing_its_name_gets_a_distinct_number_on_disk() {
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    insert(&mut a, "untitled");
    a.new_tab();
    a.tab_mut().buf.path = Some(d.0.join("before.txt"));
    insert(&mut a, "named");
    durable(&mut a);
    let old = backups_of(&a);
    a.journal.backup_off = true;
    a.tab_mut().buf.path = Some(d.0.join("after.txt"));
    a.tab_mut().buf.untitled = a.tabs[0].buf.untitled;
    a.tab().buf.protection.require();
    durable(&mut a);
    let recorded = a.journal.store.as_ref().unwrap().lock().unwrap().load().session;
    assert_eq!(a.journal.last.as_ref(), Some(&recorded));
    assert_eq!(backups_of(&a), old);
    assert!(recorded.tabs.iter().all(|t| t.path.is_none() && t.untitled != 0));
    assert_ne!(recorded.tabs[0].untitled, recorded.tabs[1].untitled);
    assert!(recorded.tabs[1].encrypt_next || recorded.tabs[1].stamp.is_some_and(|s| s.encrypted));
    assert!(a.checkpoint(true));
    // A restored draft can also have lost its old name altogether.
    // Its tab number must not collide with the earlier untitled draft.
    a.tab_mut().buf.path = None;
    durable(&mut a);
    let unnamed = &a.journal.last.as_ref().unwrap().tabs;
    assert_ne!(unnamed[0].untitled, unnamed[1].untitled);
    assert!(a.checkpoint(true));
}

#[test]
fn a_plain_draft_with_a_later_encrypted_copy_is_upgraded_before_new_receipts() {
    use std::io::Write;
    let _one = posted_alone();
    let d = Area::new();
    let old = {
        let a = start(&d);
        let path = d.0.join("large.txt");
        let len = fastedit_core::SMALL_FILE + 1;
        let mut file = fs::File::create_new(&path).unwrap();
        file.set_len(len).unwrap();
        file.write_all(b"old\n").unwrap();
        let source = Source::from_file(&path, file, len, Arc::new(|| {}));
        assert!(source.build_index(Enc::Utf8, 1, &AtomicBool::new(false), &|_| {}));
        let mut doc = Document::new(Snapshot::from_source(source.clone(), Enc::Utf8));
        doc.edit(0, 3, b"draft", 0, EditKind::Single);
        let mut s = a.journal.store.as_ref().unwrap().lock().unwrap();
        let saved = s.write_backup(doc.snapshot(), &source, false, None).unwrap();
        let entry = Entry { backup: Some(saved.id), enc: Some(Enc::Utf8), ..Default::default() };
        s.write_session(&Session { tabs: vec![entry], ..Default::default() }).unwrap();
        saved
    };
    let copy = fs::read_dir(draft_dir(&d)).unwrap().map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|e| e == "base")).unwrap();
    if old.encrypted {
        // A volume encrypting all new files cannot supply this fixture.
        assert!(Stamp::of_path(&copy).unwrap().encrypted);
        return;
    }
    if !encrypt_fixture(&copy) {
        assert!(!Stamp::of_path(&copy).unwrap().encrypted);
        return;
    }
    let mut a = start(&d);
    run_posted(&mut a, |a| !a.tab().buf.restoring());
    let b = &a.tab().buf;
    assert_eq!(b.doc.snapshot().read(0, 6, Access::Block).unwrap(), b"draft\n");
    let mixed = b.receipt.unwrap().saved;
    assert_eq!(mixed.id, old.id);
    assert!(!mixed.encrypted && mixed.requires_encryption() && !b.protected());
    assert!(b.backup_stamp().is_some_and(|s| s.encrypted));
    {
        let s = a.journal.store.as_ref().unwrap().lock().unwrap();
        s.check_backup(mixed, Enc::Utf8, false).unwrap();
        assert!(s.check_backup(mixed, Enc::Utf8, true).is_err());
    }
    durable(&mut a);
    let rebuilt = a.tab().buf.receipt.unwrap().saved;
    assert!(rebuilt.encrypted && a.tab().buf.protected());
    assert_ne!(rebuilt.id, mixed.id);
    assert_eq!(rebuilt.base, mixed.base);
    {
        let s = a.journal.store.as_ref().unwrap().lock().unwrap();
        s.check_backup(mixed, Enc::Utf8, false).unwrap();
        s.check_backup(rebuilt, Enc::Utf8, true).unwrap();
    }
    insert(&mut a, "new ");
    crate::window::pump_queued(&mut a);
    durable(&mut a);
    let edited = a.tab().buf.receipt.unwrap().saved;
    assert_ne!(edited.id, rebuilt.id);
    assert!(edited.encrypted && a.tab().buf.protected());
    drop(a);
    let mut a = start(&d);
    run_posted(&mut a, |a| !a.tab().buf.restoring());
    assert_eq!(a.tab().buf.receipt.unwrap().saved, edited);
    assert_eq!(a.tab().buf.doc.snapshot().read(0, 10, Access::Block).unwrap(), b"new draft\n");
}

#[test]
fn a_pinned_restore_survives_rotation_and_cleanup_while_other_edits_are_published() {
    use std::io::Write;
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    let store = a.journal.store.clone().unwrap();
    let len = fastedit_core::SMALL_FILE + 1;
    let path = d.0.join("large.txt");
    let mut file = fs::File::create_new(&path).unwrap();
    file.set_len(len).unwrap();
    file.write_all(b"old\n").unwrap();
    let source = Source::from_file(&path, file, len, Arc::new(|| {}));
    let cancel = AtomicBool::new(false);
    assert!(source.build_index(Enc::Utf8, 1, &cancel, &|_| {}));
    let mut doc = Document::new(Snapshot::from_source(source.clone(), Enc::Utf8));
    doc.edit(0, 3, b"draft", 0, EditKind::Single);
    let saved = {
        let mut s = store.lock().unwrap();
        let saved = s.write_backup(doc.snapshot(), &source, false, None).unwrap();
        let entry = Entry { backup: Some(saved.id), enc: Some(Enc::Utf8), ..Default::default() };
        s.write_session(&Session { tabs: vec![entry], ..Default::default() }).unwrap();
        saved
    };
    assert!(saved.base.is_some());
    drop(doc);
    drop(source);
    fs::remove_file(path).unwrap();
    // Hold both handles at the boundary before the long scan. The real
    // writer must be able to rotate twice without retiring either object.
    let pending = draft::pin_draft(&store, saved.id, false, &cancel).unwrap();
    assert!(store.try_lock().is_ok());
    for text in ["other", " again"] {
        insert(&mut a, text);
        durable(&mut a);
        assert!(a.tab().buf.protected());
    }
    let slots = store.lock().unwrap().generations().unwrap();
    assert_eq!(slots.len(), 2);
    assert!(slots.iter().all(|s| s.tabs[0].backup != Some(saved.id)));
    assert_eq!(count(&d), 4);
    let name = format!("{:032x}.draft", u128::from_be_bytes(saved.id));
    let mut locked = 0;
    for entry in fs::read_dir(draft_dir(&d)).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|ext| ext == "base") || path.ends_with(&name) {
            assert!(fs::OpenOptions::new().write(true).open(path).is_err());
            locked += 1;
        }
    }
    assert_eq!(locked, 2);
    let restored = pending.read(Enc::Utf8, &cancel, Arc::new(|| {})).unwrap();
    assert_eq!(restored.saved, saved);
    assert_eq!(restored.snap.read(0, 6, Access::Block).unwrap(), b"draft\n");
    store.lock().unwrap().clean_backups().unwrap();
    assert_eq!(count(&d), 3);
    drop(restored);
    store.lock().unwrap().clean_backups().unwrap();
    assert_eq!(count(&d), 2);
    assert_eq!(bytes(&a), b"other again");
    let latest = backups_of(&a)[0].unwrap();
    for session in slots {
        let id = session.tabs[0].backup.unwrap();
        let expected = if id == latest { b"other again".as_slice() } else { b"other" };
        assert_eq!(read_generation(&a, id, false), expected);
    }
}

#[test]
fn a_checkpoint_during_the_preferences_retry_delay_cannot_acknowledge_them() {
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    durable(&mut a);
    let original = a.journal.settings.unwrap();
    a.strip.single = !a.strip.single;
    a.journal.prefs_retry.failed(Instant::now());
    a.clear_recent();
    assert!(!a.checkpoint(false) && a.journal.writing);
    finish(&mut a);
    assert_eq!(a.journal.settings, Some(original));
    assert_ne!(a.settings(), original);
    assert!(!a.checkpoint(true) && a.journal.writing);
    finish(&mut a);
    assert_eq!(a.journal.settings, Some(a.settings()));
    assert_eq!(a.journal.store.as_ref().unwrap().lock().unwrap().load().settings, a.settings());
}

#[test]
fn giving_up_an_unacknowledged_draft_rewrites_the_original_empty_session() {
    use files::interruption::{fail_at, Point};
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    durable(&mut a);
    let before = a.journal.last.clone().unwrap();
    assert!(before.tabs.is_empty());
    insert(&mut a, "discard this");
    fail_at(Point::Published, 64, || {
        a.checkpoint(true);
        write_ends(&mut a);
    });
    assert!(a.journal.failed && a.tab().buf.unconfirmed.is_some());
    assert_eq!(a.journal.last.as_ref(), Some(&before));
    a.remove_tabs(&[a.id()], a.id());
    assert!(a.finish_sign_out(Duration::from_secs(20)));
    drop(a);
    let a = start(&d);
    assert_eq!(a.journal.last.as_ref(), Some(&before));
    assert!(a.tab().buf.is_blank() && !a.tab().buf.dormant_draft());
}

#[test]
fn enabling_backup_again_cannot_acknowledge_a_lost_settings_reply() {
    use files::interruption::{fail_at, Point};
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    insert(&mut a, "still here");
    durable(&mut a);
    let prefs = d.0.join("FastEdit").join(files::store::FOLDER).join(files::store::SETTINGS);
    let on_disk = || Settings::decode(&fs::read(&prefs).unwrap()).unwrap().backup;
    fail_at(Point::Published, 64, || {
        a.set_backup(false);
        write_ends(&mut a);
    });
    assert!(!on_disk() && a.journal.purge_backups);
    a.set_backup(true);
    assert!(a.journal.writing && !a.journal.purge_backups);
    write_ends(&mut a);
    assert!(a.kept.as_deref().is_some_and(|s| s.contains("無法確認")));
    assert!(!a.finish_sign_out(Duration::from_secs(20)));
    assert!(!on_disk() && count(&d) == 1);
    drop(a);
    let mut a = start(&d);
    run_posted(&mut a, |a| !a.tab().buf.restoring());
    assert!(!a.backup_enabled() && bytes(&a) == b"still here");
    a.set_backup(true);
    finish(&mut a);
    assert!(on_disk() && a.finish_sign_out(Duration::from_secs(20)));
    drop(a);
    let mut a = start(&d);
    run_posted(&mut a, |a| !a.tab().buf.restoring());
    assert!(a.backup_enabled() && bytes(&a) == b"still here");
}

#[test]
fn pressing_enter_after_restoring_a_remaining_literal_cr_still_inserts_lf() {
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    let path = d.0.join("mixed.txt");
    fs::write(&path, b"a\rb\n").unwrap();
    a.open_file(path);
    run_posted(&mut a, |a| a.tab().buf.wanted().is_none() && a.tab().buf.state == State::Ready);
    assert!(!a.tab().buf.crlf);
    let v = &mut a.tab_mut().view;
    (v.anchor, v.caret) = (3, 4);
    a.push(Cmd::Delete);
    assert_eq!(bytes(&a), b"a\rb");
    durable(&mut a);
    drop(a);
    let mut a = start(&d);
    run_posted(&mut a, |a| !a.tab().buf.restoring());
    assert_eq!(a.tab().buf.doc.snapshot().newlines(), Some(0));
    assert_eq!(a.tab().view.selection(), (3, 3));
    a.push(Cmd::Insert("\n".into(), EditKind::Single));
    assert_eq!(bytes(&a), b"a\rb\n");
    assert_eq!(a.tab().buf.doc.snapshot().newlines(), Some(1));
}

#[test]
fn a_draft_without_newlines_keeps_its_preferred_line_end_through_undo_and_restart() {
    let _one = posted_alone();
    for (crlf, expected) in [(false, b"one\ntwo".as_slice()), (true, b"one\r\ntwo")] {
        let d = Area::new();
        let mut a = start(&d);
        a.tab_mut().buf.crlf = crlf;
        insert(&mut a, "one");
        a.push(Cmd::Insert("\ntwo".into(), EditKind::Single));
        assert_eq!(bytes(&a), expected);
        a.push(Cmd::Undo);
        assert_eq!(bytes(&a), b"one");
        durable(&mut a);
        let entry = &a.journal.last.as_ref().unwrap().tabs[0];
        assert_eq!(entry.crlf, crlf);
        assert_eq!(read_generation(&a, entry.backup.unwrap(), false), b"one");
        drop(a);
        let mut a = start(&d);
        run_posted(&mut a, |a| !a.tab().buf.restoring());
        assert_eq!(a.tab().buf.crlf, crlf);
        assert_eq!(bytes(&a), b"one");
        a.push(Cmd::Insert("\ntwo".into(), EditKind::Single));
        assert_eq!(bytes(&a), expected);
        a.push(Cmd::Undo);
        assert_eq!(bytes(&a), b"one");
        a.push(Cmd::Redo);
        assert_eq!(bytes(&a), expected);
        assert_eq!(a.tab().buf.crlf, crlf);
    }
}

#[test]
fn retry_after_an_unanswered_save_as_checkpoint_keeps_later_input_on_the_new_path() {
    use files::interruption::{fail_at, Point};
    let _one = posted_alone();
    let d = Area::new();
    let (mut a, original) = open_before_change(&d);
    let target = d.0.join("new.txt");
    insert(&mut a, "first ");
    durable(&mut a);
    let first = a.tab().buf.receipt.unwrap().saved.id;
    assert_eq!(read_generation(&a, first, false), b"first before");
    a.save(a.id(), Some(target.clone()), false);
    run_posted(&mut a, |a| !a.tab().buf.writing());
    assert!(!a.tab().buf.doc.dirty());
    assert_eq!(fs::read(&target).unwrap(), b"first before");
    insert(&mut a, "next ");
    fail_at(Point::Published, 64, || {
        a.checkpoint(true);
        write_ends(&mut a);
    });
    assert!(a.journal.failed && !a.tab().buf.protected());
    let uncertain = a.tab().buf.unconfirmed.unwrap().saved.id;
    assert_ne!(first, uncertain);
    assert_eq!(read_generation(&a, uncertain, false), b"first next before");
    insert(&mut a, "last ");
    durable(&mut a);
    let latest = a.tab().buf.receipt.unwrap().saved.id;
    assert_ne!(latest, uncertain);
    assert_eq!(read_generation(&a, latest, false), b"first next last before");
    let record = a.journal.store.as_ref().unwrap().lock().unwrap().load().session;
    assert_eq!(record.tabs.len(), 1);
    assert_eq!(record.tabs[0].path.as_deref(), target.to_str());
    assert_eq!(record.tabs[0].backup, Some(latest));
    a.quit_asked();
    finish(&mut a);
    assert!(a.quit && a.modals.is_empty() && a.may_quit());
    watch::unwatch(a.id());
    drop(a);
    restored_draft(&d, &target, b"first next last before", b"first before");
    assert_eq!(fs::read(original).unwrap(), b"before");
}

#[test]
fn save_as_detaches_a_failed_or_unread_fallback_from_its_old_file() {
    use files::interruption::{fail_at, Point};
    let _one = posted_alone();
    for unread in [false, true] {
        let d = Area::new();
        let (mut a, old_path) = open_before_change(&d);
        let old_bytes = fs::read(&old_path).unwrap();
        insert(&mut a, "first ");
        durable(&mut a);
        let first = bytes(&a);
        let saved = a.tab().buf.receipt.unwrap().saved.id;
        let new_path = d.0.join("new.txt");
        a.save(a.id(), Some(new_path.clone()), false);
        run_posted(&mut a, |a| !a.tab().buf.writing());
        assert_eq!(a.tab().buf.path.as_ref(), Some(&new_path));
        insert(&mut a, "second ");
        if unread {
            a.tab_mut().buf.parked = Some(Parked::Session(Some(Enc::Utf8)));
            durable(&mut a);
        } else {
            fail_at(Point::Sync, 112, || {
                a.checkpoint(true);
                write_ends(&mut a);
            });
            assert!(a.journal.failed && !a.tab().buf.protected());
        }
        watch::unwatch(a.id());
        drop(a);
        let mut a = start(&d);
        let entry = &a.journal.last.as_ref().unwrap().tabs[0];
        assert_eq!(entry.backup, Some(saved));
        assert!(entry.path.is_none() && entry.digest.is_none() && entry.untitled != 0);
        assert!(entry.stamp.is_none_or(|s| s.encrypted && s.identity.is_none()));
        assert!(!entry.local_only && !entry.confirm_original);
        run_posted(&mut a, |a| !a.tab().buf.restoring());
        assert_eq!(bytes(&a), first);
        assert!(a.tab().buf.path.is_none() && a.tab().buf.doc.dirty());
        assert_eq!(fs::read(old_path).unwrap(), old_bytes);
        assert_eq!(fs::read(new_path).unwrap(), first);
    }
}

#[test]
fn a_late_efs_result_survives_the_probe_window_and_the_next_checkpoint() {
    let _one = posted_alone();
    let d = Area::new();
    let path = PathBuf::from(d.entry(1).path.unwrap());
    let stamp = Stamp { encrypted: false, ..Stamp::of_path(&path).unwrap() };
    if !encrypt_fixture(&path) {
        return;
    }
    let mut a = start(&d);
    a.tab_mut().buf.path = Some(path.clone());
    a.tab_mut().buf.stamp = Some(stamp);
    insert(&mut a, "private");
    let held = Arc::new(Mutex::new(()));
    let block = held.lock().unwrap();
    for _ in 0..2 {
        let held = held.clone();
        background::open_job(&path, 0, move || drop(held.lock())).unwrap();
    }
    durable(&mut a);
    assert!(a.tab().buf.probing.load(Ordering::Acquire));
    drop(block);
    run_posted(&mut a, |a| a.tab().buf.stamp.unwrap().encrypted);
    assert!(a.tab().buf.confirm_original && a.tab().buf.protection.required());
    fs::remove_file(&path).unwrap();
    insert(&mut a, " again");
    durable(&mut a);
    assert!(a.tab().buf.receipt.unwrap().saved.encrypted);
    drop(a);
    let mut a = start(&d);
    run_posted(&mut a, |a| !a.tab().buf.restoring() && !a.tab().buf.checking_original());
    assert_eq!(bytes(&a), b"private again");
    assert!(a.tab().buf.stamp.unwrap().encrypted && a.tab().buf.confirm_original);
    watch::unwatch(a.id());
}

#[test]
fn a_busy_draft_cancels_only_its_own_close_and_can_be_read_again() {
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    insert(&mut a, "first");
    a.new_tab();
    insert(&mut a, "second");
    durable(&mut a);
    let id = a.tabs[0].buf.receipt.unwrap().saved.id;
    drop(a);
    let mut a = start(&d);
    run_posted(&mut a, |a| !a.tab().buf.restoring());
    let first = a.tabs[0].id;
    let second = a.tabs[1].id;
    assert_eq!(a.id(), second);
    assert!(a.tabs[0].buf.dormant_draft());
    let path = draft_dir(&d).join(format!("{:032x}.draft", u128::from_be_bytes(id)));
    let lock = fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
    a.close_tab(first);
    assert!(a.round.is_some() && a.tab().buf.restoring());
    let request = a.tab().buf.opening;
    run_posted(&mut a, |a| !a.tab().buf.restoring());
    assert!(a.round.is_none() && !a.quit && a.tab().buf.dormant_draft());
    assert_eq!(a.tab().buf.opening, request);
    let m = a.modals.pop_front().unwrap();
    assert!(m.tab == first && matches!(m.ask, Ask::Unrestorable { disabling: false, .. }));
    a.advance();
    assert!(a.modals.is_empty() && !a.tab().buf.restoring());
    drop(lock);
    a.close_tab(first);
    assert!(a.round.is_some() && a.tab().buf.restoring());
    run_posted(&mut a, |a| !a.tab().buf.restoring());
    assert_eq!(a.tab().buf.opening, request + 1);
    let m = a.modals.pop_front().unwrap();
    assert!(m.tab == first && matches!(m.ask, Ask::Dirty(After::Close)));
    assert_eq!(bytes(&a), b"first");
    a.stay(first);
    a.activate(second);
    assert_eq!(bytes(&a), b"second");
    assert!(a.tabs.len() == 2 && a.tabs.iter().all(|t| t.buf.protected()));
}

#[test]
fn an_interrupted_draft_read_releases_the_placeholder_for_retry() {
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    insert(&mut a, "draft");
    durable(&mut a);
    let entry = &a.journal.last.as_ref().unwrap().tabs[0];
    let id = entry.backup.unwrap();
    let mut placeholder = Tab::dormant(entry);
    placeholder.buf.begin_restoring();
    a.tabs[0] = placeholder;
    let (tab, version) = (a.id(), crate::tab::Version::Opening(a.tab().buf.opening));
    background::scan_job(Path::new("backups"), tab, false, move || {
        draft::read_draft(tab, version, id, &AtomicBool::new(false), || panic!("interrupted read"));
    }).unwrap();
    run_posted(&mut a, |a| !a.tab().buf.restoring());
    assert!(a.tab().buf.dormant_draft() && a.tab().buf.unrestorable.is_some());
    assert!(a.tab().buf.message.contains("中斷"));
    a.resume_file();
    run_posted(&mut a, |a| !a.tab().buf.restoring());
    assert_eq!(bytes(&a), b"draft");
    assert!(a.tab().buf.unrestorable.is_none() && !a.tab().buf.dormant_draft());
}

#[test]
fn a_settings_failure_before_rename_can_retry_the_original_choice() {
    use files::interruption::{fail_at, Point};
    let _one = posted_alone();
    let d = Area::new();
    let mut a = start(&d);
    insert(&mut a, "keep me");
    durable(&mut a);
    let prefs = a.settings();
    fail_at(Point::Sync, 112, || {
        a.set_backup(false);
        write_ends(&mut a);
    });
    assert!(a.journal.failed && a.journal.purge_backups);
    a.set_backup(true);
    assert!(a.journal.writing && !a.journal.purge_backups);
    finish(&mut a);
    assert!(a.checkpoint(true));
    drop(a);
    let mut a = start(&d);
    run_posted(&mut a, |a| !a.tab().buf.restoring());
    assert_eq!(a.settings(), prefs);
    assert_eq!(bytes(&a), b"keep me");
}
